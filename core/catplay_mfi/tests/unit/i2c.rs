use super::*;
use std::sync::Arc;
use std::{
    collections::VecDeque,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    Write(Vec<u8>),
    Read { register: u8, length: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Select,
    Read,
    Write,
}

struct Fault {
    operation: Operation,
    register: u8,
    remaining: usize,
    delay: Duration,
    error_code: i32,
}

struct Gate {
    entered: Sender<()>,
    release: Receiver<()>,
}

struct State {
    selected: Option<u8>,
    protocol_major: u8,
    certificate_length: u16,
    signature_length: u16,
    statuses: VecDeque<u8>,
    status_select_nacks_per_read: usize,
    status_select_nacks_remaining: usize,
    faults: Vec<Fault>,
    events: Vec<Event>,
    first_challenge_gate: Option<Gate>,
    start_short_write: Option<usize>,
}

impl State {
    fn fail_if_planned(&mut self, operation: Operation, register: u8) -> io::Result<()> {
        for fault in &mut self.faults {
            if fault.operation == operation && fault.register == register && fault.remaining > 0 {
                fault.remaining -= 1;
                sleep(fault.delay);
                return Err(io::Error::from_raw_os_error(fault.error_code));
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
struct FakeI2c(Arc<Mutex<State>>);

impl FakeI2c {
    fn new(protocol_major: u8, certificate_length: u16, signature_length: u16) -> Self {
        Self(Arc::new(Mutex::new(State {
            selected: None,
            protocol_major,
            certificate_length,
            signature_length,
            statuses: VecDeque::from([AUTH_DONE]),
            status_select_nacks_per_read: 0,
            status_select_nacks_remaining: 0,
            faults: Vec::new(),
            events: Vec::new(),
            first_challenge_gate: None,
            start_short_write: None,
        })))
    }

    fn hardware(&self) -> Hardware {
        Hardware {
            file: Box::new(self.clone()),
            bus: 3,
            address: 0x10,
        }
    }

    fn events(&self) -> Vec<Event> {
        self.0.lock().unwrap().events.clone()
    }

    fn fault(&self, operation: Operation, register: u8, remaining: usize) {
        self.0.lock().unwrap().faults.push(Fault {
            operation,
            register,
            remaining,
            delay: Duration::ZERO,
            error_code: 121,
        });
    }

    fn delayed_fault(&self, operation: Operation, register: u8, delay: Duration, error_code: i32) {
        self.0.lock().unwrap().faults.push(Fault {
            operation,
            register,
            remaining: 1,
            delay,
            error_code,
        });
    }
}

impl Read for FakeI2c {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let mut state = self.0.lock().unwrap();
        let register = state
            .selected
            .expect("read must follow a successful, separate register-selection write");
        state.events.push(Event::Read {
            register,
            length: bytes.len(),
        });
        state.fail_if_planned(Operation::Read, register)?;
        match register {
            REG_PROTOCOL_MAJOR => {
                assert_eq!(bytes.len(), 1);
                bytes[0] = state.protocol_major;
            }
            REG_CERT_LENGTH => bytes.copy_from_slice(&state.certificate_length.to_be_bytes()),
            REG_CERT_DATA => {
                assert_eq!(bytes.len(), usize::from(state.certificate_length));
                bytes.fill(0x30);
            }
            REG_AUTH_CONTROL_STATUS => {
                assert_eq!(bytes.len(), 1);
                bytes[0] = state.statuses.pop_front().unwrap_or(AUTH_DONE);
                state.status_select_nacks_remaining = state.status_select_nacks_per_read;
            }
            REG_SIGNATURE_LENGTH => bytes.copy_from_slice(&state.signature_length.to_be_bytes()),
            REG_SIGNATURE_DATA => {
                assert_eq!(bytes.len(), usize::from(state.signature_length));
                bytes.fill(0x55);
            }
            REG_ERROR_CODE => {
                assert_eq!(bytes.len(), 1);
                bytes[0] = 0x11;
            }
            _ => panic!("unexpected MFi fake register 0x{register:02x}"),
        }
        state.selected = None;
        Ok(bytes.len())
    }
}

impl Write for FakeI2c {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        assert!(!bytes.is_empty());
        let mut state = self.0.lock().unwrap();
        state.events.push(Event::Write(bytes.to_vec()));
        let register = bytes[0];
        if bytes.len() == 1 {
            state.fail_if_planned(Operation::Select, register)?;
            if register == REG_AUTH_CONTROL_STATUS && state.status_select_nacks_remaining > 0 {
                state.status_select_nacks_remaining -= 1;
                return Err(io::Error::from_raw_os_error(121));
            }
            state.selected = Some(register);
            return Ok(1);
        }
        state.fail_if_planned(Operation::Write, register)?;
        if register == REG_AUTH_CONTROL_STATUS {
            if let Some(written) = state.start_short_write.take() {
                return Ok(written);
            }
        }
        state.selected = None;
        let gate = if register == REG_CHALLENGE_LENGTH {
            state.first_challenge_gate.take()
        } else {
            None
        };
        drop(state);
        if let Some(gate) = gate {
            gate.entered.send(()).unwrap();
            gate.release.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn writes_to(events: &[Event], register: u8, select: bool) -> Vec<Vec<u8>> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Write(bytes) if bytes[0] == register && (bytes.len() == 1) == select => Some(bytes.clone()),
            _ => None,
        })
        .collect()
}

fn reads_from(events: &[Event], register: u8) -> Vec<usize> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Read { register: actual, length } if *actual == register => Some(*length),
            _ => None,
        })
        .collect()
}

