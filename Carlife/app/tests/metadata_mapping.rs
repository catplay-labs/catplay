use super::*;
use catplay_csm::{
    decoder::{CsmDecode, CsmPacketId},
    msg::{ManeuverType, NowPlayingUpdateMediaItemAttributes, NowPlayingUpdatePlaybackAttributes, PlaybackStatus},
};

use openlife_md::{HostNavigation::*, NavigationStatus::*, SessionAction::*, SessionBehavior, SessionEvent::*, Subscriptions, proto};
use openlife_profiles::ProfileBehavior;

const ID: RouteId = RouteId(1);

const DISPLAY: u16 = 4002;
fn route(index: u16, distance: u32) -> RouteGuidanceUpdate {
    RouteGuidanceUpdate {
        route_guidance_state: Some(RouteGuidanceState::RouteSetARouteIsSet),
        route_guidance_maneuver_current_list: Some(vec![index].into()),
        distance_remaining_to_next_maneuver: Some(distance),
        current_road_name: Some("Current Road".into()),
        ..Default::default()
    }
}
fn maneuver(index: u16, kind: u8) -> RouteGuidanceManeuverInformation {
    RouteGuidanceManeuverInformation {
        route_guidance_display_component_id: DISPLAY,
        index,
        maneuver_type: Some(kind.try_into().unwrap()),
        after_maneuver_road_name: Some("Next Road".into()),
        distance_between_maneuver: Some(850),
        ..Default::default()
    }
}
fn shown() -> (MetadataAdapter, Instant) {
    let now = Instant::now();
    let mut mapper = MetadataAdapter::new(DISPLAY);
    assert!(
        mapper
            .maneuver_update(&maneuver(7, 2), now)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        mapper.route_update(&route(7, 350), now).unwrap(),
        [Some(RouteStarted(ID)), Some(TurnChanged(ID, _))]
    ));
    (mapper, now)
}
fn turn(event: Option<HostNavigation>) -> NextTurn {
    let Some(TurnChanged(ID, turn)) = event else {
        panic!("expected turn change, got {event:?}")
    };
    turn
}
fn music() -> NowPlayingUpdate {
    NowPlayingUpdate {
        media_item_attributes: Some(NowPlayingUpdateMediaItemAttributes {
            media_item_persistent_identifier: Some(1),
            media_item_title: Some("S".into()),
            media_item_artist: Some("A".into()),
            media_item_album_title: Some("B".into()),
            media_item_playback_duration_in_milliseconds: Some(1999),
            ..Default::default()
        }),
        playback_attributes: Some(NowPlayingUpdatePlaybackAttributes {
            playback_app_name: Some("M".into()),
            playback_elapsed_time_in_milliseconds: Some(1234),
            ..Default::default()
        }),
    }
}

#[test]
fn checked_csm_wire_fields_produce_known_carlife_navigation_bytes() {
    assert_eq!(RouteGuidanceUpdate::PACKET_ID, 0x5201);
    assert_eq!(RouteGuidanceManeuverInformation::PACKET_ID, 0x5202);
    // Synthetic valid iAP2 TLVs using CatPlay ba5e8fc's actual field IDs and widths.
    let maneuver = RouteGuidanceManeuverInformation::decode_from_bytes(&[
        0, 6, 0, 0, 0x0f, 0xa2, // display=4002
        0, 6, 0, 1, 0, 7, // index=7
        0, 5, 0, 3, 2, // right turn
        0, 14, 0, 4, 0xe4, 0xb8, 0xad, 0xe5, 0xb1, 0xb1, 0xe8, 0xb7, 0xaf, 0, // 中山路
        0, 8, 0, 5, 0, 0, 3, 0x52, // 850 m between maneuvers
    ]);
    let update = RouteGuidanceUpdate::decode_from_bytes(&[
        0, 5, 0, 1, 1, // route set
        0, 8, 0, 10, 0, 0, 1, 0x5e, // 350 m to next maneuver
        0, 8, 0, 7, 0, 1, 0x86, 0x9f, // 99999 m to destination: not the turn's total
        0, 12, 0, 6, 0, 0, 0, 0, 0, 0, 0x30, 0x39, // 12345 s to destination: not turn time
        0, 8, 0, 13, 0, 7, 0, 8, // one HUD uses first current-list entry
    ]);
    let now = Instant::now();
    let mut mapper = MetadataAdapter::new(DISPLAY);
    assert!(mapper.maneuver_update(&maneuver, now).unwrap().is_none());
    let [start, changed] = mapper.route_update(&update, now).unwrap();
    assert_eq!(start, Some(RouteStarted(ID)));
    let message = turn(changed);
    assert_eq!(
        message.encode(),
        [
            8, 1, 16, 3, 26, 9, 0xe4, 0xb8, 0xad, 0xe5, 0xb1, 0xb1, 0xe8, 0xb7, 0xaf, 32, 0xd2, 6, 40, 0xde, 2, 48, 0,
        ]
    );
}

