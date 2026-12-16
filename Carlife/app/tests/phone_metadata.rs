use super::*;
use crate::{
    config::Config, diagnostics::Diagnostics, monitor::Monitor, proxy_rpc::car_manager::peer::Peer, proxy_rpc::rx_bridge::Receiver,
};
use catplay_carplay::carplay_rx::AirPlayReceiverSink;
use catplay_csm::msg::*;
use catplay_iap2_client::{CsmClient, CsmClientHandleRef, CsmRemote, CsmSessionBox, CsmSessionCallbacks, tokio::AsyncClient};
use catplay_mfi::{MfiDevice, MfiResult};
use catplay_util::AsyncShutdown;
use openlife_md::{AssistantCommand, NextTurn, Position, RouteId, Track, proto, service as id, subscription};
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;

struct UnusedMfi;
impl MfiDevice for UnusedMfi {
    fn protocol_major(&self) -> MfiResult<u8> {
        unreachable!()
    }
    fn read_certificate(&self) -> MfiResult<Vec<u8>> {
        unreachable!()
    }
    fn generate_challenge_response(&self, _: &[u8]) -> MfiResult<Vec<u8>> {
        unreachable!()
    }
}

fn phone(link: &CarManager, monitor: &Monitor) -> Receiver {
    Receiver::new(
        monitor.clone(),
        Arc::new(UnusedMfi),
        Arc::new(Config::default()),
        link.control(monitor.clone()),
    )
}

fn fixture() -> (CarManager, Monitor, CsmClientHandleRef) {
    let link = CarManager::new(Config::default());
    let (client, _) = AsyncClient::new(false, CsmRemote::airplay(), Box::new(CsmSessionCallbacks::noop()));
    (link, Monitor::new(Diagnostics::new()), client.handle())
}

async fn guide(nav: &mut CsmSessionBox, handle: &CsmClientHandleRef, distance: u32) {
    let index = 7;
    let route = RouteGuidanceUpdate {
        route_guidance_state: Some(RouteGuidanceState::RouteSetARouteIsSet),
        route_guidance_maneuver_current_list: Some(vec![index].into()),
        distance_remaining_to_next_maneuver: Some(distance),
        ..Default::default()
    };
    nav.respond(route.into(), handle.clone()).await.unwrap();
    let maneuver = RouteGuidanceManeuverInformation {
        route_guidance_display_component_id: crate::proxy_rpc::nav::DISPLAY_ID,
        index,
        maneuver_type: Some(2u8.try_into().unwrap()),
        ..Default::default()
    };
    nav.respond(maneuver.into(), handle.clone()).await.unwrap();
}

async fn music(nav: &mut CsmSessionBox, handle: &CsmClientHandleRef, title: &str) {
    let update = NowPlayingUpdate {
        media_item_attributes: Some(NowPlayingUpdateMediaItemAttributes {
            media_item_title: Some(title.into()),
            ..Default::default()
        }),
        playback_attributes: Some(NowPlayingUpdatePlaybackAttributes {
            playback_elapsed_time_in_milliseconds: Some(1500),
            ..Default::default()
        }),
    };
    nav.respond(update.into(), handle.clone()).await.unwrap();
}

fn assert_music(rx: &mut mpsc::Receiver<NowPlaying>, title: &str) {
    assert_eq!(
        rx.try_recv().unwrap(),
        NowPlaying::Track(Track {
            song: Some(title.into()),
            ..Default::default()
        })
    );
    assert_eq!(
        rx.try_recv().unwrap(),
        NowPlaying::Position(Position {
            elapsed_ms: 1500,
            playing: None
        })
    );
}
fn assert_cleared(rx: &mut mpsc::Receiver<NowPlaying>) {
    let NowPlaying::Track(track) = rx.try_recv().unwrap() else {
        panic!()
    };
    assert!(track.is_silent());
    assert_eq!(track.song.as_deref(), Some(""));
    assert_eq!(
        rx.try_recv().unwrap(),
        NowPlaying::Position(Position {
            elapsed_ms: 0,
            playing: None
        })
    );
}