#[test]
fn mfi_v2_reads_full_908_byte_certificate_and_128_byte_signature() {
    let fake = FakeI2c::new(2, 908, 128);
    let cached = MfiDeviceI2C::from_hardware(fake.hardware()).unwrap();
    assert_eq!(cached.protocol_major().unwrap(), 2);
    assert_eq!(cached.read_certificate().unwrap().len(), 908);
    let challenge: Vec<u8> = (0..20).map(|n| n * 11).collect();
    assert_eq!(cached.generate_challenge_response(&challenge).unwrap(), [0x55; 128]);
    let events = fake.events();
    assert_eq!(reads_from(&events, REG_CERT_DATA), [908]);
    assert_eq!(reads_from(&events, REG_SIGNATURE_DATA), [128]);
    assert_eq!(writes_to(&events, REG_CHALLENGE_LENGTH, false), [vec![0x20, 0, 20]]);
    assert_eq!(writes_to(&events, REG_CHALLENGE_DATA, false), [[vec![0x21], challenge].concat()]);
}

#[test]
fn mfi_v3_keeps_608_byte_certificate_and_32_byte_challenge_support() {
    let fake = FakeI2c::new(3, 608, 64);
    let cached = MfiDeviceI2C::from_hardware(fake.hardware()).unwrap();
    assert_eq!(cached.protocol_major().unwrap(), 3);
    assert_eq!(cached.read_certificate().unwrap().len(), 608);
    assert_eq!(cached.generate_challenge_response(&[0x37; 32]).unwrap(), [0x55; 64]);
    let events = fake.events();
    assert_eq!(reads_from(&events, REG_CERT_DATA), [608]);
    assert_eq!(writes_to(&events, REG_CHALLENGE_LENGTH, false), [vec![0x20, 0, 32]]);
    assert_eq!(
        writes_to(&events, REG_CHALLENGE_DATA, false),
        [[vec![0x21], vec![0x37; 32]].concat()]
    );
}

#[test]
fn mfi_caches_protocol_and_complete_certificate_without_more_io() {
    let fake = FakeI2c::new(2, 908, 128);
    let cached = MfiDeviceI2C::from_hardware(fake.hardware()).unwrap();
    let initialization = vec![
        Event::Write(vec![REG_PROTOCOL_MAJOR]),
        Event::Read {
            register: REG_PROTOCOL_MAJOR,
            length: 1,
        },
        Event::Write(vec![REG_CERT_LENGTH]),
        Event::Read {
            register: REG_CERT_LENGTH,
            length: 2,
        },
        Event::Write(vec![REG_CERT_DATA]),
        Event::Read {
            register: REG_CERT_DATA,
            length: 908,
        },
    ];
    assert_eq!(fake.events(), initialization);
    let mut certificate = cached.read_certificate().unwrap();
    certificate[0] = 0xff;
    for _ in 0..3 {
        assert_eq!(cached.protocol_major().unwrap(), 2);
        assert_eq!(cached.read_certificate().unwrap(), [0x30; 908]);
    }
    assert_eq!(fake.events(), initialization);
}

