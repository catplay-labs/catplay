use super::*;
use crate::diagnostics::Diagnostics;
use crate::proxy_rpc::car_to_iphone::Event;
use catplay_carplay::{
    carplay_rx::sink::{AirPlayReceiverHandleImpl, AirPlaySessionGuard},
    clock::TimingClient,
    msg::{Command, SiriAction},
    rtsp_frame::{HttpStatus, RtspDrain, RtspQueue, RtspResponse},
};
use catplay_util::mpsc as q;
use openlife_md::{Command as PanelCommand, Contact, TouchPhase as Phase};

struct Phone {
    events: RtspQueue,
    drain: RtspDrain,
}

impl Phone {
    fn lock(shared: &AirPlayServerShared) -> (Self, AirPlaySessionGuard) {
        let (events, drain) = RtspQueue::fifo();
        let handle = AirPlayReceiverHandleImpl::new(
            Some(events.clone()),
            TimingClient::new().1,
            q::unbounded().0,
            "wlan0",
            true,
            q::channel(1).0,
        );
        (Self { events, drain }, shared.lock(Arc::new(handle)).unwrap())
    }

    async fn read(&mut self) -> Command {
        tokio::time::timeout(Duration::from_secs(1), async {
            while self.events.outgoing_size() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("input request");
        let requests = self.drain.drain();
        assert_eq!(requests.len(), 1);
        Command::deserialize(&requests[0].payload).unwrap()
    }

    async fn report(&mut self) -> Vec<u8> {
        let Command::HidSendReport(hid) = self.read().await else {
            panic!("expected HID report")
        };
        hid.hid_report.into()
    }

    fn ok(&self) {
        self.drain.feed(RtspResponse::new(None, HttpStatus::Ok));
    }
}

fn setup() -> (CarManager, AirPlayServerShared, tokio::task::JoinHandle<AppResult<()>>) {
    setup_with_monitor(Monitor::new(Diagnostics::new()))
}
fn setup_with_monitor(monitor: Monitor) -> (CarManager, AirPlayServerShared, tokio::task::JoinHandle<AppResult<()>>) {
    let link = CarManager::new(Config::default());
    link.0.outlet.take_video().unwrap();
    link.0.video_enabled.store(true, Ordering::Release);
    let task = link.0.input.spawn(monitor);
    (link, AirPlayServerShared::new(), task)
}

fn show(link: &CarManager, owner: u64) {
    link.record_phone(owner);
    link.phone_screen_started(owner, owner);
    link.phone_video(owner, owner, Bytes::from_static(&[0, 0, 0, 1, 0x65, 1]), 1, true);
    assert_eq!(link.ui_state(), UiState::Hidden);
}

fn touch(phase: Phase, x: u16) -> Event {
    Event::Touch(vec![Contact { id: 0, x, y: 100, phase }])
}

#[tokio::test]
async fn connected_screen_without_accepted_idr_does_not_route_phone_input() {
    let (link, shared, worker) = setup();
    let (phone, _guard) = Phone::lock(&shared);
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    assert_eq!(link.ui_state(), UiState::Hidden);
    link.route_input(&shared, touch(Phase::Down, 10));
    link.route_input(&shared, Event::Key { code: PanelCommand::Next });
    link.route_input(&shared, Event::VoiceKey { active: true });
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(phone.events.size(), 0);
    assert_eq!(phone.events.outgoing_size(), 0);
    assert!(!link.phone_projection_active());
    worker.abort();
}

#[tokio::test]
async fn connection_page_touch_gesture_does_not_cross_to_phone() {
    let (link, shared, worker) = setup();
    let (mut phone, _guard) = Phone::lock(&shared);
    link.route_input(&shared, touch(Phase::Down, 10));
    show(&link, 1);
    link.route_input(&shared, touch(Phase::Move, 20));
    link.route_input(&shared, touch(Phase::Up, 30));
    link.route_input(&shared, touch(Phase::Down, 40));
    assert_eq!(&phone.report().await[..3], &[0, 1, 40]);
    worker.abort();
}

#[tokio::test]
async fn stalled_swipe_preserves_last_move_release_and_key_pair() {
    let (link, shared, worker) = setup();
    let (mut phone, _guard) = Phone::lock(&shared);
    show(&link, 1);
    link.route_input(&shared, touch(Phase::Down, 10));
    assert_eq!(&phone.report().await[..3], &[0, 1, 10]);
    for x in 11..=200 {
        link.route_input(&shared, touch(Phase::Move, x));
    }
    link.route_input(&shared, touch(Phase::Up, 201));
    link.route_input(&shared, Event::Key { code: PanelCommand::Prev });
    assert_eq!(phone.events.size(), 1);
    phone.ok();
    assert_eq!(&phone.report().await[..3], &[0, 1, 200]);
    phone.ok();
    assert_eq!(&phone.report().await[..3], &[0, 0, 201]);
    phone.ok();
    assert_eq!(phone.report().await, [5]);
    phone.ok();
    assert_eq!(phone.report().await, [0]);
    worker.abort();
}

#[tokio::test]
async fn full_edge_queue_releases_already_sent_touch_and_recovers() {
    let (link, shared, worker) = setup();
    let (mut phone, _guard) = Phone::lock(&shared);
    show(&link, 1);
    link.route_input(&shared, touch(Phase::Down, 8));
    assert_eq!(&phone.report().await[..3], &[0, 1, 8]);
    for _ in 0..32 {
        link.route_input(&shared, Event::Key { code: PanelCommand::Next });
    }
    link.route_input(&shared, touch(Phase::Up, 15));
    link.route_input(&shared, touch(Phase::Down, 44));
    phone.ok();
    assert_eq!(&phone.report().await[..3], &[0, 0, 8]);
    phone.ok();
    assert_eq!(&phone.report().await[..3], &[0, 1, 44]);
    worker.abort();
}

#[tokio::test]
async fn screen_stop_and_replacement_interrupt_wait_and_require_new_down() {
    for stop_screen in [true, false] {
        let (link, shared, worker) = setup();
        let (mut old, guard) = Phone::lock(&shared);
        show(&link, 1);
        link.route_input(&shared, touch(Phase::Down, 10));
        assert_eq!(old.report().await[1], 1);
        link.route_input(&shared, Event::Key { code: PanelCommand::Next });
        if stop_screen {
            link.phone_screen_stopped(1, 1);
        } else {
            link.record_phone(2);
        }
        assert_eq!(&old.report().await[..3], &[0, 0, 10]);
        assert_eq!(old.events.size(), 0);
        let (mut next, _lock) = if stop_screen {
            (old, guard)
        } else {
            drop(guard);
            Phone::lock(&shared)
        };
        show(&link, if stop_screen { 1 } else { 2 });
        link.route_input(&shared, touch(Phase::Move, 20));
        link.route_input(&shared, touch(Phase::Up, 30));
        link.route_input(&shared, touch(Phase::Down, 40));
        assert_eq!(&next.report().await[..3], &[0, 1, 40]);
        if !stop_screen {
            assert!(!link.release_phone(1));
            link.phone_screen_stopped(1, 1);
            link.route_input(&shared, touch(Phase::Move, 41));
            next.ok();
            assert_eq!(&next.report().await[..3], &[0, 1, 41]);
        }
        worker.abort();
    }
}

#[tokio::test]
async fn interrupted_key_releases_only_on_original_phone() {
    for voice in [false, true] {
        let monitor = Monitor::new(Diagnostics::new());
        let d = monitor.diagnostics().clone();
        d.set_debug(true);
        let (link, shared, worker) = setup_with_monitor(monitor);
        let (mut old, guard) = Phone::lock(&shared);
        show(&link, 1);
        link.route_input(
            &shared,
            if voice {
                Event::VoiceKey { active: true }
            } else {
                Event::Key { code: PanelCommand::Next }
            },
        );
        if voice {
            assert!(matches!(old.read().await, Command::RequestSiri(cmd) if cmd.siri_action == SiriAction::ButtonDown));
            old.ok();
            tokio::task::yield_now().await;
        } else {
            assert_eq!(old.report().await, [4]);
        }
        assert!(link.release_phone(1));
        drop(guard);
        let (mut next, _lock) = Phone::lock(&shared);
        show(&link, 2);
        link.route_input(&shared, Event::VoiceKey { active: false });
        link.route_input(&shared, Event::Key { code: PanelCommand::Prev });
        if voice {
            assert!(matches!(old.read().await, Command::RequestSiri(cmd) if cmd.siri_action == SiriAction::ButtonUp));
            assert!(
                d.timeline_snapshot()["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["fields"]["reason"] == "worker_retired")
            );
        } else {
            assert_eq!(old.report().await, [0]);
        }
        assert_eq!(next.report().await, [5]);
        worker.abort();
    }
}

#[tokio::test]
async fn key_release_survives_negative_reply_and_edge_overload() {
    let (link, shared, worker) = setup();
    let (mut phone, _guard) = Phone::lock(&shared);
    show(&link, 1);
    link.route_input(&shared, Event::Key { code: PanelCommand::Prev });
    assert_eq!(phone.report().await, [5]);
    for _ in 0..33 {
        link.route_input(&shared, Event::Key { code: PanelCommand::Next });
    }
    phone
        .drain
        .feed(RtspResponse::new(None, HttpStatus::BadRequest));
    assert_eq!(phone.report().await, [0]);
    phone.ok();
    assert_eq!(phone.report().await, [4]);
    phone.ok();
    assert_eq!(phone.report().await, [0]);
    worker.abort();
}

#[tokio::test]
async fn paused_display_suppresses_touches_but_keeps_steering_wheel_keys() {
    let (link, shared, worker) = setup();
    let (mut phone, _guard) = Phone::lock(&shared);
    show(&link, 1);
    link.0.video_enabled.store(false, Ordering::Release);
    link.route_input(&shared, touch(Phase::Down, 8));
    link.route_input(&shared, Event::Key { code: PanelCommand::Next });
    assert_eq!(phone.report().await, [4]);
    phone.ok();
    assert_eq!(phone.report().await, [0]);
    phone.ok();
    link.route_input(&shared, Event::VoiceKey { active: true });
    assert!(matches!(phone.read().await, Command::RequestSiri(cmd) if cmd.siri_action == SiriAction::ButtonDown));
    worker.abort();
}

#[tokio::test]
async fn openlife_honda_routes_two_contacts_media_and_voice_keys_once() {
    use openlife_md::{InputEvent, Point, PointAction, proto, wire, wire::Message as _};
    let link = CarManager::new(Config::default());
    let shared = AirPlayServerShared::new();
    let (mut phone, _guard) = Phone::lock(&shared);
    let mut peer = peer::Peer::connect_phone(&link, shared).await;
    let diagnostics = peer.monitor.diagnostics().clone();
    diagnostics.set_debug(true);
    let worker = link.0.input.spawn(peer.monitor.clone());
    show(&link, 1);
    assert!(matches!(phone.read().await, Command::ForceKeyFrame(_)));
    phone.ok();
    let down = InputEvent::Action {
        touch: proto::TouchAction { action: 0, x: 10, y: 12 },
        second: None,
    };
    for _ in 0..2 {
        peer.send(down.service_type(), &down.encode()).await;
    }
    assert_eq!(&phone.report().await[..6], &[0, 1, 10, 0, 12, 0]);
    phone.ok();
    let second = InputEvent::Point {
        action: PointAction::PointerDown,
        first: Point { x: 10, y: 12 },
        second: Some(Point { x: 20, y: 24 }),
    };
    peer.send(second.service_type(), &second.encode()).await;
    assert_eq!(&phone.report().await[6..], &[1, 1, 20, 0, 24, 0]);
    phone.ok();
    let status = diagnostics.status();
    assert_eq!(
        status["touch"].as_array().unwrap().last().unwrap()["msg_id"],
        id::TOUCH_POINTER_DOWN
    );
    assert_eq!(status["sections"]["hid"]["contacts"][1]["x"], 20);
    for (input, expected) in [(InputEvent::Key(0x10), 4), (InputEvent::Key(0x1f), 1)] {
        peer.send(input.service_type(), &input.encode()).await;
        assert_eq!(phone.report().await, [expected]);
        phone.ok();
        assert_eq!(phone.report().await, [0]);
        phone.ok();
    }
    assert_eq!(diagnostics.status()["touch"], status["touch"]);
    // HU [3, 0] -> Take(MainAudio, UserInitiated, UserInitiated, UserInitiated) with no HID Pause report.
    peer.send(id::HU_MODULE_CONTROL, &proto::ModuleControl { module: 3, state: 0 }.encode())
        .await;
    let Command::ChangeModes(take) = phone.read().await else {
        panic!("expected ChangeModes(Take) for HU [3, 0]")
    };
    assert_eq!(take.resources.len(), 1);
    assert_eq!(take.resources[0].resource_id, catplay_carplay::modes::ResourceID::MainAudio);
    assert_eq!(
        take.resources[0].transfer_type,
        catplay_carplay::modes::ResourceTransferType::Take
    );
    assert_eq!(
        take.resources[0].transfer_priority,
        Some(catplay_carplay::modes::ResourceTransferPriority::UserInitiated)
    );
    assert_eq!(
        take.resources[0].take_constraint,
        Some(catplay_carplay::modes::ResourceConstraint::UserInitiated)
    );
    assert_eq!(
        take.resources[0].borrow_constraint,
        Some(catplay_carplay::modes::ResourceConstraint::UserInitiated)
    );
    phone.ok();

    // HU [3, 1] -> Untake(MainAudio) followed immediately by HID Play down/up once.
    peer.send(id::HU_MODULE_CONTROL, &proto::ModuleControl { module: 3, state: 1 }.encode())
        .await;
    let Command::ChangeModes(untake) = phone.read().await else {
        panic!("expected ChangeModes(Untake) for HU [3, 1]")
    };
    assert_eq!(untake.resources.len(), 1);
    assert_eq!(untake.resources[0].resource_id, catplay_carplay::modes::ResourceID::MainAudio);
    assert_eq!(
        untake.resources[0].transfer_type,
        catplay_carplay::modes::ResourceTransferType::Untake
    );
    phone.ok();
    assert_eq!(phone.report().await, [1]);
    phone.ok();
    assert_eq!(phone.report().await, [0]);
    phone.ok();
    for _ in 0..2 {
        peer.send(id::HU_MODULE_CONTROL, &proto::ModuleControl { module: 4, state: 1 }.encode())
            .await;
    }
    peer.send(id::TOUCH_HARD_KEY, &InputEvent::Key(0x21).encode())
        .await;
    for action in [SiriAction::ButtonDown, SiriAction::ButtonUp] {
        assert!(matches!(phone.read().await,Command::RequestSiri(cmd) if cmd.siri_action==action));
        phone.ok();
    }
    assert_eq!(diagnostics.status()["sections"]["hid"]["voice_active"], true);
    // Bluetooth mode suppresses module controls, but not steering-wheel keys.
    let features = wire::FeatureConfigList {
        count: 1,
        entries: vec![wire::FeatureConfig {
            key: Some("AUDIO_TRANSMISSION_MODE".into()),
            value: Some(1),
        }],
        ..Default::default()
    };
    peer.send(id::HU_FEATURE_CONFIG_RESPONSE, &features.encode_to_vec())
        .await;
    peer.send(id::HU_MODULE_CONTROL, &[8, 3, 16, 1]).await;
    peer.send(id::HU_MODULE_CONTROL, &[8, 3, 16, 0]).await;
    peer.send(id::TOUCH_HARD_KEY, &InputEvent::Key(0x10).encode())
        .await;
    assert_eq!(phone.report().await, [4]);
    phone.ok();
    assert_eq!(phone.report().await, [0]);
    phone.ok();
    assert_eq!(diagnostics.status()["sections"]["hid"]["command"], "Next");
    let timeline = diagnostics.timeline_snapshot();
    let events = timeline["events"].as_array().unwrap();
    let button = events
        .iter()
        .position(|v| v["event"] == "voice.button")
        .unwrap();
    let requests: Vec<_> = events[button..]
        .iter()
        .filter(|v| v["event"] == "RequestSiri" && v["fields"]["stage"] == "attempt")
        .map(|v| v["fields"]["action"].as_str().unwrap())
        .collect();
    assert_eq!(requests, ["ButtonDown", "ButtonUp"]);
    worker.abort();
}

#[tokio::test]
async fn honda_vr_running_echo_does_not_invoke_siri_but_the_voice_key_still_works() {
    let link = CarManager::new(Config::default());
    let shared = AirPlayServerShared::new();
    let (mut phone, _guard) = Phone::lock(&shared);
    let worker = link.0.input.spawn(Monitor::new(Diagnostics::new()));
    let mut hu = peer::Peer::connect_phone(&link, shared).await;
    show(&link, 1);
    assert!(matches!(phone.read().await, Command::ForceKeyFrame(_)));
    phone.ok();
    let request = link.request_microphone();

    link.drive_audio().unwrap();
    hu.expect(id::MIC_RECOG_START).await;
    hu.send(id::HU_MODULE_CONTROL, &[8, 4, 16, 1]).await;
    hu.send(id::TOUCH_HARD_KEY, &[8, 0x10]).await;
    assert_eq!(phone.report().await, [4]);
    phone.ok();
    assert_eq!(phone.report().await, [0]);
    phone.ok();
    hu.send(id::TOUCH_HARD_KEY, &[8, 0x21]).await;
    for action in [SiriAction::ButtonDown, SiriAction::ButtonUp] {
        assert!(matches!(phone.read().await, Command::RequestSiri(cmd) if cmd.siri_action == action));
        phone.ok();
    }
    drop(request);
    link.drive_audio().unwrap();
    hu.expect(id::MIC_RECORD_END).await;
    worker.abort();
}

#[tokio::test]
async fn voice_key_with_or_without_release_sends_one_siri_pair() {
    let (link, shared, worker) = setup();
    let (mut phone, _guard) = Phone::lock(&shared);
    show(&link, 1);
    for release in [true, false] {
        link.route_input(&shared, Event::VoiceKey { active: true });
        if release {
            link.route_input(&shared, Event::VoiceKey { active: false });
        }
        link.route_input(&shared, Event::Key { code: PanelCommand::Next });
        for action in [SiriAction::ButtonDown, SiriAction::ButtonUp] {
            assert!(matches!(phone.read().await, Command::RequestSiri(cmd) if cmd.siri_action==action));
            phone.ok();
        }
        assert_eq!(phone.report().await, [4]);
        phone.ok();
        assert_eq!(phone.report().await, [0]);
        phone.ok();
    }
    worker.abort();
}