#[tokio::test]
async fn switching_apps_with_a_late_pause_keeps_the_current_media_stream_running() {
    use catplay_carplay::{
        audio::{AudioPlayerEvent, AudioStreamBasicDescription, RingBuffer},
        msg::{AudioFormat, AudioType, StreamType},
    };
    let (link, monitor, handle) = fixture();
    let mut peer = Peer::connect(&link).await;
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    let modules = subscription::encode(&[openlife_md::Subscription {
        module: subscription::MEDIA,
        supported: None,
        frequency: None,
    }]);
    peer.send(id::HU_DATA_SUBSCRIBE_START, &modules).await;
    receiver.on_record().await.unwrap();
    let format = AudioStreamBasicDescription::fill_pcm(48000, 16, 16, 2, false);
    let mut player = receiver
        .open_audio(
            Duration::ZERO,
            StreamType::MainHighAudio,
            AudioType::Media,
            AudioFormat::AAC_LC_48000_STEREO,
            format,
            false,
        )
        .await
        .unwrap();
    let (mut pcm, ring) = RingBuffer::spsc(8192);
    player.init(ring, format).unwrap();
    pcm.write(&[1; 2048]);
    player.on_event(AudioPlayerEvent::Start);
    peer.expect(id::MEDIA_DATA).await;

    for status in [PlaybackStatus::Playing, PlaybackStatus::Paused] {
        let update = NowPlayingUpdate {
            playback_attributes: Some(NowPlayingUpdatePlaybackAttributes {
                playback_app_name: Some("first app".into()),
                playback_status: Some(status),
                playback_elapsed_time_in_milliseconds: Some(1200),
                ..Default::default()
            }),
            ..Default::default()
        };
        nav.respond(update.into(), handle.clone()).await.unwrap();
    }
    let next = NowPlayingUpdate {
        media_item_attributes: Some(NowPlayingUpdateMediaItemAttributes {
            media_item_title: Some("second".into()),
            ..Default::default()
        }),
        playback_attributes: Some(NowPlayingUpdatePlaybackAttributes {
            playback_app_name: Some("second app".into()),
            playback_elapsed_time_in_milliseconds: Some(1500),
            ..Default::default()
        }),
    };
    nav.respond(next.into(), handle.clone()).await.unwrap();
    // The new title follows both status updates in the same metadata queue.
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let message = peer.next().await;
            assert_ne!(
                message.service_type >> 16,
                3,
                "unexpected media command {:#x}",
                message.service_type
            );
            if message.service_type == id::MEDIA_INFO {
                break;
            }
        }
    })
    .await
    .unwrap();
    pcm.write(&[2; 2048]);
    player.on_event(AudioPlayerEvent::AddedDataToRing);
    assert_eq!(peer.expect(id::MEDIA_DATA).await.body, 2i16.to_le_bytes().repeat(2048));
    player.on_event(AudioPlayerEvent::Pause);
    pcm.write(&[3; 2048]);
    player.on_event(AudioPlayerEvent::AddedDataToRing);
    player.on_event(AudioPlayerEvent::Start);
    assert_eq!(peer.expect(id::MEDIA_DATA).await.body, 3i16.to_le_bytes().repeat(2048));
    player.on_event(AudioPlayerEvent::Stop);
    peer.expect(id::MEDIA_STOP).await;
}

#[tokio::test]
async fn iap2_before_record_survives_screen_stop_and_shutdown_clears_before_drop() {
    let (link, monitor, handle) = fixture();
    let mut rx = link.0.outlet.take_playing().unwrap();
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 200).await;
    music(&mut nav, &handle, "first").await;
    assert!(link.metadata_state().route_active());
    assert_music(&mut rx, "first");
    receiver.on_record().await.unwrap();
    let owner = link.0.video_source.lock().unwrap().owner.unwrap();
    link.phone_screen_started(owner, owner);
    link.phone_screen_stopped(owner, owner);
    assert!(link.metadata_state().route_active());
    assert!(rx.is_empty());
    receiver.shutdown().await;
    assert!(!link.metadata_state().route_active());
    assert_cleared(&mut rx);
    drop(nav);
    link.drive_metadata().unwrap();
    assert!(rx.is_empty());
}

#[tokio::test]
async fn replacement_fences_old_deltas_shutdown_and_drop_even_on_same_receiver() {
    for same_receiver in [false, true] {
        let (link, monitor, handle) = fixture();
        let mut rx = link.0.outlet.take_playing().unwrap();
        let mut first = phone(&link, &monitor);
        first.on_record().await.unwrap();
        let mut old = first.open_iap2().await.unwrap();
        old.start(handle.clone()).await.unwrap();
        guide(&mut old, &handle, 999).await;
        music(&mut old, &handle, "old").await;
        assert_music(&mut rx, "old");
        let mut second = phone(&link, &monitor);
        let mut fresh = if same_receiver {
            first.open_iap2().await.unwrap()
        } else {
            second.open_iap2().await.unwrap()
        };
        assert!(!link.metadata_state().route_active());
        guide(&mut fresh, &handle, 55).await;
        music(&mut fresh, &handle, "new").await;
        if !same_receiver {
            first.shutdown().await;
            second.on_record().await.unwrap();
        }
        assert_cleared(&mut rx);
        assert_music(&mut rx, "new");
        let end = RouteGuidanceUpdate {
            route_guidance_state: Some(RouteGuidanceState::ArrivedArrivedAtTheDestination),
            ..Default::default()
        };
        old.respond(end.into(), handle.clone()).await.unwrap();
        music(&mut old, &handle, "old").await;
        drop(old);
        link.drive_metadata().unwrap();
        assert!(link.metadata_state().route_active());
        assert!(rx.is_empty());
        drop(fresh);
        assert!(!link.metadata_state().route_active());
        assert_cleared(&mut rx);
        assert!(rx.is_empty());
    }
}

#[test]
fn record_without_iap2_does_not_publish_or_clear_a_replacement() {
    let link = CarManager::new(Config::default());
    let mut rx = link.0.outlet.take_playing().unwrap();
    link.record_metadata(1);
    link.release_metadata(1);
    assert!(rx.is_empty());
    let epoch = link.open_metadata(2);
    link.record_metadata(3);
    assert!(link.metadata_for(epoch).is_none());
    assert_cleared(&mut rx);
    link.close_metadata(epoch);
    link.release_metadata(3);
    assert!(rx.is_empty());
}