#[test]
fn mfi_protocol_cache_uses_register_value_independently_of_certificate_length() {
    for (protocol_major, certificate_length) in [(2, 608), (3, 908), (7, 908)] {
        let fake = FakeI2c::new(protocol_major, certificate_length, 128);
        let cached = MfiDeviceI2C::from_hardware(fake.hardware()).unwrap();
        assert_eq!(cached.protocol_major().unwrap(), protocol_major);
        assert_eq!(reads_from(&fake.events(), REG_PROTOCOL_MAJOR), [1]);
    }
}

#[test]
fn mfi_passes_every_supported_challenge_length_through_without_hashing() {
    let fake = FakeI2c::new(2, 908, 128);
    let cached = MfiDeviceI2C::from_hardware(fake.hardware()).unwrap();
    let lengths = [1, 7, 19, 20, 21, 31, 32, 33, 127, 128];
    let mut expected_challenges = Vec::new();
    let mut expected_lengths = Vec::new();
    for length in lengths {
        let challenge: Vec<u8> = (0..length).map(|n| (n as u8).wrapping_mul(17)).collect();
        cached.generate_challenge_response(&challenge).unwrap();
        expected_challenges.push([vec![REG_CHALLENGE_DATA], challenge].concat());
        expected_lengths.push(vec![REG_CHALLENGE_LENGTH, 0, length as u8]);
    }
    let events = fake.events();
    assert_eq!(writes_to(&events, REG_CHALLENGE_DATA, false), expected_challenges);
    assert_eq!(writes_to(&events, REG_CHALLENGE_LENGTH, false), expected_lengths);
    assert_eq!(writes_to(&events, REG_AUTH_CONTROL_STATUS, false).len(), lengths.len());
}

#[test]
fn mfi_27_status_select_nacks_per_poll_and_0x20_never_restart_authentication() {
    let fake = FakeI2c::new(2, 908, 128);
    {
        let mut state = fake.0.lock().unwrap();
        state.statuses = VecDeque::from([0x20, 0x20, AUTH_DONE]);
        state.status_select_nacks_per_read = 27;
        state.status_select_nacks_remaining = 27;
    }
    let cached = MfiDeviceI2C::from_hardware(fake.hardware()).unwrap();
    assert_eq!(
        cached
            .generate_challenge_response(&[0x31; 20])
            .unwrap()
            .len(),
        128
    );
    let events = fake.events();
    assert_eq!(writes_to(&events, REG_AUTH_CONTROL_STATUS, true).len(), 3 * 28);
    assert_eq!(reads_from(&events, REG_AUTH_CONTROL_STATUS), [1, 1, 1]);
    assert_eq!(writes_to(&events, REG_AUTH_CONTROL_STATUS, false), [vec![0x10, AUTH_START]]);
    assert_eq!(writes_to(&events, REG_CHALLENGE_LENGTH, false).len(), 1);
    assert_eq!(writes_to(&events, REG_CHALLENGE_DATA, false).len(), 1);
}

#[test]
fn mfi_status_io_timeout_keeps_the_cause_without_restarting_authentication() {
    let fake = FakeI2c::new(2, 908, 128);
    fake.fault(Operation::Select, REG_AUTH_CONTROL_STATUS, usize::MAX);
    let error = fake.hardware().sign(&[0x31; 20]).unwrap_err().to_string();
    let events = fake.events();
    let attempts = writes_to(&events, REG_AUTH_CONTROL_STATUS, true).len();
    assert!(attempts > 27);
    for detail in [
        "register select",
        "bus=3",
        "address=0x10",
        "reg=0x10",
        "121",
        &format!("attempts={attempts}"),
    ] {
        assert!(error.contains(detail), "missing {detail}: {error}");
    }
    assert_eq!(writes_to(&events, REG_AUTH_CONTROL_STATUS, false).len(), 1);
    assert_eq!(writes_to(&events, REG_CHALLENGE_LENGTH, false).len(), 1);
    assert_eq!(writes_to(&events, REG_CHALLENGE_DATA, false).len(), 1);
    assert!(reads_from(&events, REG_AUTH_CONTROL_STATUS).is_empty());
}

