// SPDX-FileCopyrightText: 2025-2026 Lasse Heitgres
// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms: see NOTICE

//! Hardware-only MFi. These synchronous trait methods belong on blocking workers.
//!
//! Based on LIVI by Lasse Heitgres (https://github.com/f-io/LIVI).
//! Adapted from commit 35223bff6ac9e6da2372e6eaa512fd3b87be95b0:
//! - native/crates/iap2-mfi/src/lib.rs: register, challenge and timing constants.
//! - native/crates/iap2-mfi/src/linux.rs: set_slave, retry, read_reg,
//!   write_reg, read_len, protocol_major, read_certificate and
//!   generate_challenge_response. Bus discovery, GPIO and file keys are omitted.
//! I/O failures retain context instead of becoming booleans. Initialization
//! caches the protocol and certificate, and authentication starts exactly once.

use crate::{MfiDevice, MfiI2cError, MfiResult};
use std::{
    backtrace::Backtrace,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::fd::AsRawFd,
    sync::Mutex,
    thread::sleep,
    time::{Duration, Instant},
};

const CHALLENGE_MIN: usize = 1;
const CHALLENGE_MAX: usize = 128;
const REG_PROTOCOL_MAJOR: u8 = 0x02;
const REG_ERROR_CODE: u8 = 0x05;
const REG_AUTH_CONTROL_STATUS: u8 = 0x10;
const REG_SIGNATURE_LENGTH: u8 = 0x11;
const REG_SIGNATURE_DATA: u8 = 0x12;
const REG_CHALLENGE_LENGTH: u8 = 0x20;
const REG_CHALLENGE_DATA: u8 = 0x21;
const REG_CERT_LENGTH: u8 = 0x30;
const REG_CERT_DATA: u8 = 0x31;
const AUTH_START: u8 = 0x01;
const AUTH_DONE: u8 = 0x10;
const BUSY_RETRY: Duration = Duration::from_micros(500);
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const AUTH_POLL: Duration = Duration::from_millis(10);
const AUTH_TIMEOUT: Duration = Duration::from_secs(3);
const I2C_SLAVE: libc::c_ulong = 0x0703;

// File and the regression fake use the same Read/Write protocol implementation.
trait I2cIo: Read + Write + Send {}
impl<T: Read + Write + Send> I2cIo for T {}

struct Hardware {
    file: Box<dyn I2cIo>,
    bus: u32,
    address: u8,
}

impl Hardware {
    fn io_error(&self, reg: u8, operation: &str, attempts: usize, error: &io::Error) -> MfiI2cError {
        MfiI2cError::Other(format!(
            "MFi I2C {operation} bus={} address=0x{:02x} reg=0x{reg:02x} attempts={attempts}: {error:?}; backtrace={}",
            self.bus,
            self.address,
            Backtrace::force_capture()
        ))
    }