#[tokio::test]
async fn new_honda_session_shows_the_latest_offline_turn() {
    let (link, monitor, handle) = fixture();
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 300).await;
    guide(&mut nav, &handle, 55).await;

    let mut peer = Peer::connect(&link).await;
    let modules = subscription::encode(&[openlife_md::Subscription {
        module: subscription::TURN_BY_TURN,
        supported: None,
        frequency: None,
    }]);
    peer.send(id::HU_DATA_SUBSCRIBE_START, &modules).await;
    let turn = NextTurn::decode_time(&peer.expect(id::NEXT_TURN).await.body).unwrap();
    assert_eq!((turn.action, turn.next_turn, turn.remaining_distance), (1, 3, 55));
}

#[tokio::test]
async fn restore_respects_route_and_turn_expiry_before_the_next_tick() {
    let (link, monitor, handle) = fixture();
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 300).await;
    let mut state = link.metadata_state();
    let now = Instant::now();
    let empty = RouteGuidanceUpdate {
        route_guidance_maneuver_current_list: Some(vec![].into()),
        ..Default::default()
    };
    state.adapter.route_update(&empty, now).unwrap();
    let snapshot = |seconds| {
        state
            .adapter
            .navigation_snapshot(now + Duration::from_secs(seconds))
    };
    assert!(matches!(
        snapshot(0),
        [Some(HostNavigation::RouteStarted(_)), Some(HostNavigation::TurnChanged(..))]
    ));
    assert!(matches!(snapshot(3), [Some(HostNavigation::RouteStarted(_)), None]));
    assert_eq!(snapshot(180), [None, None]);
}

#[tokio::test]
async fn restore_only_replays_metadata_from_the_current_phone() {
    let (link, monitor, handle) = fixture();
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 300).await;
    music(&mut nav, &handle, "first").await;
    music(&mut nav, &handle, "latest").await;
    let mut rx = link.0.outlet.take_playing().unwrap();
    assert!(rx.is_empty());
    link.restore_metadata();
    assert_music(&mut rx, "latest");
    drop(nav);
    assert_cleared(&mut rx);
    link.restore_metadata();
    let mut replacement = phone(&link, &monitor);
    let _fresh = replacement.open_iap2().await.unwrap();
    link.restore_metadata();
    assert!(rx.is_empty());
    assert_eq!(
        link.metadata_state()
            .adapter
            .navigation_snapshot(Instant::now()),
        [None, None]
    );
}

#[tokio::test]
async fn openlife_honda_start_can_overtake_a_host_update_then_replays_the_consumed_turn() {
    let (link, monitor, handle) = fixture();
    let mut peer = Peer::connect(&link).await;
    let diagnostics = peer.monitor.diagnostics().clone();
    diagnostics.set_debug(true);
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 300).await;
    assert_eq!(
        peer.expect(id::MODULE_STATUS).await.body,
        proto::module_status(proto::NAVI_MODULE, proto::NAVI_RUNNING)
    );
    let modules = subscription::encode(&[openlife_md::Subscription {
        module: subscription::TURN_BY_TURN,
        supported: None,
        frequency: None,
    }]);
    peer.send(id::HU_DATA_SUBSCRIBE_START, &modules).await;
    let first = NextTurn::decode_time(&peer.expect(id::NEXT_TURN).await.body).unwrap();
    assert_eq!((first.action, first.next_turn, first.remaining_distance), (1, 3, 300));
    peer.send(id::HU_DATA_SUBSCRIBE_STOP, &modules).await;
    peer.send(id::HU_DATA_SUBSCRIBE, &modules).await;
    peer.expect(id::DATA_SUBSCRIBE_DONE).await;
    guide(&mut nav, &handle, 55).await;
    peer.send(id::HU_DATA_SUBSCRIBE_START, &modules).await;
    // OpenLife gives buffered HU input priority over host commands. START can
    // replay 300 m before the pending 55 m update reaches the profile.
    let replay = NextTurn::decode_time(&peer.expect(id::NEXT_TURN).await.body).unwrap();
    assert_eq!(replay.action, 1);
    if replay.remaining_distance == 300 {
        let update = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let message = peer.next().await;
                if message.service_type == id::NEXT_TURN {
                    break NextTurn::decode_time(&message.body).unwrap();
                }
            }
        })
        .await
        .unwrap();
        assert_eq!((update.action, update.remaining_distance), (2, 55));
    } else {
        assert_eq!(replay.remaining_distance, 55);
    }
    // A START echo from the focus nudge must not loop. A real STOP/START replays once.
    peer.send(id::HU_DATA_SUBSCRIBE_START, &modules).await;
    peer.send(id::HU_DATA_SUBSCRIBE_STOP, &modules).await;
    peer.send(id::HU_DATA_SUBSCRIBE_START, &modules).await;
    let current = next_hud_message(&mut peer).await;
    assert_eq!(current.service_type, id::NEXT_TURN);
    let current = NextTurn::decode_time(&current.body).unwrap();
    assert_eq!((current.action, current.remaining_distance), (1, 55));
    drop(nav);
    expect_hide(&mut peer).await;
    assert_eq!(
        next_hud_message(&mut peer).await.body,
        proto::module_status(proto::NAVI_MODULE, proto::NAVI_IDLE)
    );
    assert_no_turn_replay(&mut peer).await;
    let trace = diagnostics.timeline_snapshot();
    let modules = timeline_fields(&trace, "MODULE_STATUS");
    assert!(modules.iter().any(|m| m["modules"] == json!([[2, 1]])));
    assert_eq!(modules.last().unwrap()["modules"], json!([[2, 0]]));
    assert_eq!(timeline_fields(&trace, "HU_DATA_SUBSCRIBE_START")[0]["modules"], json!([0]));
    assert!(!timeline_fields(&trace, "HU_DATA_SUBSCRIBE_STOP").is_empty());
    let turns = timeline_fields(&trace, "NEXT_TURN");
    assert_eq!(turns[0]["action"], 1);
    assert_eq!(turns.last().unwrap()["action"], 3);
    assert!(turns.iter().all(|m| m["stage"] == "written"));
}