#[test]
fn all_apple_maneuvers_match_the_original_p2l_table() {
    for raw in 0..=u8::MAX {
        for side in [
            DrivingSide::LeftOrClockwiseForRoundabouts,
            DrivingSide::RightOrAntiClockwiseForRoundabouts,
        ] {
            let maneuver = Maneuver {
                kind: Some(raw),
                side: Some(side),
                ..Default::default()
            };
            // Original P2L turn codes, indexed by Apple maneuver type. Zero means unmapped.
            let mut codes = [
                1, 7, 3, 1, 5, 1, 9, 10, 0, 0, 24, 1, 24, 11, 12, 29, 30, 0, 5, 4, 7, 3, 11, 12, 24, 24, 5, 24, 9, 9, 9, 9, 9, 9, 9, 9, 9,
                9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 6, 4, 8, 2, 0, 8, 2,
            ];
            if side == DrivingSide::LeftOrClockwiseForRoundabouts {
                codes[19] = 6;
            }
            assert_eq!(
                maneuver.turn(),
                codes.get(raw as usize).copied().filter(|v| *v != 0),
                "{raw} {side:?}"
            );
        }
    }
}

#[test]
fn route_before_maneuver_and_partial_maneuver_updates_keep_verified_fields() {
    let now = Instant::now();
    let mut mapper = MetadataAdapter::new(DISPLAY);
    assert_eq!(mapper.route_update(&route(7, 350), now).unwrap(), [Some(RouteStarted(ID)), None]);
    assert_eq!(mapper.maneuver_update(&maneuver(8, 1), now).unwrap(), None);
    let first = turn(mapper.maneuver_update(&maneuver(7, 2), now).unwrap());
    assert_eq!((first.action, first.next_turn, first.road_name.as_str()), (1, 3, "Next Road"));
    let update = RouteGuidanceManeuverInformation {
        route_guidance_display_component_id: DISPLAY,
        index: 7,
        after_maneuver_road_name: Some("".into()),
        ..Default::default()
    };
    let changed = turn(mapper.maneuver_update(&update, now).unwrap());
    assert_eq!(
        (changed.action, changed.next_turn, changed.road_name.as_str()),
        (2, 3, "Current Road")
    );
    assert_eq!((changed.total_distance, changed.remaining_distance), (850, 350));
    assert_eq!(mapper.maneuver_update(&update, now).unwrap(), None);
    let list = RouteGuidanceUpdate {
        route_guidance_maneuver_current_list: Some(vec![8].into()),
        ..Default::default()
    };
    let [_, changed] = mapper.route_update(&list, now).unwrap();
    let changed = turn(changed);
    assert_eq!((changed.action, changed.next_turn, changed.remaining_distance), (1, 7, 850));
}

#[test]
fn identical_arrows_at_different_indices_still_show_once_per_maneuver() {
    let (mut mapper, now) = shown();
    assert_eq!(mapper.maneuver_update(&maneuver(8, 2), now).unwrap(), None);
    let [_, show] = mapper.route_update(&route(8, 350), now).unwrap();
    assert_eq!(turn(show).action, 1);
    assert_eq!(mapper.route_update(&route(8, 350), now).unwrap(), [None, None]);
    for seconds in 1..=20 {
        let at = now + Duration::from_secs(seconds);
        let distance = 350 - seconds as u32;
        let [start, changed] = mapper.route_update(&route(8, distance), at).unwrap();
        assert_eq!(start, None);
        let changed = turn(changed);
        assert_eq!((changed.action, changed.remaining_distance), (2, distance as i32));
        assert_eq!(mapper.route_update(&route(8, distance), at).unwrap(), [None, None]);
        assert_eq!(mapper.expire(at), None);
    }
}

#[test]
fn stationary_turn_expires_without_host_refresh_or_replay() {
    let (mut mapper, now) = shown();
    for seconds in 1..180 {
        let at = now + Duration::from_secs(seconds);
        assert!(mapper.navigation_active(at));
        assert_eq!(mapper.expire(at), None);
    }
    let expiry = now + STALE_ROUTE;
    assert_eq!(mapper.expire(expiry), Some(RouteEnded(ID)));
    assert!(!mapper.navigation_active(expiry));
    assert_eq!(mapper.expire(expiry), None);
}

