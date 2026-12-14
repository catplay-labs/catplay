use std::sync::{Mutex, MutexGuard, Once};

use super::*;

struct CapturedLogs(Mutex<Vec<String>>);

impl log::Log for CapturedLogs {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        self.0.lock().unwrap().push(record.args().to_string());
    }

    fn flush(&self) {}
}

static LOGS: CapturedLogs = CapturedLogs(Mutex::new(Vec::new()));
static LOGGER_INIT: Once = Once::new();
static TEST_LOCK: Mutex<()> = Mutex::new(());

fn capture_logs() -> MutexGuard<'static, ()> {
    let guard = TEST_LOCK.lock().unwrap();
    LOGGER_INIT.call_once(|| {
        log::set_logger(&LOGS).expect("install mDNS test logger");
        log::set_max_level(log::LevelFilter::Warn);
    });
    LOGS.0.lock().unwrap().clear();
    guard
}

fn announcer() -> MdnsAnnouncer {
    MdnsAnnouncer {
        iface: "test0".into(),
        ifindex: 7,
        iface_v4_addrs: vec![Ipv4Addr::LOCALHOST],
        ll_addr: None,
        // Only send_to is mocked; these real sockets provide the production socket boundary.
        sock_v4: Some(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()),
        sock_v6: Some(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()),
    }
}

#[test]
fn both_families_accept_the_datagram() {
    let _guard = capture_logs();
    let announcer = announcer();
    let mut destinations = Vec::new();
    announcer
        .send_mdns_with(|_, destination| {
            destinations.push(destination);
            Ok(12)
        })
        .unwrap();
    assert_eq!(
        destinations,
        [
            SocketAddr::V4(SocketAddrV4::new(MDNS_MCAST_V4, MDNS_PORT)),
            SocketAddr::V6(SocketAddrV6::new(MDNS_MCAST_V6, MDNS_PORT, 0, 7)),
        ]
    );
    assert!(LOGS.0.lock().unwrap().is_empty());
}

#[test]
fn one_family_failure_is_logged_while_the_other_succeeds() {
    let _guard = capture_logs();
    let announcer = announcer();
    for fail_ipv4 in [true, false] {
        LOGS.0.lock().unwrap().clear();
        announcer
            .send_mdns_with(|_, destination| {
                if destination.is_ipv4() == fail_ipv4 {
                    Err(io::Error::new(
                        io::ErrorKind::NetworkUnreachable,
                        "multicast route unavailable",
                    ))
                } else {
                    Ok(12)
                }
            })
            .unwrap();
        let logs = LOGS.0.lock().unwrap();
        assert_eq!(logs.len(), 1);
        assert!(logs[0].contains(if fail_ipv4 { "IPv4" } else { "IPv6" }));
        assert!(logs[0].contains("interface test0"));
        assert!(logs[0].contains(if fail_ipv4 {
            "224.0.0.251:5353"
        } else {
            "[ff02::fb%7]:5353"
        }));
        assert!(logs[0].contains("multicast route unavailable"));
    }
}

#[test]
fn all_family_failures_return_an_error_and_log_each_destination() {
    let _guard = capture_logs();
    let err = announcer()
        .send_mdns_with(|_, _| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "multicast blocked",
            ))
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert!(err.to_string().contains("interface test0"));
    let logs = LOGS.0.lock().unwrap();
    assert_eq!(logs.len(), 2);
    for (log, family, destination) in [
        (&logs[0], "IPv4", "224.0.0.251:5353"),
        (&logs[1], "IPv6", "[ff02::fb%7]:5353"),
    ] {
        assert!(log.contains(family));
        assert!(log.contains("interface test0"));
        assert!(log.contains(destination));
        assert!(log.contains("multicast blocked"));
    }
}

#[test]
fn public_send_reports_real_socket_errors() {
    let _guard = capture_logs();
    // UDP cannot accept a 64 KiB datagram. No packet is emitted by this test.
    let err = announcer().send_mdns(&vec![0; 65536]).unwrap_err();
    assert!(err.to_string().contains("send failed on interface test0"));
    assert_eq!(LOGS.0.lock().unwrap().len(), 2);
}

#[test]
fn no_sockets_is_not_reported_as_success() {
    let _guard = capture_logs();
    let mut announcer = announcer();
    announcer.sock_v4 = None;
    announcer.sock_v6 = None;
    let err = announcer.send_mdns(&[0; 12]).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::AddrNotAvailable);
    assert!(err.to_string().contains("interface test0"));
    assert!(err.to_string().contains("no multicast sockets"));
    assert_eq!(LOGS.0.lock().unwrap().len(), 1);
}

#[test]
fn address_lookup_and_initialization_failures_identify_the_interface() {
    let _guard = capture_logs();
    let iface = "mdns-missing0";
    let (v4, v6) = MdnsAnnouncer::snapshot_iface_addrs(iface).unwrap();
    assert!(v4.is_empty());
    assert!(v6.is_none());
    let logs = LOGS.0.lock().unwrap();
    assert_eq!(logs.len(), 1);
    assert!(logs[0].contains("IPv6 address lookup"));
    assert!(logs[0].contains(iface));
    drop(logs);
    let err = MdnsAnnouncer::new(iface)
        .err()
        .expect("unknown interface must fail initialization");
    assert!(err.to_string().contains(iface));
}