async fn assert_no_turn_replay(peer: &mut Peer) {
    peer.send(id::HU_DATA_SUBSCRIBE_START, &turns()).await;
    peer.send(id::HU_DATA_SUBSCRIBE, &turns()).await;
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let message = peer.next().await;
            assert_ne!(message.service_type, id::NEXT_TURN);
            if message.service_type == id::DATA_SUBSCRIBE_DONE {
                break;
            }
        }
    })
    .await
    .unwrap();
}

fn turns() -> Vec<u8> {
    subscription::encode(&[openlife_md::Subscription {
        module: subscription::TURN_BY_TURN,
        supported: None,
        frequency: None,
    }])
}

// Unlike Peer::expect, don't skip an unexpected hide or NAVI transition.
async fn next_hud_message(peer: &mut Peer) -> openlife_md::Message {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let message = peer.next().await;
            if matches!(message.service_type, id::NEXT_TURN | id::MODULE_STATUS) {
                return message;
            }
        }
    })
    .await
    .unwrap()
}

// The current-thread runtime cannot drain this FIFO until the test yields.
// Route zero never matches a phone route.
fn leave_one_slot(link: &CarManager) {
    for _ in 0..7 {
        link.send_command(HostCommand::Navigation(HostNavigation::TurnPending(RouteId(0))))
            .unwrap();
    }
}

fn fill_host_queue(link: &CarManager) {
    for _ in 0..6 {
        link.send_command(HostCommand::Navigation(HostNavigation::TurnPending(RouteId(0))))
            .unwrap();
    }
    queue_marker(link);
}

fn queue_marker(link: &CarManager) {
    link.send_command(HostCommand::Assistant(AssistantCommand::Start { microphone: true }))
        .unwrap();
    link.send_command(HostCommand::Assistant(AssistantCommand::End))
        .unwrap();
}

async fn expect_marker(peer: &mut Peer) {
    peer.expect(id::MIC_RECORD_END).await;
    assert_eq!(
        peer.expect(id::MODULE_STATUS).await.body,
        proto::module_status(proto::VR_MODULE, proto::MODULE_IDLE)
    );
}

fn unsupported_turn() -> RouteGuidanceManeuverInformation {
    RouteGuidanceManeuverInformation {
        route_guidance_display_component_id: crate::proxy_rpc::nav::DISPLAY_ID,
        index: 7,
        maneuver_type: Some(8u8.try_into().unwrap()),
        ..Default::default()
    }
}

async fn expect_hide(peer: &mut Peer) {
    let message = next_hud_message(peer).await;
    assert_eq!(message.service_type, id::NEXT_TURN);
    assert_eq!(NextTurn::decode_time(&message.body).unwrap().action, 3);
}

#[tokio::test]
async fn full_queue_retries_pending_hide_and_arrival_without_another_phone_update() {
    let (link, monitor, handle) = fixture();
    link.bind_diagnostics(monitor.diagnostics().clone());
    monitor.diagnostics().set_debug(true);
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 20).await;
    let mut peer = Peer::connect(&link).await;
    peer.send(id::HU_DATA_SUBSCRIBE_START, &turns()).await;
    peer.expect(id::NEXT_TURN).await;

    fill_host_queue(&link);
    let split = RouteGuidanceUpdate {
        route_guidance_maneuver_current_list: Some(vec![8].into()),
        ..Default::default()
    };
    nav.respond(split.into(), handle.clone()).await.unwrap();
    link.drive_metadata().unwrap();
    expect_marker(&mut peer).await;
    link.drive_metadata().unwrap();
    // Wait for the retried TurnPending to reach the profile before sending HU input.
    queue_marker(&link);
    expect_marker(&mut peer).await;
    peer.send(id::HU_DATA_SUBSCRIBE_STOP, &turns()).await;
    assert_no_turn_replay(&mut peer).await;

    guide(&mut nav, &handle, 15).await;
    peer.expect(id::NEXT_TURN).await;
    fill_host_queue(&link);
    nav.respond(unsupported_turn().into(), handle.clone())
        .await
        .unwrap();
    expect_marker(&mut peer).await;
    link.drive_metadata().unwrap();
    expect_hide(&mut peer).await;

    guide(&mut nav, &handle, 10).await;
    peer.expect(id::NEXT_TURN).await;
    fill_host_queue(&link);
    let arrived = RouteGuidanceUpdate {
        route_guidance_state: Some(RouteGuidanceState::ArrivedArrivedAtTheDestination),
        ..Default::default()
    };
    nav.respond(arrived.into(), handle).await.unwrap();
    expect_marker(&mut peer).await;
    link.drive_metadata().unwrap();
    expect_hide(&mut peer).await;
    assert_eq!(
        next_hud_message(&mut peer).await.body,
        proto::module_status(proto::NAVI_MODULE, proto::NAVI_IDLE)
    );
    let snapshot = monitor.diagnostics().timeline_snapshot();
    for kind in ["TurnPending", "TurnHidden", "RouteEnded"] {
        let attempts = timeline_fields(&snapshot, "navigation.enqueue")
            .into_iter()
            .filter(|fields| fields["kind"] == kind)
            .collect::<Vec<_>>();
        assert_eq!(attempts.len(), 2, "{kind}");
        assert_eq!(attempts[0]["result"], "full");
        assert_eq!(attempts[1]["result"], "sent");
        assert_eq!(attempts[1]["route_id"], 1);
    }
    assert_eq!(timeline_fields(&snapshot, "iap2.route").last().unwrap()["end"], "arrived");
}

