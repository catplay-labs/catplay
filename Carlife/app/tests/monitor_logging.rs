use super::*;
use log::Log;

#[test]
fn connection_page_logs_exclude_upstream_draw_text_pin() {
    let diagnostics = Diagnostics::new();
    let logger = Logger(Monitor::new(diagnostics.clone()));
    for debug in [false, true] {
        diagnostics.set_debug(debug);
        logger.log(
            &log::Record::builder()
                .args(format_args!("Finished OP DrawText PIN_SENTINEL_123456"))
                .level(log::Level::Warn)
                .target("catplay_fb::renderer")
                .build(),
        );
        logger.log(
            &log::Record::builder()
                .args(format_args!("UI_RENDER_ERROR_CONTEXT"))
                .level(log::Level::Error)
                .target("catplay_fb::renderer")
                .build(),
        );
        let status = diagnostics.status().to_string();
        assert!(!status.contains("PIN_SENTINEL_123456"));
        assert!(status.contains("UI_RENDER_ERROR_CONTEXT"));
    }
}
#[test]
fn normal_and_debug_logs_do_not_contain_authentication_payload_dumps() {
    let diagnostics = Diagnostics::new();
    let logger = Logger(Monitor::new(diagnostics.clone()));
    for debug in [false, true] {
        diagnostics.set_debug(debug);
        for target in [
            "catplay_carplay::events::events_client",
            "catplay_carplay::rtsp_session::rtsp_receiver",
        ] {
            logger.log(
                &log::Record::builder()
                    .args(format_args!("Event socket: -> AUTH_SECRET_MARKER_123"))
                    .level(log::Level::Warn)
                    .target(target)
                    .build(),
            );
        }
        logger.log(
            &log::Record::builder()
                .args(format_args!("normal-context-error"))
                .level(log::Level::Warn)
                .target("runtime")
                .build(),
        );
        let status = diagnostics.status().to_string();
        assert!(!status.contains("AUTH_SECRET_MARKER_123"));
        assert!(status.contains("normal-context-error"));
    }
}
