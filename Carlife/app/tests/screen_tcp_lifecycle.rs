use super::*;
use crate::{diagnostics::Diagnostics, proxy_rpc::proxy_screen::Screen};
use catplay_carplay::{
    cipher::AirPlayStreamEncryption,
    clock::MediaClockSession,
    screen::rx::{ScreenReceiverSession, ScreenReceiverSink},
};
use catplay_tokio::TcpHelper;
use catplay_util::AsyncShutdown;

#[tokio::test]
async fn official_screen_tcp_open_precedes_first_message_and_survives_record_ordering() {
    for record_first in [false, true] {
        let link = CarManager::new(Config::default());
        let video = link.0.outlet.take_video().unwrap();
        link.0.video_enabled.store(true, Ordering::Release);
        let ui = Bytes::from_static(&[0, 0, 0, 1, 0x65, 1]);
        let mut screen = Screen::new(link.clone(), Monitor::new(Diagnostics::new()), 1);
        link.open_phone(1); // Receiver::on_initial_setup, after the shared session lock.
        screen.init().await.unwrap();
        if record_first {
            link.record_phone(1);
        }
        assert_ne!(link.ui_state(), UiState::Hidden, "SETUP/init is only a listener");
        link.ui_video(ui.clone(), 1);
        let session = ScreenReceiverSession::new(
            AirPlayStreamEncryption::None,
            1,
            Duration::ZERO,
            Box::new(screen),
            Box::new(MediaClockSession::new()),
        );
        let (mut helper, address) = TcpHelper::accept_once("127.0.0.1:0", session).unwrap();
        let socket = tokio::net::TcpStream::connect(address).await.unwrap();
        // Send no messages: only the actual TCP accept may announce stream open.
        tokio::time::timeout(Duration::from_secs(1), async {
            while !link.0.video_source.lock().unwrap().screen_open() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("official TCP ingress forwards on_connected to the adapter");
        assert_eq!(link.ui_state(), UiState::Hidden, "TCP open stops UI even before RECORD");
        if !record_first {
            link.record_phone(1);
        }
        assert_eq!(link.ui_state(), UiState::Hidden);
        assert!(!link.phone_projection_active());
        assert!(!link.0.video_source.lock().unwrap().phone_ready());
        link.ui_video(ui.clone(), 2);
        assert!(video.try_recv().is_none());
        helper.shutdown().await;
        drop(socket);
        assert!(matches!(link.ui_state(), UiState::Connecting { .. }));
        link.ui_video(ui.clone(), 3);
        assert_eq!(video.try_recv().unwrap().data, ui);
    }
}