#[tokio::test]
async fn full_queue_withdraws_the_old_phone_then_shows_only_the_latest_turn() {
    use crate::proxy_rpc::nav::NavSession;
    let (link, monitor, handle) = fixture();
    link.bind_diagnostics(monitor.diagnostics().clone());
    monitor.diagnostics().set_debug(true);
    // Open synchronously so the peer cannot drain the FIFO during replacement.
    let open = |phone| -> CsmSessionBox { Box::new(NavSession::new(Arc::new(UnusedMfi), monitor.clone(), link.clone(), phone)) };
    let mut old = open(1);
    guide(&mut old, &handle, 300).await;
    let mut peer = Peer::connect(&link).await;
    peer.send(id::HU_DATA_SUBSCRIBE_START, &turns()).await;
    peer.expect(id::NEXT_TURN).await;

    fill_host_queue(&link);
    guide(&mut old, &handle, 400).await;
    let mut fresh = open(2);
    for distance in (50..70).rev() {
        guide(&mut fresh, &handle, distance).await;
    }
    drop(old);
    expect_marker(&mut peer).await;
    leave_one_slot(&link);
    link.drive_metadata().unwrap();
    expect_hide(&mut peer).await;
    assert_eq!(
        next_hud_message(&mut peer).await.body,
        proto::module_status(proto::NAVI_MODULE, proto::NAVI_IDLE)
    );
    link.drive_metadata().unwrap();
    // Route start and the first SHOW's focus nudge.
    for _ in 0..2 {
        assert_eq!(
            next_hud_message(&mut peer).await.body,
            proto::module_status(proto::NAVI_MODULE, proto::NAVI_RUNNING)
        );
    }
    let turn = NextTurn::decode_time(&next_hud_message(&mut peer).await.body).unwrap();
    assert_eq!((turn.action, turn.remaining_distance), (1, 50));
    let snapshot = monitor.diagnostics().timeline_snapshot();
    let sent = timeline_fields(&snapshot, "navigation.enqueue")
        .into_iter()
        .filter(|fields| fields["result"] == "sent")
        .map(|fields| (fields["kind"].as_str().unwrap(), fields["epoch"].as_u64().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        sent,
        [
            ("RouteStarted", 0),
            ("TurnChanged", 0),
            ("SourceChanged", 0),
            ("RouteStarted", 1),
            ("TurnChanged", 1)
        ]
    );
}

#[tokio::test]
async fn reconnect_discards_an_unsent_hide_from_the_previous_session() {
    let (link, monitor, handle) = fixture();
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 300).await;
    let mut peer = Peer::connect(&link).await;
    peer.send(id::HU_DATA_SUBSCRIBE_START, &turns()).await;
    peer.expect(id::NEXT_TURN).await;
    fill_host_queue(&link);
    nav.respond(unsupported_turn().into(), handle.clone())
        .await
        .unwrap();
    let session = link.session().unwrap();
    drop(peer);
    session.closed().await;
    link.reset_session();

    // Reconnect before the next tick. The new HU has no visible card to hide.
    let mut peer = Peer::connect(&link).await;
    queue_marker(&link);
    expect_marker(&mut peer).await;
    assert_no_turn_replay(&mut peer).await;
    link.drive_metadata().unwrap();
    guide(&mut nav, &handle, 50).await;
    assert_eq!(
        next_hud_message(&mut peer).await.body,
        proto::module_status(proto::NAVI_MODULE, proto::NAVI_RUNNING)
    );
    let shown = NextTurn::decode_time(&next_hud_message(&mut peer).await.body).unwrap();
    assert_eq!((shown.action, shown.remaining_distance), (1, 50));
}

#[tokio::test]
async fn honda_focuses_before_first_show_then_updates_across_a_split_turn() {
    let (link, monitor, handle) = fixture();
    let mut peer = Peer::connect(&link).await;
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 10).await;
    let running = proto::module_status(proto::NAVI_MODULE, proto::NAVI_RUNNING);
    assert_eq!(next_hud_message(&mut peer).await.body, running);
    peer.send(id::HU_DATA_SUBSCRIBE_START, &turns()).await;
    let focus = next_hud_message(&mut peer).await;
    assert_eq!(focus.service_type, id::MODULE_STATUS);
    assert_eq!(focus.body, running);
    let first = next_hud_message(&mut peer).await;
    assert_eq!(first.service_type, id::NEXT_TURN);
    let first = NextTurn::decode_time(&first.body).unwrap();
    assert_eq!((first.action, first.next_turn, first.remaining_distance), (1, 3, 10));

    let route = RouteGuidanceUpdate {
        route_guidance_maneuver_current_list: Some(vec![8].into()),
        distance_remaining_to_next_maneuver: Some(500),
        ..Default::default()
    };
    nav.respond(route.into(), handle.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(350)).await;
    link.drive_metadata().unwrap();
    let detail = RouteGuidanceManeuverInformation {
        route_guidance_display_component_id: crate::proxy_rpc::nav::DISPLAY_ID,
        index: 8,
        maneuver_type: Some(1u8.try_into().unwrap()),
        ..Default::default()
    };
    nav.respond(detail.into(), handle).await.unwrap();
    let next = next_hud_message(&mut peer).await;
    assert_eq!(next.service_type, id::NEXT_TURN);
    let next = NextTurn::decode_time(&next.body).unwrap();
    assert_eq!((next.action, next.next_turn, next.remaining_distance), (2, 7, 500));
}