#[test]
fn mfi_read_nacks_retry_only_the_read_after_one_register_selection() {
    let fake = FakeI2c::new(3, 608, 64);
    fake.fault(Operation::Read, REG_CERT_LENGTH, 2);
    let mut hardware = fake.hardware();
    assert_eq!(hardware.read_reg(REG_CERT_LENGTH, 2).unwrap(), 608u16.to_be_bytes());
    let events = fake.events();
    assert_eq!(writes_to(&events, REG_CERT_LENGTH, true), [vec![REG_CERT_LENGTH]]);
    assert_eq!(reads_from(&events, REG_CERT_LENGTH), [2, 2, 2]);
}

#[test]
fn mfi_challenge_write_nacks_retry_that_frame_without_restarting_authentication() {
    let fake = FakeI2c::new(2, 908, 128);
    fake.fault(Operation::Write, REG_CHALLENGE_DATA, 2);
    let cached = MfiDeviceI2C::from_hardware(fake.hardware()).unwrap();
    cached.generate_challenge_response(&[0x27; 17]).unwrap();
    let events = fake.events();
    assert_eq!(
        writes_to(&events, REG_CHALLENGE_DATA, false),
        vec![[vec![REG_CHALLENGE_DATA], vec![0x27; 17]].concat(); 3]
    );
    assert_eq!(writes_to(&events, REG_CHALLENGE_LENGTH, false).len(), 1);
    assert_eq!(writes_to(&events, REG_AUTH_CONTROL_STATUS, false).len(), 1);
}

#[test]
fn mfi_invalid_challenges_fail_before_hardware_io() {
    let fake = FakeI2c::new(2, 908, 128);
    let mut hardware = fake.hardware();
    for size in [0, 129] {
        let error = hardware.sign(&vec![1; size]).unwrap_err().to_string();
        assert!(error.contains("1..=128"));
        assert!(error.contains(&format!("got {size}")));
    }
    assert!(fake.events().is_empty());
}

#[test]
fn mfi_io_deadlines_preserve_operation_bus_address_register_attempt_and_os_error() {
    for operation in [Operation::Select, Operation::Read] {
        let fake = FakeI2c::new(3, 608, 64);
        fake.fault(operation, REG_CERT_LENGTH, 1);
        let error = fake
            .hardware()
            .read_reg_until(REG_CERT_LENGTH, 2, Instant::now())
            .unwrap_err()
            .to_string();
        let phase = if operation == Operation::Select {
            "register select"
        } else {
            "read"
        };
        for detail in [phase, "bus=3", "address=0x10", "reg=0x30", "attempts=1", "121", "backtrace="] {
            assert!(error.contains(detail), "missing {detail}: {error}");
        }
    }
}

#[test]
fn mfi_auth_start_non_nack_failure_is_reported_without_replay_or_polling() {
    let fake = FakeI2c::new(2, 908, 128);
    fake.delayed_fault(Operation::Write, REG_AUTH_CONTROL_STATUS, Duration::ZERO, libc::EIO);
    let error = fake.hardware().sign(&[0x71; 20]).unwrap_err().to_string();
    for detail in ["AUTH_START write", "bus=3", "address=0x10", "reg=0x10", "attempts=1", "code: 5"] {
        assert!(error.contains(detail), "missing {detail}: {error}");
    }
    let events = fake.events();
    assert_eq!(writes_to(&events, REG_AUTH_CONTROL_STATUS, false).len(), 1);
    assert!(reads_from(&events, REG_AUTH_CONTROL_STATUS).is_empty());
}

#[test]
fn mfi_auth_start_retries_busy_nack_then_accepts_exactly_one_start() {
    for code in [libc::ENXIO, 121] {
        let fake = FakeI2c::new(2, 908, 128);
        fake.delayed_fault(Operation::Write, REG_AUTH_CONTROL_STATUS, Duration::ZERO, code);
        assert_eq!(fake.hardware().sign(&[0x71; 20]).unwrap(), vec![0x55; 128]);
        let events = fake.events();
        assert_eq!(writes_to(&events, REG_AUTH_CONTROL_STATUS, false).len(), 2);
        assert_eq!(reads_from(&events, REG_AUTH_CONTROL_STATUS), [1]);
    }
}