#[test]
fn only_valid_current_maneuver_for_this_display_renews_an_active_route() {
    let (mut mapper, now) = shown();
    let renewal = now + Duration::from_secs(179);
    assert_eq!(mapper.maneuver_update(&maneuver(7, 2), renewal).unwrap(), None);
    assert!(mapper.navigation_active(now + STALE_ROUTE));
    assert_eq!(mapper.expire(now + STALE_ROUTE), None);
    assert_eq!(mapper.expire(renewal + STALE_ROUTE), Some(RouteEnded(ID)));

    let (mut mapper, now) = shown();
    let before_expiry = now + Duration::from_secs(179);
    let mut other = maneuver(7, 2);
    other.route_guidance_display_component_id = 17;
    assert_eq!(mapper.maneuver_update(&other, before_expiry).unwrap(), None);
    assert_eq!(
        mapper
            .maneuver_update(&maneuver(8, 2), before_expiry)
            .unwrap(),
        None
    );
    let mut invalid = maneuver(7, 2);
    invalid.distance_between_maneuver = Some(u32::MAX);
    assert!(mapper.maneuver_update(&invalid, before_expiry).is_err());
    let expiry = now + STALE_ROUTE;
    assert_eq!(mapper.maneuver_update(&maneuver(7, 2), expiry).unwrap(), Some(RouteEnded(ID)));
    assert!(!mapper.navigation_active(expiry));
    assert_eq!(mapper.expire(expiry), None);
}

#[test]
fn expiry_before_timer_ends_old_route_before_new_delta() {
    let (mut mapper, now) = shown();
    let expiry = now + STALE_ROUTE;
    assert_eq!(
        mapper.route_update(&route(7, 100), expiry).unwrap(),
        [Some(RouteEnded(ID)), Some(RouteStarted(RouteId(2)))]
    );
    assert_eq!(mapper.expire(expiry), None);
    assert!(matches!(
        mapper.maneuver_update(&maneuver(7, 2), expiry).unwrap(),
        Some(TurnChanged(RouteId(2), _))
    ));
}

#[test]
fn empty_list_grace_preserves_cache_but_stale_route_discards_it() {
    let (mut mapper, now) = shown();
    let empty = RouteGuidanceUpdate {
        distance_remaining_to_next_maneuver: Some(900),
        route_guidance_maneuver_current_list: Some(vec![].into()),
        ..Default::default()
    };
    assert_eq!(mapper.route_update(&empty, now).unwrap(), [None, None]);
    let early = now + Duration::from_secs(2);
    assert_eq!(mapper.expire(early), None);
    assert_eq!(mapper.route_update(&empty, early).unwrap(), [None, None]);
    assert_eq!(mapper.maneuver_update(&maneuver(7, 1), early).unwrap(), None);
    let [_, snapshot] = mapper.navigation_snapshot(early);
    let previous = turn(snapshot);
    assert_eq!((previous.next_turn, previous.remaining_distance), (3, 350));
    assert_eq!(mapper.expire(now + EMPTY_LIST_GRACE), Some(TurnHidden(ID)));
    assert!(mapper.navigation_active(now + EMPTY_LIST_GRACE));
    assert_eq!(mapper.expire(now + EMPTY_LIST_GRACE), None);
    let late = early + STALE_ROUTE - Duration::from_secs(1);
    assert_eq!(mapper.maneuver_update(&maneuver(7, 2), late).unwrap(), None);
    assert!(!mapper.navigation_active(early + STALE_ROUTE));
    let [start, change] = mapper.route_update(&route(7, 200), late).unwrap();
    assert_eq!(start, None);
    let restored = turn(change);
    assert_eq!((restored.action, restored.next_turn, restored.remaining_distance), (1, 3, 200));
    let expiry = late + STALE_ROUTE;
    assert_eq!(mapper.expire(expiry), Some(RouteEnded(ID)));
    assert_eq!(
        mapper.route_update(&route(7, 100), expiry).unwrap(),
        [Some(RouteStarted(RouteId(2))), None]
    );
}

#[test]
fn updates_for_other_displays_and_missing_route_state_do_not_show_guidance() {
    let now = Instant::now();
    let mut mapper = MetadataAdapter::new(DISPLAY);
    let mut other = maneuver(7, 2);
    other.route_guidance_display_component_id = 17;
    assert_eq!(mapper.maneuver_update(&other, now).unwrap(), None);
    let mut update = route(7, 350);
    update.route_guidance_display_component_id = vec![17];
    assert_eq!(mapper.route_update(&update, now).unwrap(), [None, None]);
    mapper.maneuver_update(&maneuver(7, 2), now).unwrap();
    update.route_guidance_display_component_id.clear();
    update.route_guidance_state = None;
    assert_eq!(mapper.route_update(&update, now).unwrap(), [None, None]);
    update.route_guidance_state = Some(RouteGuidanceState::ReroutingRecalculatingTheRoute);
    assert!(matches!(
        mapper.route_update(&update, now).unwrap(),
        [Some(RouteStarted(ID)), Some(TurnChanged(ID, _))]
    ));
}