    // Adapted from LIVI I2cCoprocessor::retry; each error remains observable.
    fn retry(
        &mut self,
        reg: u8,
        operation: &str,
        deadline: Instant,
        mut op: impl FnMut(&mut dyn I2cIo) -> io::Result<()>,
    ) -> MfiResult<()> {
        let mut attempts = 0;
        loop {
            attempts += 1;
            match op(self.file.as_mut()) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    let retry = Instant::now() < deadline;
                    log::warn!(
                        "MFi I2C {operation} bus={} address=0x{:02x} reg=0x{reg:02x} attempt={attempts} retry={retry} error={error:?}; backtrace={}",
                        self.bus,
                        self.address,
                        Backtrace::capture()
                    );
                    if !retry {
                        return Err(self.io_error(reg, operation, attempts, &error));
                    }
                    sleep(BUSY_RETRY);
                }
            }
        }
    }

    // Select and read are separate syscalls, as in LIVI, with independent retries.
    // A read NACK never repeats an already successful register selection.
    fn read_reg_until(&mut self, reg: u8, n: usize, deadline: Instant) -> MfiResult<Vec<u8>> {
        self.retry(reg, "register select", deadline, |file| file.write_all(&[reg]))?;
        let mut buf = vec![0; n];
        self.retry(reg, "read", deadline, |file| file.read_exact(&mut buf))?;
        Ok(buf)
    }

    fn read_reg(&mut self, reg: u8, n: usize) -> MfiResult<Vec<u8>> {
        // LIVI gives each I/O phase its own timeout. Time spent waking/selecting
        // the chip must not consume the following read's retry window.
        self.retry(reg, "register select", Instant::now() + IO_TIMEOUT, |file| file.write_all(&[reg]))?;
        let mut bytes = vec![0; n];
        self.retry(reg, "read", Instant::now() + IO_TIMEOUT, |file| file.read_exact(&mut bytes))?;
        Ok(bytes)
    }

    fn write_reg(&mut self, reg: u8, data: &[u8]) -> MfiResult<()> {
        let mut frame = Vec::with_capacity(data.len() + 1);
        frame.push(reg);
        frame.extend_from_slice(data);
        self.retry(reg, "write", Instant::now() + IO_TIMEOUT, |file| file.write_all(&frame))
    }

    fn read_len(&mut self, reg: u8) -> MfiResult<usize> {
        let value = self.read_reg(reg, 2)?;
        let size = u16::from_be_bytes([value[0], value[1]]) as usize;
        if size == 0 {
            return Err(MfiI2cError::Other(format!(
                "MFi zero data length bus={} address=0x{:02x} reg=0x{reg:02x}",
                self.bus, self.address
            )));
        }
        Ok(size)
    }

    fn certificate(&mut self) -> MfiResult<Vec<u8>> {
        let size = self.read_len(REG_CERT_LENGTH)?;
        self.read_reg(REG_CERT_DATA, size)
    }

    fn start_auth(&mut self) -> MfiResult<()> {
        let frame = [REG_AUTH_CONTROL_STATUS, AUTH_START];
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut attempts = 0;
        loop {
            attempts += 1;
            match self.file.write(&frame) {
                Ok(written) if written == frame.len() => return Ok(()),
                Ok(written) => {
                    let error = io::Error::new(
                        io::ErrorKind::WriteZero,
                        format!("AUTH_START short write {written}/{}", frame.len()),
                    );
                    return Err(self.io_error(REG_AUTH_CONTROL_STATUS, "AUTH_START write", attempts, &error));
                }
                Err(error) => {
                    // Linux I2C reports address/data NACK as ENXIO/EREMOTEIO (121).
                    // A busy chip can NACK after CHALLENGE_DATA. Retry until ACK;
                    // an acknowledged START is never repeated during polling.
                    let retry = matches!(error.raw_os_error(), Some(libc::ENXIO | 121)) && Instant::now() < deadline;
                    log::warn!(
                        "MFi I2C AUTH_START bus={} address=0x{:02x} attempt={attempts} retry={retry} error={error:?}; backtrace={}",
                        self.bus,
                        self.address,
                        Backtrace::capture()
                    );
                    if !retry {
                        return Err(self.io_error(REG_AUTH_CONTROL_STATUS, "AUTH_START write", attempts, &error));
                    }
                    sleep(BUSY_RETRY);
                }
            }
        }
    }

    fn wait_for_signature(&mut self, deadline: Instant) -> MfiResult<()> {
        let mut polls = 0;
        loop {
            polls += 1;
            let status = self.read_reg_until(REG_AUTH_CONTROL_STATUS, 1, deadline)?[0];
            if status == AUTH_DONE {
                return Ok(());
            }
            if status & 0x80 != 0 {
                let code = self
                    .read_reg_until(REG_ERROR_CODE, 1, deadline)
                    .map_err(|error| {
                        MfiI2cError::Other(format!(
                            "MFi authentication failed bus={} address=0x{:02x} reg=0x{REG_AUTH_CONTROL_STATUS:02x} polls={polls} status=0x{status:02x}; error-code read failed: {error}",
                            self.bus, self.address
                        ))
                    })?[0];
                return Err(MfiI2cError::Other(format!(
                    "MFi authentication failed bus={} address=0x{:02x} reg=0x{REG_AUTH_CONTROL_STATUS:02x} polls={polls} status=0x{status:02x} code=0x{code:02x}",
                    self.bus, self.address
                )));
            }
            // In particular, 0x20 is pending, not a reason to start again.
            let retry = Instant::now() < deadline;
            log::debug!(
                "MFi authentication pending bus={} address=0x{:02x} reg=0x{REG_AUTH_CONTROL_STATUS:02x} poll={polls} status=0x{status:02x} retry={retry}",
                self.bus,
                self.address
            );
            if !retry {
                return Err(MfiI2cError::Other(format!(
                    "MFi authentication timeout bus={} address=0x{:02x} reg=0x{REG_AUTH_CONTROL_STATUS:02x} polls={polls} status=0x{status:02x}",
                    self.bus, self.address
                )));
            }
            sleep(AUTH_POLL);
        }
    }

    fn sign(&mut self, challenge: &[u8]) -> MfiResult<Vec<u8>> {
        let n = challenge.len();
        if !(CHALLENGE_MIN..=CHALLENGE_MAX).contains(&n) {
            return Err(MfiI2cError::Other(format!(
                "MFi challenge must be 1..=128 bytes, got {n}; bus={} address=0x{:02x}",
                self.bus, self.address
            )));
        }
        self.write_reg(REG_CHALLENGE_LENGTH, &(n as u16).to_be_bytes())?;
        self.write_reg(REG_CHALLENGE_DATA, challenge)?;
        self.start_auth()?;

        sleep(AUTH_POLL);
        self.wait_for_signature(Instant::now() + AUTH_TIMEOUT)?;
        let size = self.read_len(REG_SIGNATURE_LENGTH)?;
        self.read_reg(REG_SIGNATURE_DATA, size)
    }
}