#[test]
fn mfi_auth_start_eintr_is_reported_after_exactly_one_system_write() {
    let fake = FakeI2c::new(2, 908, 128);
    fake.delayed_fault(Operation::Write, REG_AUTH_CONTROL_STATUS, Duration::ZERO, libc::EINTR);
    let error = fake.hardware().sign(&[0x17; 20]).unwrap_err().to_string();
    for detail in ["AUTH_START write", "attempts=1", "bus=3", "address=0x10", "reg=0x10", "code: 4"] {
        assert!(error.contains(detail), "missing {detail}: {error}");
    }
    let events = fake.events();
    assert_eq!(
        writes_to(&events, REG_AUTH_CONTROL_STATUS, false),
        [vec![REG_AUTH_CONTROL_STATUS, AUTH_START]]
    );
    assert!(writes_to(&events, REG_AUTH_CONTROL_STATUS, true).is_empty());
}

#[test]
fn mfi_auth_start_short_write_never_sends_a_remainder_or_enters_polling() {
    for written in [0, 1] {
        let fake = FakeI2c::new(2, 908, 128);
        fake.0.lock().unwrap().start_short_write = Some(written);
        let error = fake.hardware().sign(&[0x17; 20]).unwrap_err().to_string();
        assert!(error.contains(&format!("short write {written}/2")), "{error}");
        let events = fake.events();
        assert_eq!(writes_to(&events, REG_AUTH_CONTROL_STATUS, false).len(), 1);
        assert!(writes_to(&events, REG_AUTH_CONTROL_STATUS, true).is_empty());
        assert!(
            !events
                .iter()
                .any(|e| matches!(e,Event::Write(bytes)if bytes==&[AUTH_START]))
        );
    }
}

#[test]
fn mfi_certificate_read_gets_a_fresh_io_window_after_slow_register_selection() {
    let fake = FakeI2c::new(2, 908, 128);
    fake.delayed_fault(Operation::Select, REG_CERT_LENGTH, Duration::from_millis(1400), 121);
    fake.delayed_fault(Operation::Read, REG_CERT_LENGTH, Duration::from_millis(850), 121);
    assert_eq!(fake.hardware().read_reg(REG_CERT_LENGTH, 2).unwrap(), 908u16.to_be_bytes());
    let events = fake.events();
    assert_eq!(writes_to(&events, REG_CERT_LENGTH, true).len(), 2);
    assert_eq!(reads_from(&events, REG_CERT_LENGTH), [2, 2]);
}

#[test]
fn mfi_status_poll_uses_the_full_authentication_deadline_without_restart() {
    let fake = FakeI2c::new(2, 908, 128);
    fake.delayed_fault(Operation::Select, REG_AUTH_CONTROL_STATUS, Duration::from_millis(2250), 121);
    assert_eq!(fake.hardware().sign(&[0x17; 20]).unwrap(), [0x55; 128]);
    let events = fake.events();
    assert_eq!(writes_to(&events, REG_AUTH_CONTROL_STATUS, true).len(), 2);
    assert_eq!(writes_to(&events, REG_AUTH_CONTROL_STATUS, false).len(), 1);
    assert_eq!(reads_from(&events, REG_AUTH_CONTROL_STATUS), [1]);
}

#[test]
fn mfi_chip_error_reports_status_code_and_endpoint() {
    let fake = FakeI2c::new(2, 908, 128);
    fake.0.lock().unwrap().statuses = VecDeque::from([0x80]);
    let error = fake.hardware().sign(&[0x71; 20]).unwrap_err().to_string();
    for detail in ["bus=3", "address=0x10", "reg=0x10", "status=0x80", "code=0x11", "polls=1"] {
        assert!(error.contains(detail), "missing {detail}: {error}");
    }
    assert_eq!(reads_from(&fake.events(), REG_ERROR_CODE), [1]);
}