#[test]
fn unmapped_types_hide_old_arrow_and_keep_text_and_distance_for_later_updates() {
    for kind in [8, 9, 17, 51] {
        let (mut mapper, now) = shown();
        assert_eq!(mapper.maneuver_update(&maneuver(7, kind), now).unwrap(), Some(TurnHidden(ID)));
        assert_eq!(mapper.unmapped_maneuver(), Some(kind));
        assert_eq!(mapper.expire(now), None);
        let update = RouteGuidanceManeuverInformation {
            route_guidance_display_component_id: DISPLAY,
            index: 7,
            maneuver_type: Some(ManeuverType::LeftTurnAngleIsBetween45And135Degrees),
            ..Default::default()
        };
        let restored = turn(mapper.maneuver_update(&update, now).unwrap());
        assert_eq!(
            (restored.action, restored.road_name.as_str(), restored.remaining_distance),
            (1, "Next Road", 350)
        );
    }
}

#[test]
fn only_roundabout_u_turn_waits_for_a_verified_driving_side() {
    let now = Instant::now();
    for kind in [4, 18, 26] {
        let mut mapper = MetadataAdapter::new(DISPLAY);
        mapper.route_update(&route(7, 350), now).unwrap();
        let first = turn(mapper.maneuver_update(&maneuver(7, kind), now).unwrap());
        assert_eq!((first.action, first.next_turn), (1, 5));
    }
    let mut mapper = MetadataAdapter::new(DISPLAY);
    mapper.route_update(&route(7, 350), now).unwrap();
    assert_eq!(mapper.maneuver_update(&maneuver(7, 19), now).unwrap(), None);
    let mut update = RouteGuidanceManeuverInformation {
        route_guidance_display_component_id: DISPLAY,
        index: 7,
        driving_side: Some(DrivingSide::LeftOrClockwiseForRoundabouts),
        ..Default::default()
    };
    assert_eq!(turn(mapper.maneuver_update(&update, now).unwrap()).next_turn, 6);
    update.driving_side = Some(DrivingSide::RightOrAntiClockwiseForRoundabouts);
    assert_eq!(turn(mapper.maneuver_update(&update, now).unwrap()).next_turn, 4);
}

#[test]
fn maneuver_storage_is_bounded_and_keeps_the_current_entry() {
    let (mut mapper, now) = shown();
    for index in 10..50 {
        mapper.maneuver_update(&maneuver(index, 1), now).unwrap();
    }
    assert_eq!(mapper.route.maneuvers.len(), 8);
    let [_, changed] = mapper.route_update(&route(7, 300), now).unwrap();
    assert_eq!(turn(changed).next_turn, 3);
    assert_eq!(mapper.route_update(&route(10, 300), now).unwrap(), [None, Some(TurnPending(ID))]);
    assert!(mapper.route.current().is_none());
    assert_eq!(mapper.route_update(&route(10, 250), now).unwrap(), [None, None]);
}

#[test]
fn split_maneuver_preserves_the_live_card_and_replays_only_the_complete_new_turn() {
    for delay in [Duration::from_millis(199), Duration::from_secs(5)] {
        let (mut mapper, now) = shown();
        assert_eq!(mapper.route_update(&route(8, 120), now).unwrap(), [None, Some(TurnPending(ID))]);
        assert_eq!(mapper.navigation_snapshot(now), [Some(RouteStarted(ID)), None]);
        let mut partial = maneuver(8, 1);
        partial.maneuver_type = None;
        partial.after_maneuver_road_name = Some("New Road".into());
        assert_eq!(mapper.maneuver_update(&partial, now).unwrap(), None);
        let at = now + delay;
        assert_eq!(mapper.expire(at), None);
        assert_eq!(mapper.route_update(&route(8, 110), at).unwrap(), [None, None]);
        assert_eq!(mapper.navigation_snapshot(at), [Some(RouteStarted(ID)), None]);

        let direction = RouteGuidanceManeuverInformation {
            route_guidance_display_component_id: DISPLAY,
            index: 8,
            maneuver_type: Some(ManeuverType::LeftTurnAngleIsBetween45And135Degrees),
            ..Default::default()
        };
        let update = turn(mapper.maneuver_update(&direction, at).unwrap());
        assert_eq!((update.action, update.next_turn, update.remaining_distance), (1, 7, 110));
        assert_eq!(update.road_name, "New Road");
        assert_eq!(
            mapper.navigation_snapshot(at),
            [Some(RouteStarted(ID)), Some(TurnChanged(ID, update))]
        );
        assert_eq!(mapper.maneuver_update(&direction, at).unwrap(), None);
    }
}