// Adapted from LIVI set_slave: I2C_SLAVE expects a scalar, never an address pointer.
fn set_slave(file: &File, bus: u32, address: u8) -> MfiResult<()> {
    // SAFETY: file is open for this call and I2C_SLAVE takes the address by value.
    let result = unsafe { libc::ioctl(file.as_raw_fd(), I2C_SLAVE as _, address as libc::c_ulong) };
    if result < 0 {
        return Err(MfiI2cError::Other(format!(
            "MFi I2C_SLAVE bus={bus} address=0x{address:02x} reg=n/a attempts=1: {:?}; backtrace={}",
            io::Error::last_os_error(),
            Backtrace::force_capture()
        )));
    }
    Ok(())
}

pub struct MfiDeviceI2C {
    hardware: Mutex<Hardware>,
    protocol_major: u8,
    certificate: Vec<u8>,
}

impl MfiDeviceI2C {
    pub fn new(bus: u32, address: u8) -> MfiResult<Self> {
        if address > 0x7f {
            return Err(format!("MFi address must be 7 bit; bus={bus} address=0x{address:02x}").into());
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/dev/i2c-{bus}"))
            .map_err(|error| {
                format!(
                    "open MFi bus={bus} address=0x{address:02x} reg=n/a attempts=1: {error:?}; backtrace={}",
                    Backtrace::force_capture()
                )
            })?;
        set_slave(&file, bus, address)?;
        let cached = Self::from_hardware(Hardware {
            file: Box::new(file),
            bus,
            address,
        })?;
        log::info!(
            "MFi hardware cached bus={bus} address=0x{address:02x} protocol_major={} certificate_bytes={}",
            cached.protocol_major,
            cached.certificate.len()
        );
        Ok(cached)
    }

    fn from_hardware(mut hardware: Hardware) -> MfiResult<Self> {
        let protocol_major = hardware.read_reg(REG_PROTOCOL_MAJOR, 1)?[0];
        let certificate = hardware.certificate()?;
        Ok(Self {
            hardware: Mutex::new(hardware),
            protocol_major,
            certificate,
        })
    }
}

impl MfiDevice for MfiDeviceI2C {
    fn protocol_major(&self) -> MfiResult<u8> {
        Ok(self.protocol_major)
    }

    fn read_certificate(&self) -> MfiResult<Vec<u8>> {
        Ok(self.certificate.clone())
    }

    fn generate_challenge_response(&self, challenge: &[u8]) -> MfiResult<Vec<u8>> {
        self.hardware
            .lock()
            .expect("MFi hardware mutex poisoned")
            .sign(challenge)
    }
}

#[cfg(test)]
#[path = "../tests/unit/i2c.rs"]
mod tests;
