use super::*;
use std::{cell::Cell, rc::Rc};

struct Lease(Rc<Cell<usize>>);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

#[test]
fn projection_lease_is_opened_once_and_released_on_pause_or_worker_exit() {
    let owned = Rc::new(Cell::new(0));
    let mut lease = None;
    let mut opens = 0;
    for active in [false, true, true, true, false, false, true] {
        update_lease(&mut lease, active, || {
            opens += 1;
            owned.set(owned.get() + 1);
            Ok(Lease(owned.clone()))
        })
        .unwrap();
        assert_eq!(owned.get(), usize::from(active));
    }
    assert_eq!(opens, 2);
    drop(lease);
    assert_eq!(owned.get(), 0);
}

#[test]
fn opening_failure_propagates_without_creating_a_projection_lease() {
    let mut lease: Option<()> = None;
    let error = update_lease(&mut lease, true, || Err(io::Error::from(io::ErrorKind::PermissionDenied))).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(lease.is_none());
}