#[test]
fn roundabout_waits_for_side_and_new_distance_without_reusing_the_old_distance() {
    let (mut mapper, now) = shown();
    let mut next = route(8, 100);
    next.distance_remaining_to_next_maneuver = None;
    assert_eq!(mapper.route_update(&next, now).unwrap(), [None, Some(TurnPending(ID))]);
    let mut detail = maneuver(8, 19);
    detail.distance_between_maneuver = None;
    assert_eq!(mapper.maneuver_update(&detail, now).unwrap(), None);
    assert_eq!(mapper.unmapped_maneuver(), None);
    let later = now + Duration::from_secs(1);
    assert_eq!(mapper.expire(later), None);
    detail.driving_side = Some(DrivingSide::LeftOrClockwiseForRoundabouts);
    assert_eq!(mapper.maneuver_update(&detail, later).unwrap(), None);
    assert_eq!(mapper.navigation_snapshot(later), [Some(RouteStarted(ID)), None]);
    let [event, change] = mapper.route_update(&route(8, 90), later).unwrap();
    assert_eq!(event, None);
    let update = turn(change);
    assert_eq!((update.action, update.next_turn, update.remaining_distance), (1, 6, 90));
}

#[test]
fn roundabout_correction_at_the_same_index_suspends_replay_until_the_side_arrives() {
    let (mut mapper, now) = shown();
    assert_eq!(mapper.maneuver_update(&maneuver(7, 19), now).unwrap(), Some(TurnPending(ID)));
    let later = now + Duration::from_secs(1);
    assert_eq!(mapper.expire(later), None);
    assert_eq!(mapper.route_update(&route(7, 300), later).unwrap(), [None, None]);
    assert_eq!(mapper.navigation_snapshot(later), [Some(RouteStarted(ID)), None]);
    let side = RouteGuidanceManeuverInformation {
        route_guidance_display_component_id: DISPLAY,
        index: 7,
        driving_side: Some(DrivingSide::RightOrAntiClockwiseForRoundabouts),
        ..Default::default()
    };
    let update = turn(mapper.maneuver_update(&side, later).unwrap());
    assert_eq!((update.action, update.next_turn, update.remaining_distance), (1, 4, 300));
}

#[test]
fn late_details_for_skipped_maneuvers_never_use_the_current_distance() {
    let (mut mapper, now) = shown();
    assert_eq!(mapper.route_update(&route(8, 120), now).unwrap(), [None, Some(TurnPending(ID))]);
    let early = now + Duration::from_millis(199);
    assert_eq!(mapper.route_update(&route(9, 90), early).unwrap(), [None, None]);
    assert_eq!(mapper.expire(now + Duration::from_millis(200)), None);
    let late = now + Duration::from_secs(2);
    assert_eq!(mapper.maneuver_update(&maneuver(8, 2), late).unwrap(), None);
    assert_eq!(mapper.navigation_snapshot(late), [Some(RouteStarted(ID)), None]);
    let update = turn(mapper.maneuver_update(&maneuver(9, 1), late).unwrap());
    assert_eq!((update.action, update.next_turn, update.remaining_distance), (1, 7, 90));
}

#[test]
fn pending_replacement_ends_with_the_route_and_does_not_replay_on_expiry() {
    let (mut mapper, now) = shown();
    assert_eq!(mapper.route_update(&route(8, 120), now).unwrap(), [None, Some(TurnPending(ID))]);
    let expiry = now + STALE_ROUTE;
    assert_eq!(mapper.expire(expiry - Duration::from_secs(1)), None);
    assert_eq!(mapper.navigation_snapshot(expiry), [None, None]);
    assert_eq!(mapper.expire(expiry), Some(RouteEnded(ID)));
    assert_eq!(mapper.maneuver_update(&maneuver(8, 1), expiry).unwrap(), None);
    assert_eq!(mapper.expire(expiry), None);
}

