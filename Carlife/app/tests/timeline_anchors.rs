use super::*;

#[test]
fn repeated_navi_states_late_mic_and_long_subscription_are_distinct() {
    let d = Diagnostics::new();
    d.set_debug(true);
    let sent = |service_type, body| {
        control(
            &d,
            &Message {
                service_type,
                body,
                timestamp_ms: None,
            },
            "MD->HU",
            "written",
        )
    };
    for state in [1, 2, 1, 2, 1] {
        sent(id::MODULE_STATUS, openlife_md::proto::module_status(2, state));
    }
    sent(id::MIC_RECORD_END, vec![]);
    d.audio_packet(AudioPath::Mic, 42, 512, "received");
    sent(id::MIC_RECOG_START, vec![]);
    d.audio_packet(AudioPath::Mic, 0, 640, "received");
    let modules = (0..33)
        .map(|i| openlife_md::Subscription {
            module: if i == 32 { subscription::TURN_BY_TURN } else { 1 },
            supported: None,
            frequency: None,
        })
        .collect::<Vec<_>>();
    control(
        &d,
        &Message {
            service_type: id::HU_DATA_SUBSCRIBE_START,
            body: subscription::encode(&modules),
            timestamp_ms: None,
        },
        "HU->MD",
        "received",
    );
    let snapshot = d.timeline_snapshot();
    let events = snapshot["events"].as_array().unwrap();
    let fields = |name: &str| {
        events
            .iter()
            .filter(|e| e["event"] == name)
            .map(|e| &e["fields"])
            .collect::<Vec<_>>()
    };
    assert_eq!(
        fields("MODULE_STATUS")
            .iter()
            .map(|f| f["modules"][0][1].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [1, 2, 1, 2, 1]
    );
    assert_eq!(fields("audio.first")[1]["pts_ms"], 0);
    assert_eq!(fields("audio.last")[0]["reason"], "MIC_RECOG_START");
    let start = fields("HU_DATA_SUBSCRIBE_START")[0];
    assert_eq!(start["module_count"], 33);
    assert_eq!(start["modules_truncated"], true);
    assert_eq!(start["turn_by_turn"], true);
}
