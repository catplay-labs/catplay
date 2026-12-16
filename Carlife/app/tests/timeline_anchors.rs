use super::*;
use openlife_md::{subscription, wire, wire::Message as _};

#[tokio::test(flavor = "current_thread")]
async fn repeated_navi_states_late_mic_and_long_subscription_are_distinct() {
    let (link, monitor) = fixture();
    let d = monitor.diagnostics();
    d.set_debug(true);
    let trace = Trace::new(TraceRole::Md);
    let (mut rx, mut tx, mut hu) = traced_transport(&trace, &link, &monitor);
    for state in [1, 2, 1, 2, 1] {
        transfer(&mut tx, &mut hu, id::MODULE_STATUS, 0, &openlife_md::proto::module_status(2, state)).await;
    }
    transfer(&mut tx, &mut hu, id::MIC_RECORD_END, 0, &[]).await;
    transfer(&mut hu, &mut rx, id::VR_MIC_DATA, 42, &[0; 512]).await;
    transfer(&mut tx, &mut hu, id::MIC_RECOG_START, 0, &[]).await;
    transfer(&mut hu, &mut rx, id::VR_MIC_DATA, 0, &[0; 640]).await;
    let modules = (0..33)
        .map(|i| openlife_md::Subscription {
            module: if i == 32 { subscription::TURN_BY_TURN } else { 1 },
            supported: None,
            frequency: None,
        })
        .collect::<Vec<_>>();
    transfer(&mut hu, &mut rx, id::HU_DATA_SUBSCRIBE_START, 0, &subscription::encode(&modules)).await;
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
    assert_eq!(fields("MODULE_STATUS")[0]["stage"], "written");
    assert_eq!(fields("audio.first")[0]["pts_ms"], 42);
    assert_eq!(fields("audio.first")[1]["pts_ms"], 0);
    assert_eq!(fields("audio.last")[0]["reason"], "MIC_RECOG_START");
    let start = fields("HU_DATA_SUBSCRIBE_START")[0];
    assert_eq!(start["stage"], "received");
    assert_eq!(start["module_count"], 33);
    assert_eq!(start["modules_truncated"], true);
    assert_eq!(start["turn_by_turn"], true);
}

#[tokio::test(flavor = "current_thread")]
async fn wire_anchors_keep_numeric_presence_and_exclude_road_names() {
    let (link, monitor) = fixture();
    let d = monitor.diagnostics();
    d.set_debug(true);
    let trace = Trace::new(TraceRole::Md);
    let (_rx, mut tx, mut hu) = traced_transport(&trace, &link, &monitor);
    transfer(
        &mut tx,
        &mut hu,
        id::MODULE_STATUS,
        0,
        &wire::ModuleStatusList {
            count: 3,
            entries: vec![
                wire::ModuleStatus {
                    module: Some(2),
                    state: Some(0),
                },
                wire::ModuleStatus {
                    module: None,
                    state: Some(1),
                },
                wire::ModuleStatus {
                    module: Some(4),
                    state: None,
                },
            ],
        }
        .encode_to_vec(),
    )
    .await;
    transfer(
        &mut tx,
        &mut hu,
        id::NEXT_TURN,
        0,
        &wire::NextTurn {
            action: Some(3),
            next_turn: Some(24),
            road_name: Some("private-road".into()),
            total_distance: None,
            remaining_distance: Some(0),
        }
        .encode_to_vec(),
    )
    .await;
    for service in [id::MODULE_STATUS, id::NEXT_TURN] {
        transfer(&mut tx, &mut hu, service, 0, &[0x80]).await;
    }
    let trace = d.timeline_snapshot();
    let events = trace["events"].as_array().unwrap();
    assert_eq!(events[1]["fields"]["modules"], json!([[2, 0]]));
    let turn = &events[2]["fields"];
    assert_eq!(turn["action"], 3);
    assert_eq!(turn["turn"], 24);
    assert_eq!(turn["remaining_distance"], 0);
    assert!(turn.get("total_distance").is_none());
    assert!(!trace.to_string().contains("private-road"));
    assert_eq!(events[3]["fields"]["decode_error"], true);
    assert_eq!(events[4]["fields"]["decode_error"], true);
}
