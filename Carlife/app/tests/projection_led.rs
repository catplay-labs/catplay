use super::*;
use std::cell::RefCell;

struct Device<'a>(&'a RefCell<Vec<String>>);

impl Write for Device<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .borrow_mut()
            .push(str::from_utf8(bytes).unwrap().to_owned());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Device<'_> {
    fn drop(&mut self) {
        self.0.borrow_mut().push("close".into());
    }
}

#[test]
fn one_lease_tracks_projection_until_car_disconnect_or_worker_exit() {
    let events = RefCell::new(Vec::new());
    let mut lease = None;
    let open = || {
        events.borrow_mut().push("open".into());
        Ok(Device(&events))
    };
    for (car_ready, projecting) in [
        (false, false),
        (true, false),
        (true, false),
        (true, true),
        (true, true),
        (true, false),
        (false, false),
        (false, true),
        (true, true),
        (false, true),
        (true, false),
    ] {
        update_lease(&mut lease, LedState { car_ready, projecting }, open).unwrap();
        assert_eq!(lease.is_some(), car_ready);
    }
    drop(lease);
    assert_eq!(
        *events.borrow(),
        [
            "open", "car\n", "1\n", "car\n", "close", "open", "1\n", "close", "open", "car\n", "close"
        ]
    );
}

#[test]
fn opening_failure_propagates_without_creating_a_projection_lease() {
    let mut lease = None;
    let state = LedState {
        car_ready: true,
        projecting: false,
    };
    let error = update_lease(&mut lease, state, || {
        Err::<Vec<u8>, _>(io::Error::from(io::ErrorKind::PermissionDenied))
    })
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(lease.is_none());
}

#[test]
fn write_failure_propagates_and_releases_the_lease() {
    let mut buffer = [0u8; 4];
    let mut lease = None;
    let ready = LedState {
        car_ready: true,
        projecting: false,
    };
    update_lease(&mut lease, ready, || Ok(&mut buffer[..])).unwrap();
    let projecting = LedState {
        car_ready: true,
        projecting: true,
    };
    let error = update_lease(&mut lease, projecting, || panic!("unexpected reopen")).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    assert!(lease.is_none());
}