#[tokio::test]
async fn arrival_hides_then_idles_navi_before_the_final_prompt_finishes() {
    use openlife_md::Navi;
    let (link, monitor, handle) = fixture();
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 20).await;
    let mut peer = Peer::connect(&link).await;
    peer.send(id::HU_DATA_SUBSCRIBE_START, &turns()).await;
    let shown = NextTurn::decode_time(&peer.expect(id::NEXT_TURN).await.body).unwrap();
    assert_eq!(shown.action, 1);
    link.sink().navi(Navi::Format { rate: 16000, channels: 1 });
    link.sink().navi(Navi::Pcm {
        timestamp_ms: 0,
        data: vec![1; 640],
    });
    peer.expect(id::NAVI_TTS_DATA).await;

    let arrived = RouteGuidanceUpdate {
        route_guidance_state: Some(RouteGuidanceState::ArrivedArrivedAtTheDestination),
        ..Default::default()
    };
    nav.respond(arrived.into(), handle).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let message = peer.next().await;
            assert_ne!(message.service_type, id::NAVI_TTS_END);
            assert_ne!(message.service_type, id::MODULE_STATUS);
            if message.service_type == id::NEXT_TURN {
                assert_eq!(NextTurn::decode_time(&message.body).unwrap().action, 3);
                break;
            }
        }
    })
    .await
    .unwrap();
    let stop = next_hud_message(&mut peer).await;
    assert_eq!(stop.service_type, id::MODULE_STATUS);
    assert_eq!(stop.body, proto::module_status(proto::NAVI_MODULE, proto::NAVI_IDLE));
    link.sink().navi(Navi::Pcm {
        timestamp_ms: 20,
        data: vec![2; 640],
    });
    link.sink().navi(Navi::Ended);
    // Use the subscription reply as a barrier after Ch4 ends. No second NAVI
    // transition or stale turn should be sent during the 1500 ms navigation tail.
    tokio::time::timeout(Duration::from_secs(3), async {
        for expected in [id::NAVI_TTS_DATA, id::NAVI_TTS_END, id::DATA_SUBSCRIBE_DONE] {
            loop {
                let message = peer.next().await;
                match message.service_type {
                    id::MODULE_STATUS | id::NEXT_TURN => panic!("unexpected HUD message: {message:?}"),
                    id::NAVI_TTS_DATA | id::NAVI_TTS_END | id::DATA_SUBSCRIBE_DONE => {
                        assert_eq!(message.service_type, expected);
                        if expected == id::NAVI_TTS_DATA {
                            assert_eq!(message.body, vec![2; 640]);
                        } else if expected == id::NAVI_TTS_END {
                            peer.send(id::HU_DATA_SUBSCRIBE, &turns()).await;
                        }
                        break;
                    }
                    _ => continue,
                }
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reconnect_does_not_deliver_a_route_withdrawn_during_handshake() {
    let (link, monitor, handle) = fixture();
    let mut peer = Peer::new(&link).await;
    tokio::task::yield_now().await;
    assert!(link.0.session.lock().unwrap().is_some());
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    for distance in (100..112).rev() {
        guide(&mut nav, &handle, distance).await;
    }
    drop(nav);
    peer.send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
    peer.expect(id::MD_INFO).await;
    peer.send(id::HU_STATISTIC_INFO, b"\x22\x0820772104").await;
    peer.expect(id::MODULE_STATUS).await;
    peer.send(id::HU_DATA_SUBSCRIBE_START, &turns()).await;
    let stale = tokio::time::timeout(Duration::from_millis(350), async {
        loop {
            let message = peer.next().await;
            if message.service_type == id::NEXT_TURN
                || (message.service_type == id::MODULE_STATUS
                    && message.body == proto::module_status(proto::NAVI_MODULE, proto::NAVI_RUNNING))
            {
                break message;
            }
        }
    })
    .await;
    assert!(stale.is_err(), "stale route: {stale:?}");
}

fn timeline_fields<'a>(snapshot: &'a serde_json::Value, event: &str) -> Vec<&'a serde_json::Value> {
    snapshot["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["event"] == event)
        .map(|entry| &entry["fields"])
        .collect()
}

#[tokio::test]
async fn navigation_timeline_preserves_delta_presence_filters_and_redacts_text() {
    let (link, monitor, handle) = fixture();
    let diagnostics = monitor.diagnostics();
    link.bind_diagnostics(diagnostics.clone());
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 111).await;
    assert!(diagnostics.timeline_snapshot().is_null());

    diagnostics.set_debug(true);
    let missing = RouteGuidanceUpdate {
        current_road_name: Some("PRIVATE_ROAD".into()),
        destination_name: Some("PRIVATE_DESTINATION".into()),
        source_name: Some("PRIVATE_SOURCE".into()),
        ..Default::default()
    };
    let empty = RouteGuidanceUpdate {
        route_guidance_maneuver_current_list: Some(vec![].into()),
        current_road_name: Some(String::new()),
        source_supports_route_guidance: Some(true),
        ..Default::default()
    };
    let filtered = RouteGuidanceUpdate {
        route_guidance_display_component_id: vec![u16::MAX; 100],
        route_guidance_maneuver_current_list: Some(vec![u16::MAX; 200].into()),
        route_guidance_state: Some(RouteGuidanceState::NoRouteSetARouteIsNotSet),
        source_supports_route_guidance: Some(false),
        ..Default::default()
    };
    for delta in [missing, empty, filtered] {
        nav.respond(delta.into(), handle.clone()).await.unwrap();
    }
    let detail = RouteGuidanceManeuverInformation {
        route_guidance_display_component_id: 42,
        index: 9,
        after_maneuver_road_name: Some("PRIVATE_AFTER".into()),
        maneuver_description: Some("PRIVATE_DESCRIPTION".into()),
        ..Default::default()
    };
    nav.respond(detail.into(), handle.clone()).await.unwrap();
    assert!(link.metadata_state().route_active());
    let _fresh = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 222).await;
    diagnostics.set_debug(false);
    let snapshot = diagnostics.timeline_snapshot();
    let routes = timeline_fields(&snapshot, "iap2.route");
    assert_eq!(routes.len(), 4);
    assert_eq!(routes[0].get("maneuvers"), Some(&serde_json::Value::Null));
    assert!(routes[0]["supported"].is_null());
    assert_eq!(routes[1]["maneuvers"], json!([]));
    assert_eq!(routes[1]["road_bytes"], 0);
    assert_eq!(routes[1]["supported"], true);
    assert_eq!(routes[2]["filter"], "display_id");
    assert_eq!(routes[2]["display_count"], 100);
    assert_eq!(routes[2]["maneuver_count"], 200);
    assert_eq!(routes[2]["display_ids"].as_array().unwrap().len(), 8);
    assert_eq!(routes[2]["maneuvers"].as_array().unwrap().len(), 8);
    assert_eq!(routes[2]["route_state"], 0);
    assert_eq!(routes[2]["supported"], false);
    assert_eq!(routes[3]["filter"], "stale_epoch");
    assert_eq!(routes[3]["epoch"], routes[0]["epoch"]);
    let details = timeline_fields(&snapshot, "iap2.maneuver");
    assert_eq!(details[0]["filter"], "display_id");
    assert_eq!(details[0]["index"], 9);
    assert_eq!(details[1]["filter"], "stale_epoch");
    assert_eq!(details[1]["maneuver_type"], 2);
    let generated = timeline_fields(&snapshot, "navigation.generated");
    assert_eq!(generated.len(), 2, "{generated:?}");
    assert_eq!(generated[0]["kind"], "TurnChanged");
    assert_eq!(generated[0]["remaining_m"], 111);
    assert_eq!(generated[1]["kind"], "SourceChanged");
    assert_eq!(generated[1]["reason"], "iap2_open");
    assert!(timeline_fields(&snapshot, "navigation.enqueue").is_empty());
    for entry in snapshot["events"].as_array().unwrap() {
        assert!(entry["fields"].to_string().len() <= 768);
    }
    assert!(!snapshot.to_string().contains("PRIVATE_"));
    assert!(!diagnostics.export().to_string().contains("PRIVATE_"));
    guide(&mut nav, &handle, 333).await;
    assert_eq!(diagnostics.timeline_snapshot()["events"], snapshot["events"]);
}

#[tokio::test]
async fn navigation_timeline_tracks_replacement_retry_and_closed_fifo() {
    let (link, monitor, handle) = fixture();
    let diagnostics = monitor.diagnostics();
    link.bind_diagnostics(diagnostics.clone());
    let mut peer = Peer::connect(&link).await;
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    diagnostics.set_debug(true);
    fill_host_queue(&link);
    guide(&mut nav, &handle, 100).await;
    guide(&mut nav, &handle, 50).await;
    for _ in 0..20 {
        link.drive_metadata().unwrap();
    }
    let snapshot = diagnostics.timeline_snapshot();
    let generated = timeline_fields(&snapshot, "navigation.generated");
    assert_eq!(generated.len(), 3);
    assert_eq!(generated[0]["kind"], "RouteStarted");
    assert_eq!(generated[1]["kind"], "TurnChanged");
    assert_eq!(generated[1]["remaining_m"], 100);
    assert_eq!(generated[2]["remaining_m"], 50);
    let discarded = timeline_fields(&snapshot, "navigation.discarded");
    assert_eq!(discarded.len(), 1);
    assert_eq!(discarded[0]["kind"], "TurnChanged");
    assert_eq!(discarded[0]["reason"], "replaced");
    let pending = timeline_fields(&snapshot, "navigation.enqueue");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["result"], "full");
    assert_eq!(pending[0]["kind"], "RouteStarted");
    expect_marker(&mut peer).await;
    link.drive_metadata().unwrap();
    let snapshot = diagnostics.timeline_snapshot();
    let attempts = timeline_fields(&snapshot, "navigation.enqueue");
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[1]["result"], "sent");
    assert_eq!(attempts[1]["kind"], "RouteStarted");
    assert!(attempts[1]["retries"].as_u64().unwrap() >= 20);
    assert_eq!(attempts[2]["kind"], "TurnChanged");
    assert_eq!(attempts[2]["result"], "sent");
    assert_eq!(attempts[2]["route_id"], 1);
    assert_eq!(attempts[2]["retries"], 0);
    let session = link.session().unwrap();
    drop(peer);
    session.closed().await;
    // During reconnect ready is published before restore_metadata binds the next FIFO.
    link.0
        .ready
        .store(true, std::sync::atomic::Ordering::Release);
    drop(nav);
    let snapshot = diagnostics.timeline_snapshot();
    let attempts = timeline_fields(&snapshot, "navigation.enqueue");
    assert_eq!(attempts[3]["kind"], "SourceChanged");
    assert_eq!(attempts[3]["result"], "closed");
}

