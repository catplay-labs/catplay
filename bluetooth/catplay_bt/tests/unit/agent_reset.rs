use super::*;

#[test]
fn unregister_before_bond_reset_retires_accepted_and_pending_requests() {
    for accepted in [true, false] {
        let mut manager = BluezManager::new();
        let (request, mut reply) = PairingRequest::new("hci0".into(), "AA:BB:CC:DD:EE:FF".into(), None, 42);
        manager.agent_store = Some(BluezPinAgentStore::with_test_request(request.clone()));
        if accepted {
            request.clone().accept();
        }
        manager.unregister_pin_agent();
        assert_eq!(reply.try_recv().unwrap(), accepted);
        assert!(request.is_finished());
        assert!(manager.get_active_pairing_request().is_none());
    }
}
