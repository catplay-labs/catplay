use super::*;

fn request() -> (PairingRequest, oneshot::Receiver<bool>) {
    PairingRequest::new("hci0".into(), "AA:BB:CC:DD:EE:FF".into(), None, 123456)
}

#[tokio::test]
async fn repeated_peer_and_passkey_do_not_reuse_an_old_confirmation() {
    let (first, first_reply) = request();
    let (replacement, replacement_reply) = request();
    assert!(first.same_request(&first.clone()));
    assert!(!first.same_request(&replacement));
    first.reject();
    replacement.accept();
    assert!(!first_reply.await.unwrap());
    assert!(replacement_reply.await.unwrap());
}

#[test]
fn pairing_debug_never_formats_the_passkey() {
    let (request, _reply) = request();
    let text = format!("{request:?}");
    assert!(text.contains("hci0"));
    assert!(!text.contains("123456"));
}

#[test]
fn accepted_request_remains_active_until_bluez_finishes_or_cancels() {
    let store = BluezPinAgentStore {
        pending: Arc::new(Mutex::new(None)),
    };
    let (first, mut reply) = request();
    store.store(first.clone());
    first.clone().accept();
    assert!(reply.try_recv().unwrap());
    assert!(store.get_pending().is_none()); // original CarPlay responder semantics
    assert!(store.get_active().unwrap().same_request(&first));
    first.finish();
    assert!(store.get_active().is_none());
    let (next, mut reply) = request();
    store.store(next.clone());
    next.clone().accept();
    assert!(reply.try_recv().unwrap());
    next.reject();
    assert!(store.get_active().is_none());
}

#[tokio::test(start_paused = true)]
async fn failed_bonded_read_still_checks_paired_immediately() {
    let (req, _reply) = request();
    let start = time::Instant::now();
    let ready = BluezPinAgent::wait_for_pairing("test-device", &req, |key| {
        std::future::ready(match key {
            "Bonded" => Err(dbus::Error::new_failed("property unavailable")),
            "Paired" => Ok(true),
            _ => unreachable!(),
        })
    })
    .await;
    assert!(ready);
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn bonded_or_paired_can_authorize_trust_after_transient_read_errors() {
    for success in ["Bonded", "Paired"] {
        let (req, mut reply) = request();
        req.clone().accept();
        assert!(reply.try_recv().unwrap());
        let mut keys = Vec::new();
        let start = time::Instant::now();
        let ready = BluezPinAgent::wait_for_pairing("test-device", &req, |key| {
            keys.push(key);
            std::future::ready(if keys.len() <= 2 {
                Err(dbus::Error::new_failed("temporary property failure"))
            } else {
                Ok(key == success)
            })
        })
        .await;
        assert!(ready);
        assert_eq!(time::Instant::now() - start, Duration::from_millis(250));
        assert_eq!(
            keys,
            if success == "Bonded" {
                vec!["Bonded", "Paired", "Bonded"]
            } else {
                vec!["Bonded", "Paired", "Bonded", "Paired"]
            }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn slow_confirmation_has_thirty_seconds_including_property_reads() {
    let (req, _reply) = request();
    let start = time::Instant::now();
    assert!(
        BluezPinAgent::wait_for_pairing("test-device", &req, |_| {
            std::future::ready(Ok(start.elapsed() >= Duration::from_secs(29)))
        })
        .await
    );
    assert_eq!(start.elapsed(), Duration::from_secs(29));

    let start = time::Instant::now();
    assert!(
        !BluezPinAgent::wait_for_pairing("test-device", &req, |_| async {
            time::sleep(Duration::from_secs(31)).await;
            Ok(true)
        })
        .await
    );
    assert_eq!(start.elapsed(), Duration::from_secs(30));
}

#[tokio::test]
async fn late_positive_property_cannot_trust_a_cancelled_released_or_replaced_request() {
    for action in ["cancel", "release", "replace"] {
        let (agent, store) = BluezPinAgent::new(|| {});
        let (req, mut reply) = request();
        store.store(req.clone());
        req.clone().accept();
        assert!(reply.try_recv().unwrap());
        let (next, _next_reply) = request();
        let ready = BluezPinAgent::wait_for_pairing("test-device", &req, |_| async {
            match action {
                "cancel" => agent.cancel(),
                "release" => agent.release(),
                "replace" => store.store(next.clone()),
                _ => unreachable!(),
            }
            Ok(true)
        })
        .await;
        assert!(!ready);
        assert!(req.is_finished());
        if action == "replace" {
            assert!(store.get_pending().unwrap().same_request(&next));
            assert!(!next.is_finished());
        } else {
            assert!(store.get_active().is_none());
        }
    }
}

impl BluezPinAgentStore {
    pub(crate) fn with_test_request(request: PairingRequest) -> Self {
        let (_, store) = BluezPinAgent::new(|| {});
        store.store(request);
        store
    }
}

#[tokio::test(start_paused = true)]
async fn preexisting_bond_can_set_trust_without_dismissing_numeric_comparison() {
    for (bonded, paired) in [(true, false), (false, true), (true, true)] {
        let (agent, store) = BluezPinAgent::new(|| {});
        let (req, mut reply) = request();
        store.store(req.clone());
        req.clone().accept_with_prompt();
        assert!(reply.try_recv().unwrap());
        assert!(store.get_pending().is_none());
        assert!(
            BluezPinAgent::wait_for_pairing("test", &req, |key| {
                std::future::ready(Ok(if key == "Bonded" { bonded } else { paired }))
            })
            .await
        );
        req.trust_completed();
        time::sleep(Duration::from_secs(5)).await;
        assert!(store.get_active().unwrap().same_request(&req));
        agent.cancel();
        assert!(req.is_finished());
        assert!(store.get_active().is_none());
    }
}

#[test]
fn trust_and_prompt_can_complete_in_either_order_and_legacy_accept_needs_no_prompt() {
    for trust_first in [false, true] {
        let (req, mut reply) = request();
        req.clone().accept_with_prompt();
        assert!(reply.try_recv().unwrap());
        if trust_first {
            req.trust_completed();
            assert!(!req.is_finished());
            req.dismiss_prompt();
        } else {
            req.dismiss_prompt();
            assert!(!req.is_finished());
            req.trust_completed();
        }
        assert!(req.is_finished());
    }
    let (legacy, mut reply) = request();
    legacy.clone().accept();
    assert!(reply.try_recv().unwrap());
    legacy.trust_completed();
    assert!(legacy.is_finished());
}

#[test]
fn cancelled_request_cannot_be_reactivated_by_late_accept_or_trust() {
    let (req, mut reply) = request();
    req.clone().reject();
    req.clone().accept_with_prompt();
    req.trust_completed();
    assert!(!reply.try_recv().unwrap());
    assert!(req.is_finished());
}