#[tokio::test]
async fn navigation_timeline_distinguishes_empty_list_timeout_and_stale_route() {
    let (link, monitor, handle) = fixture();
    let mut receiver = phone(&link, &monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    link.bind_diagnostics(monitor.diagnostics().clone());
    monitor.diagnostics().set_debug(true);
    let past = Instant::now() - Duration::from_secs(181);
    let route = RouteGuidanceUpdate {
        route_guidance_state: Some(RouteGuidanceState::RouteSetARouteIsSet),
        route_guidance_maneuver_current_list: Some(vec![7].into()),
        distance_remaining_to_next_maneuver: Some(55),
        ..Default::default()
    };
    let empty = RouteGuidanceUpdate {
        route_guidance_maneuver_current_list: Some(vec![].into()),
        ..Default::default()
    };
    let detail = RouteGuidanceManeuverInformation {
        route_guidance_display_component_id: crate::proxy_rpc::nav::DISPLAY_ID,
        index: 7,
        maneuver_type: Some(2u8.try_into().unwrap()),
        ..Default::default()
    };
    {
        let mut state = link.metadata_state();
        state.adapter.route_update(&route, past).unwrap();
        state.adapter.maneuver_update(&detail, past).unwrap();
        state
            .adapter
            .route_update(&empty, past + Duration::from_secs(177))
            .unwrap();
    }
    link.drive_metadata().unwrap();
    assert!(link.metadata_state().route_active());
    // Seed a separate stale route so the next phone delta, not the tick, expires it.
    {
        let mut state = link.metadata_state();
        state.adapter.reset();
        state.adapter.route_update(&route, past).unwrap();
    }
    nav.respond(route.into(), handle).await.unwrap();
    let snapshot = monitor.diagnostics().timeline_snapshot();
    let generated = timeline_fields(&snapshot, "navigation.generated");
    assert_eq!(generated[0]["kind"], "TurnHidden");
    assert_eq!(generated[0]["reason"], "empty_list_timeout");
    assert_eq!(timeline_fields(&snapshot, "iap2.route")[0]["expiry"], "stale_route");
    assert_eq!(generated[1]["kind"], "RouteEnded");
    assert_eq!(generated[1]["route_id"], 2);
    assert_eq!(generated[2]["kind"], "RouteStarted");
    assert_eq!(generated[2]["route_id"], 3);
}

#[tokio::test]
async fn navigation_timeline_covers_fifteen_seconds_through_honda_idle() {
    let (link, _, handle) = fixture();
    let mut peer = Peer::connect(&link).await;
    let d = peer.monitor.diagnostics().clone();
    d.set_debug(true);
    let mut receiver = phone(&link, &peer.monitor);
    let mut nav = receiver.open_iap2().await.unwrap();
    guide(&mut nav, &handle, 300).await;
    peer.send(id::HU_DATA_SUBSCRIBE_START, &turns()).await;
    peer.expect(id::NEXT_TURN).await;
    let start = tokio::time::Instant::now();
    for i in 1..=15 {
        tokio::time::sleep_until(start + Duration::from_secs(i)).await;
        guide(&mut nav, &handle, 300 - i as u32 * 10).await;
    }
    nav.respond(
        RouteGuidanceUpdate {
            route_guidance_state: Some(RouteGuidanceState::ArrivedArrivedAtTheDestination),
            ..Default::default()
        }
        .into(),
        handle,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let m = peer.next().await;
            if m.service_type == id::MODULE_STATUS && m.body == proto::module_status(proto::NAVI_MODULE, proto::NAVI_IDLE) {
                break;
            }
        }
    })
    .await
    .unwrap();
    d.set_debug(false);
    let trace = d.timeline_snapshot();
    assert_eq!(trace["omitted_records"], 0);
    let events = trace["events"].as_array().unwrap();
    let when = |kind: &str| {
        events
            .iter()
            .find(|e| e["event"] == "navigation.generated" && e["fields"]["kind"] == kind)
            .unwrap()["at_us"]
            .as_u64()
            .unwrap()
    };
    assert!(when("RouteEnded") - when("RouteStarted") >= 15_000_000);
    assert_eq!(timeline_fields(&trace, "MODULE_STATUS").last().unwrap()["modules"], json!([[2, 0]]));
}