#[test]
fn mfi_chip_error_register_io_failure_is_not_suppressed() {
    let fake = FakeI2c::new(2, 908, 128);
    fake.0.lock().unwrap().statuses = VecDeque::from([0x80]);
    fake.fault(Operation::Read, REG_ERROR_CODE, 1);
    let error = fake
        .hardware()
        .wait_for_signature(Instant::now())
        .unwrap_err()
        .to_string();
    for detail in [
        "error-code read failed",
        "bus=3",
        "address=0x10",
        "reg=0x05",
        "read",
        "attempts=1",
        "121",
    ] {
        assert!(error.contains(detail), "missing {detail}: {error}");
    }
}

#[test]
fn mfi_pending_timeout_keeps_status_and_does_not_start_authentication() {
    let fake = FakeI2c::new(2, 908, 128);
    fake.0.lock().unwrap().statuses = VecDeque::from([0x20]);
    let error = fake
        .hardware()
        .wait_for_signature(Instant::now())
        .unwrap_err()
        .to_string();
    for detail in [
        "authentication timeout",
        "bus=3",
        "address=0x10",
        "reg=0x10",
        "status=0x20",
        "polls=1",
    ] {
        assert!(error.contains(detail), "missing {detail}: {error}");
    }
    assert!(writes_to(&fake.events(), REG_AUTH_CONTROL_STATUS, false).is_empty());
}

#[test]
fn mfi_rejects_zero_external_data_lengths() {
    let fake = FakeI2c::new(2, 0, 128);
    let error = match MfiDeviceI2C::from_hardware(fake.hardware()) {
        Ok(_) => panic!("empty certificate accepted"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("zero data length"));
    assert!(error.contains("reg=0x30"));
    assert!(reads_from(&fake.events(), REG_CERT_DATA).is_empty());
    let fake = FakeI2c::new(3, 608, 0);
    let error = fake.hardware().sign(&[0x71; 32]).unwrap_err().to_string();
    assert!(error.contains("zero data length"));
    assert!(error.contains("reg=0x11"));
    assert!(reads_from(&fake.events(), REG_SIGNATURE_DATA).is_empty());
}

#[test]
fn mfi_mutex_covers_the_entire_signing_transaction() {
    let fake = FakeI2c::new(2, 908, 128);
    let cached = Arc::new(MfiDeviceI2C::from_hardware(fake.hardware()).unwrap());
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    {
        let mut state = fake.0.lock().unwrap();
        state.events.clear();
        state.first_challenge_gate = Some(Gate {
            entered: entered_tx,
            release: release_rx,
        });
    }
    let first_mfi = cached.clone();
    let first = std::thread::spawn(move || first_mfi.generate_challenge_response(&[0xa1; 20]));
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(cached.hardware.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
    let second_mfi = cached.clone();
    let (completed_tx, completed_rx) = mpsc::channel();
    let second = std::thread::spawn(move || {
        completed_tx
            .send(second_mfi.generate_challenge_response(&[0xb2; 33]))
            .unwrap();
    });
    assert!(matches!(
        completed_rx.recv_timeout(Duration::from_millis(50)),
        Err(RecvTimeoutError::Timeout)
    ));
    assert_eq!(fake.events(), [Event::Write(vec![REG_CHALLENGE_LENGTH, 0, 20])]);
    release_tx.send(()).unwrap();
    assert_eq!(first.join().unwrap().unwrap().len(), 128);
    assert_eq!(
        completed_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap()
            .len(),
        128
    );
    second.join().unwrap();
    let writes: Vec<Vec<u8>> = fake
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Write(bytes) if bytes.len() > 1 => Some(bytes),
            _ => None,
        })
        .collect();
    assert_eq!(
        writes,
        [
            vec![REG_CHALLENGE_LENGTH, 0, 20],
            [vec![REG_CHALLENGE_DATA], vec![0xa1; 20]].concat(),
            vec![REG_AUTH_CONTROL_STATUS, AUTH_START],
            vec![REG_CHALLENGE_LENGTH, 0, 33],
            [vec![REG_CHALLENGE_DATA], vec![0xb2; 33]].concat(),
            vec![REG_AUTH_CONTROL_STATUS, AUTH_START],
        ]
    );
}
