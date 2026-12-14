//! The global logger is installed only in this test process.
use catplay_carlife_app::initialize_logging;
use openlife_md::{Media, outlet::Outlet};

#[test]
fn openlife_warnings_and_debug_events_share_the_bounded_web_log() {
    let monitor = initialize_logging().unwrap();
    let diagnostics = monitor.diagnostics();
    let outlet = Outlet::new();
    let sink = outlet.sink();
    let _stalled = outlet.take_media().unwrap();
    for _ in 0..29 {
        sink.media(Media::Pcm {
            timestamp_ms: 0,
            data: vec![0; 4],
        });
    }
    tracing::info!(target: "openlife_md::session", "hidden-session-info");
    let status = diagnostics.status();
    let normal = status["log_tail"].as_str().unwrap();
    assert!(normal.contains("carlife.outlet_backlog_dropped channel=media"), "{normal}");
    assert!(!normal.contains("hidden-session-info"));
    diagnostics.set_debug(true);
    tracing::info!(target: "openlife_md::session", "carlife.session_up version=2");
    tracing::warn!(target: "openlife_md::session", "carlife.command_dropped bytes=9 body=SENSITIVE_FRAME");
    tracing::info!(target: "openlife_md::session", "carlife.msg.recv service_type=1 cuid=SENSITIVE_ID");
    tracing::info!(target: "openlife_md::session", "carlife.msg.recv service_type=2 antennaState=1 latitude=SENSITIVE_FIX");
    let export = diagnostics.export();
    let log = export["log"]["text"].as_str().unwrap();
    assert!(log.contains("carlife.session_up version=2"));
    assert!(log.contains("carlife.command_dropped bytes=9 body=SENSITIVE_FRAME"));
    assert!(log.contains("cuid=SENSITIVE_ID"));
    assert!(log.contains("antennaState=1 latitude=SENSITIVE_FIX"));
    diagnostics.set_debug(false);
    assert!(
        !diagnostics
            .export()
            .to_string()
            .contains("carlife.session_up")
    );
}