#[test]
fn empty_list_or_unsupported_turn_hides_a_pending_card_once() {
    let (mut mapper, now) = shown();
    assert_eq!(mapper.route_update(&route(8, 120), now).unwrap(), [None, Some(TurnPending(ID))]);
    let empty = RouteGuidanceUpdate {
        route_guidance_maneuver_current_list: Some(vec![].into()),
        ..Default::default()
    };
    assert_eq!(mapper.route_update(&empty, now).unwrap(), [None, None]);
    assert_eq!(mapper.expire(now + Duration::from_secs(2)), None);
    let due = now + EMPTY_LIST_GRACE;
    assert_eq!(mapper.expire(due), Some(TurnHidden(ID)));
    assert_eq!(mapper.expire(due), None);

    let (mut mapper, now) = shown();
    assert_eq!(mapper.route_update(&route(8, 120), now).unwrap(), [None, Some(TurnPending(ID))]);
    assert_eq!(mapper.maneuver_update(&maneuver(8, 8), now).unwrap(), Some(TurnHidden(ID)));
    assert_eq!(mapper.maneuver_update(&maneuver(8, 8), now).unwrap(), None);
    assert_eq!(turn(mapper.maneuver_update(&maneuver(8, 1), now).unwrap()).action, 1);
}

#[test]
fn route_end_and_source_refusal_clear_old_data_without_reusing_it() {
    for phase in [
        RouteGuidanceState::NoRouteSetARouteIsNotSet,
        RouteGuidanceState::ArrivedArrivedAtTheDestination,
    ] {
        let (mut mapper, now) = shown();
        assert_eq!(mapper.route_update(&route(8, 120), now).unwrap(), [None, Some(TurnPending(ID))]);
        let end = RouteGuidanceUpdate {
            route_guidance_state: Some(phase),
            ..Default::default()
        };
        assert_eq!(mapper.route_update(&end, now).unwrap(), [Some(RouteEnded(ID)), None]);
        assert!(!mapper.navigation_active(now));
        assert_eq!(mapper.expire(now + Duration::from_secs(1)), None);
        assert_eq!(
            mapper.route_update(&route(7, 350), now).unwrap(),
            [Some(RouteStarted(RouteId(2))), None]
        );
    }
    let (mut mapper, now) = shown();
    let refusal = RouteGuidanceUpdate {
        source_supports_route_guidance: Some(false),
        ..Default::default()
    };
    assert_eq!(mapper.route_update(&refusal, now).unwrap(), [Some(RouteEnded(ID)), None]);
    mapper.maneuver_update(&maneuver(7, 2), now).unwrap();
    assert_eq!(mapper.route_update(&route(7, 350), now).unwrap(), [None, None]);
    let allowed = RouteGuidanceUpdate {
        source_supports_route_guidance: Some(true),
        ..Default::default()
    };
    assert!(matches!(
        mapper.route_update(&allowed, now).unwrap(),
        [Some(RouteStarted(RouteId(2))), Some(TurnChanged(RouteId(2), _))]
    ));
}

#[test]
fn honda_keeps_focus_through_silence_and_does_not_replay_a_pending_turn() {
    let now = Instant::now();
    let mut behavior = ProfileBehavior::new(Subscriptions {
        navigation: true,
        media: true,
    });
    behavior.on_event(now, ChannelId(Some("20772104".into())));
    behavior.on_event(now, TbtSubscription(true));
    let mut mapper = MetadataAdapter::new(DISPLAY);
    mapper.maneuver_update(&maneuver(7, 2), now).unwrap();
    let [started, shown] = mapper.route_update(&route(7, 350), now).unwrap();
    assert_eq!(behavior.on_event(now, Host(started.unwrap())), [SetNaviModule(Running)]);
    assert!(matches!(
        behavior.on_event(now, Host(shown.unwrap())).as_slice(),
        [SetNaviModule(Running), SendNextTurn(NextTurn { action: 1, .. })]
    ));

    let tick = || Tick { video_queue_empty: true };
    assert_eq!(behavior.next_deadline(), None);
    assert!(
        behavior
            .on_event(now + Duration::from_secs(12), tick())
            .is_empty()
    );
    let at = now + Duration::from_secs(13);
    let [_, pending] = mapper.route_update(&route(8, 500), at).unwrap();
    assert!(behavior.on_event(at, Host(pending.unwrap())).is_empty());
    assert_eq!(behavior.next_deadline(), None);
    assert!(behavior.on_event(at, TbtSubscription(false)).is_empty());
    assert!(behavior.on_event(at, TbtSubscription(true)).is_empty());
    let later = at + Duration::from_secs(3);
    assert!(behavior.on_event(later, tick()).is_empty());
    let next = mapper.maneuver_update(&maneuver(8, 1), later).unwrap();
    assert!(matches!(
        behavior.on_event(later, Host(next.unwrap())).as_slice(),
        [SendNextTurn(NextTurn {
            action: 1,
            remaining_distance: 500,
            ..
        })]
    ));
    assert!(behavior.on_event(later, TbtSubscription(false)).is_empty());
    let expired = later + STALE_ROUTE;
    assert_eq!(
        behavior.on_event(expired, Host(mapper.expire(expired).unwrap())),
        [SetNaviModule(Idle)]
    );
    assert!(behavior.on_event(expired, TbtSubscription(true)).is_empty());
}

#[test]
fn now_playing_preserves_progress_and_duration_but_openlife_uses_its_own_source_id_and_mode() {
    assert_eq!(NowPlayingUpdate::PACKET_ID, 0x5001);
    let mut mapper = MetadataAdapter::new(DISPLAY);
    let [Some(NowPlaying::Track(track)), Some(NowPlaying::Position(position))] = mapper.now_playing(&music()).unwrap() else {
        panic!()
    };
    assert_eq!(track.source.as_deref(), Some("M"));
    assert_eq!(track.duration_s, Some(1));
    assert_eq!(
        position,
        Position {
            elapsed_ms: 1234,
            playing: None
        }
    );
    assert_eq!(
        proto::media_info(&track, &[], "42"),
        [
            10, 2, b'4', b'2', 18, 1, b'S', 26, 1, b'A', 34, 1, b'B', 42, 0, 48, 1, 56, 0, 66, 2, b'-', b'1', 72, 2
        ]
    );
    assert_eq!(proto::media_progress_bar(position.elapsed_ms as i32), [8, 0xd2, 9]);
    assert_eq!(mapper.now_playing(&music()).unwrap(), [None, None]);
}

#[test]
fn now_playing_deltas_keep_absent_fields_clear_empty_fields_and_do_not_repeat_info() {
    let mut mapper = MetadataAdapter::new(DISPLAY);
    mapper.now_playing(&music()).unwrap();
    let elapsed_only = NowPlayingUpdate::decode_from_bytes(&[
        0, 12, 0, 1, // playback group
        0, 8, 0, 1, 0, 0, 0, 0, // present zero elapsed ms, including backwards seek
    ]);
    let [info, position] = mapper.now_playing(&elapsed_only).unwrap();
    assert_eq!(info, None);
    assert_eq!(
        position,
        Some(NowPlaying::Position(Position {
            elapsed_ms: 0,
            playing: None
        }))
    );
    let album_clear = NowPlayingUpdate {
        media_item_attributes: Some(NowPlayingUpdateMediaItemAttributes {
            media_item_album_title: Some("".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let [Some(NowPlaying::Track(track)), None] = mapper.now_playing(&album_clear).unwrap() else {
        panic!()
    };
    assert_eq!(
        (track.song.as_deref(), track.artist.as_deref(), track.album.as_deref()),
        (Some("S"), Some("A"), Some(""))
    );
    let mut fresh = MetadataAdapter::new(DISPLAY);
    assert_eq!(fresh.now_playing(&elapsed_only).unwrap(), [None, position]);
}

#[test]
fn playback_status_never_controls_the_stream_or_its_snapshot() {
    let mut mapper = MetadataAdapter::new(DISPLAY);
    for status in [
        PlaybackStatus::Playing,
        PlaybackStatus::Paused,
        PlaybackStatus::Stopped,
        PlaybackStatus::Playing,
    ] {
        let update = NowPlayingUpdate {
            playback_attributes: Some(NowPlayingUpdatePlaybackAttributes {
                playback_status: Some(status),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(mapper.now_playing(&update).unwrap(), [None, None]);
    }
    let mut update = music();
    update.playback_attributes.as_mut().unwrap().playback_status = Some(PlaybackStatus::Playing);
    let progress = Some(NowPlaying::Position(Position {
        elapsed_ms: 1234,
        playing: None,
    }));
    assert_eq!(mapper.now_playing(&update).unwrap()[1], progress);
    update.playback_attributes.as_mut().unwrap().playback_status = Some(PlaybackStatus::Paused);
    assert_eq!(mapper.now_playing(&update).unwrap(), [None, None]);
    assert_eq!(mapper.playing_snapshot()[1], progress);
}

#[test]
fn persistent_id_clears_old_item_while_later_source_delta_preserves_new_item() {
    let mut mapper = MetadataAdapter::new(DISPLAY);
    mapper.now_playing(&music()).unwrap();
    let next = NowPlayingUpdate {
        media_item_attributes: Some(NowPlayingUpdateMediaItemAttributes {
            media_item_persistent_identifier: Some(2),
            media_item_title: Some("New".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let [Some(NowPlaying::Track(track)), position] = mapper.now_playing(&next).unwrap() else {
        panic!()
    };
    assert_eq!(
        track,
        Track {
            song: Some("New".into()),
            ..empty_track(Some("M".into()))
        }
    );
    assert_eq!(mapper.pid, Some(2));
    assert_eq!(
        position,
        Some(NowPlaying::Position(Position {
            elapsed_ms: 0,
            playing: None
        }))
    );
    let app = NowPlayingUpdate {
        playback_attributes: Some(NowPlayingUpdatePlaybackAttributes {
            playback_app_name: Some("Podcast".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let [Some(NowPlaying::Track(updated)), None] = mapper.now_playing(&app).unwrap() else {
        panic!()
    };
    assert_eq!(
        updated,
        Track {
            source: Some("Podcast".into()),
            ..track
        }
    );
    assert_eq!(mapper.pid, Some(2));
}

#[test]
fn rejected_protocol_values_do_not_poison_retained_metadata() {
    let mut mapper = MetadataAdapter::new(DISPLAY);
    mapper.now_playing(&music()).unwrap();
    let mut bad = music();
    bad.media_item_attributes.as_mut().unwrap().media_item_title = Some("路".repeat(171));
    assert!(mapper.now_playing(&bad).is_err());
    assert_eq!(mapper.now_playing(&music()).unwrap(), [None, None]);
    bad = music();
    bad.media_item_attributes.as_mut().unwrap().media_item_title = Some("Other".into());
    bad.playback_attributes
        .as_mut()
        .unwrap()
        .playback_elapsed_time_in_milliseconds = Some(u32::MAX);
    assert!(mapper.now_playing(&bad).is_err());
    assert_eq!(mapper.now_playing(&music()).unwrap(), [None, None]);
    let (mut mapper, now) = shown();
    let mut bad_road = maneuver(7, 1);
    bad_road.after_maneuver_road_name = Some("路".repeat(86));
    assert!(mapper.maneuver_update(&bad_road, now).is_err());
    assert!(mapper.route_update(&route(7, u32::MAX), now).is_err());
    assert_eq!(mapper.route_update(&route(7, 350), now).unwrap(), [None, None]);
}

#[test]
fn session_reset_retires_the_merged_track_position_and_maneuver_cache() {
    let (mut mapper, now) = shown();
    let [Some(NowPlaying::Track(mut track)), _] = mapper.now_playing(&music()).unwrap() else {
        panic!()
    };
    let [NowPlaying::Track(clear), NowPlaying::Position(position)] = mapper.reset() else {
        panic!()
    };
    track.merge(clear);
    assert!(track.is_silent());
    assert_eq!(track.source.as_deref(), Some(""));
    assert_eq!(track.artist.as_deref(), Some(""));
    assert_eq!(track.album.as_deref(), Some(""));
    assert_eq!(track.duration_s, Some(0));
    assert_eq!(
        position,
        Position {
            elapsed_ms: 0,
            playing: None
        }
    );
    assert!(!mapper.navigation_active(now));
    assert_eq!(
        mapper.route_update(&route(7, 350), now).unwrap(),
        [Some(RouteStarted(RouteId(2))), None]
    );
    assert_eq!(mapper.pid, None);
    assert_eq!(mapper.elapsed_ms, None);
}

#[test]
fn navigation_activity_precedes_maneuver_and_subscription_and_stops_on_expiry() {
    let now = Instant::now();
    let mut mapper = MetadataAdapter::new(DISPLAY);
    let active = RouteGuidanceUpdate {
        route_guidance_state: Some(RouteGuidanceState::RouteSetARouteIsSet),
        ..Default::default()
    };
    assert_eq!(mapper.route_update(&active, now).unwrap(), [Some(RouteStarted(ID)), None]);
    assert!(mapper.navigation_active(now));
    let expiry = now + STALE_ROUTE;
    assert!(!mapper.navigation_active(expiry));
    assert_eq!(mapper.expire(expiry), Some(RouteEnded(ID)));
    assert_eq!(mapper.maneuver_update(&maneuver(7, 2), expiry).unwrap(), None);
    assert!(!mapper.navigation_active(expiry));
}

impl MetadataAdapter {
    pub(crate) fn navigation_snapshot(&self, now: Instant) -> [Option<HostNavigation>; 2] {
        let route = &self.route;
        let Some(id) = route.id.filter(|_| !route.stale(now)) else {
            return [None, None];
        };
        let turn = match &route.card {
            TurnCard::Current(_, turn) if !route.empty(now) => Some(HostNavigation::TurnChanged(id, turn.clone())),
            _ => None,
        };
        [Some(HostNavigation::RouteStarted(id)), turn]
    }

    pub(crate) fn playing_snapshot(&self) -> [Option<NowPlaying>; 2] {
        let info = (self.track != Track::default()).then(|| NowPlaying::Track(self.track.clone()));
        [info, self.elapsed_ms.map(position)]
    }
}
