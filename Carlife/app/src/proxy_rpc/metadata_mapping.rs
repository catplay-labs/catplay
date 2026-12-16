//! Merge iAP2 CSM deltas before handing phone events to OpenLife.
//! See docs/milestone2/hud-metadata.md for sources and deliberately unmapped fields.
use crate::AppResult;
use catplay_csm::msg::{DrivingSide, NowPlayingUpdate, RouteGuidanceManeuverInformation, RouteGuidanceState, RouteGuidanceUpdate};
use openlife_md::{HostNavigation, NextTurn, NowPlaying, Position, RouteId, Track, TurnDetail};
use std::time::{Duration, Instant};

const MANEUVER_CAPACITY: usize = 8;
const STALE_ROUTE: Duration = Duration::from_secs(180);
const EMPTY_LIST_GRACE: Duration = Duration::from_secs(3);

pub struct MetadataAdapter {
    display_id: u16,
    route_number: u64,
    route: Route,
    pid: Option<u64>,
    track: Track,
    elapsed_ms: Option<u32>,
}
impl MetadataAdapter {
    pub fn new(display_id: u16) -> Self {
        Self {
            display_id,
            route_number: 0,
            route: Route::default(),
            pid: None,
            track: Track::default(),
            elapsed_ms: None,
        }
    }

    pub(crate) fn accepts_route(&self, update: &RouteGuidanceUpdate) -> bool {
        let ids = &update.route_guidance_display_component_id;
        ids.is_empty() || ids.contains(&self.display_id)
    }

    pub(crate) fn accepts_maneuver(&self, update: &RouteGuidanceManeuverInformation) -> bool {
        update.route_guidance_display_component_id == self.display_id
    }

    pub(crate) fn end_reason(update: &RouteGuidanceUpdate) -> Option<&'static str> {
        match update.route_guidance_state {
            Some(RouteGuidanceState::NoRouteSetARouteIsNotSet) => Some("no_route"),
            Some(RouteGuidanceState::ArrivedArrivedAtTheDestination) => Some("arrived"),
            _ if update.source_supports_route_guidance == Some(false) => Some("unsupported_source"),
            _ => None,
        }
    }

    pub(crate) fn expiry_reason(&self, now: Instant) -> Option<&'static str> {
        if self.route.stale(now) {
            Some("stale_route")
        } else if self.route.empty(now) && !matches!(self.route.card, TurnCard::Hidden) {
            Some("empty_list_timeout")
        } else {
            None
        }
    }

    pub fn route_update(&mut self, update: &RouteGuidanceUpdate, now: Instant) -> AppResult<[Option<HostNavigation>; 2]> {
        if !self.accepts_route(update) {
            return Ok([None, None]);
        }
        let next = &mut self.route;
        if Self::end_reason(update).is_some() {
            let ended = next.end();
            next.supported = update.source_supports_route_guidance;
            return Ok([ended, None]);
        }
        if let Some(road) = &update.current_road_name {
            check_text(road, 256, "current road")?;
        }
        if let Some(distance) = update.distance_remaining_to_next_maneuver {
            check_distance(distance)?;
        }
        // A phone delta can cross the expiry boundary before the main loop ticks.
        let expired = next.expire(now);
        if let Some(supported) = update.source_supports_route_guidance {
            next.supported = Some(supported);
        }
        if let Some(road) = &update.current_road_name {
            next.road.clone_from(road);
        }
        next.started |= update.route_guidance_state.is_some();
        if let Some(list) = &update.route_guidance_maneuver_current_list {
            if let Some(&index) = list.first() {
                if next.index != Some(index) {
                    next.distance = None;
                }
                next.index = Some(index);
                next.empty_since = None;
            } else {
                next.empty_since.get_or_insert(now);
            }
        }
        if next.empty_since.is_none() {
            next.distance = update.distance_remaining_to_next_maneuver.or(next.distance);
        }
        next.updated = Some(now);
        if next.started && next.supported != Some(false) && next.id.is_none() {
            self.route_number += 1;
            let id = RouteId(self.route_number);
            next.id = Some(id);
            let start = Some(HostNavigation::RouteStarted(id));
            // Expiry discards all maneuver details, so a fresh route has no turn yet.
            if expired.is_some() {
                return Ok([expired, start]);
            }
            return Ok([start, next.render()]);
        }
        Ok([expired, next.render()])
    }

    pub fn maneuver_update(&mut self, update: &RouteGuidanceManeuverInformation, now: Instant) -> AppResult<Option<HostNavigation>> {
        if !self.accepts_maneuver(update) {
            return Ok(None);
        }
        if let Some(road) = &update.after_maneuver_road_name {
            check_text(road, 256, "after-maneuver road")?;
        }
        if let Some(distance) = update.distance_between_maneuver {
            check_distance(distance)?;
        }
        let next = &mut self.route;
        let expired = next.expire(now);
        let slot = match next.maneuvers.iter().position(|m| m.index == update.index) {
            Some(slot) => slot,
            None => {
                if next.maneuvers.len() == MANEUVER_CAPACITY {
                    // Keep the active maneuver when upcoming entries replace old ones.
                    let oldest = next
                        .maneuvers
                        .iter()
                        .position(|m| Some(m.index) != next.index)
                        .expect("eight cached maneuvers cannot all be the active index");
                    next.maneuvers.remove(oldest);
                }
                next.maneuvers.push(Maneuver {
                    index: update.index,
                    ..Default::default()
                });
                next.maneuvers.len() - 1
            }
        };
        let maneuver = &mut next.maneuvers[slot];
        if let Some(kind) = update.maneuver_type {
            maneuver.kind = Some(kind.into());
        }
        if let Some(side) = update.driving_side {
            maneuver.side = Some(side);
        }
        if let Some(road) = &update.after_maneuver_road_name {
            maneuver.road.clone_from(road);
        }
        if let Some(distance) = update.distance_between_maneuver {
            maneuver.distance = Some(distance);
        }
        if next.empty_since.is_none() && next.index == Some(update.index) && next.id.is_some() {
            next.updated = Some(now);
        }
        Ok(next.render().or(expired))
    }

    pub fn now_playing(&mut self, update: &NowPlayingUpdate) -> AppResult<[Option<NowPlaying>; 2]> {
        let playback = update.playback_attributes.as_ref();
        let item = update.media_item_attributes.as_ref();
        let pid = item
            .and_then(|item| item.media_item_persistent_identifier)
            .or(self.pid);
        let changed_item = self.pid.is_some() && self.pid != pid;
        let mut track = if changed_item {
            empty_track(self.track.source.clone())
        } else {
            self.track.clone()
        };
        if let Some(source) = playback.and_then(|p| p.playback_app_name.as_ref()) {
            check_text(source, 128, "playback app")?;
            track.source = Some(source.clone());
        }
        if let Some(item) = item {
            for (value, target, limit, field) in [
                (&item.media_item_title, &mut track.song, 512, "title"),
                (&item.media_item_artist, &mut track.artist, 256, "artist"),
                (&item.media_item_album_title, &mut track.album, 256, "album"),
            ] {
                if let Some(value) = value {
                    check_text(value, limit, field)?;
                    *target = Some(value.clone());
                }
            }
            if let Some(duration) = item.media_item_playback_duration_in_milliseconds {
                track.duration_s = Some((duration / 1000) as i32);
            }
        }
        let elapsed = playback
            .and_then(|p| p.playback_elapsed_time_in_milliseconds)
            .or(changed_item.then_some(0))
            .or(self.elapsed_ms);
        if elapsed.is_some_and(|ms| ms > i32::MAX as u32) {
            return Err("iAP2 elapsed time exceeds CarLife int32".into());
        }
        let info = (changed_item || track != self.track).then(|| NowPlaying::Track(track.clone()));
        let progress = elapsed.filter(|_| elapsed != self.elapsed_ms).map(position);
        self.pid = pid;
        self.track = track;
        self.elapsed_ms = elapsed;
        Ok([info, progress])
    }

    pub(crate) fn expire(&mut self, now: Instant) -> Option<HostNavigation> {
        self.route.expire(now)
    }

    pub fn navigation_active(&self, now: Instant) -> bool {
        self.route.id.is_some() && !self.route.stale(now)
    }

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

    pub fn reset(&mut self) -> [NowPlaying; 2] {
        self.route = Route::default();
        self.track = Track::default();
        self.elapsed_ms = None;
        self.pid = None;
        [NowPlaying::Track(empty_track(Some(String::new()))), position(0)]
    }

    pub fn unmapped_maneuver(&self) -> Option<u8> {
        let maneuver = self.route.current()?;
        let raw = maneuver.kind?;
        (!maneuver.pending() && maneuver.turn().is_none()).then_some(raw)
    }
}

// A late iAP2 pause from the previous app must not stop the current audio stream.
fn position(elapsed_ms: u32) -> NowPlaying {
    NowPlaying::Position(Position { elapsed_ms, playing: None })
}

// OpenLife merges missing fields into the previous track. Explicit empties retire an item.
fn empty_track(source: Option<String>) -> Track {
    Track {
        source,
        song: Some(String::new()),
        artist: Some(String::new()),
        album: Some(String::new()),
        duration_s: Some(0),
    }
}

#[derive(Default)]
struct Route {
    started: bool,
    id: Option<RouteId>,
    supported: Option<bool>,
    index: Option<u16>,
    road: String,
    distance: Option<u32>,
    maneuvers: Vec<Maneuver>,
    updated: Option<Instant>,
    empty_since: Option<Instant>,
    card: TurnCard,
}

#[derive(Default)]
enum TurnCard {
    #[default]
    Hidden,
    // 0x5201 can precede 0x5202. Leave the previous card on screen, but never replay it.
    AwaitingReplacement,
    Current(u16, NextTurn),
}

impl TurnCard {
    fn await_replacement(&mut self, id: RouteId) -> Option<HostNavigation> {
        if matches!(self, Self::Current(..)) {
            *self = Self::AwaitingReplacement;
            return Some(HostNavigation::TurnPending(id));
        }
        None
    }
}

impl Route {
    fn stale(&self, now: Instant) -> bool {
        self.updated
            .is_some_and(|at| now.duration_since(at) >= STALE_ROUTE)
    }

    fn empty(&self, now: Instant) -> bool {
        self.empty_since
            .is_some_and(|at| now.duration_since(at) >= EMPTY_LIST_GRACE)
    }

    fn expire(&mut self, now: Instant) -> Option<HostNavigation> {
        if self.stale(now) {
            return self.end();
        }
        if self.empty(now) {
            return self.hide();
        }
        None
    }

    fn current(&self) -> Option<&Maneuver> {
        let index = self.index?;
        self.maneuvers.iter().find(|m| m.index == index)
    }

    fn render(&mut self) -> Option<HostNavigation> {
        let id = self.id?;
        // An empty list has no current index to bind new distances or details to.
        // expire() owns the grace deadline. Keep the last complete card until then.
        if self.empty_since.is_some() {
            return None;
        }
        let Some(maneuver) = self.current() else {
            return self.card.await_replacement(id);
        };
        let Some(turn) = maneuver.turn() else {
            if maneuver.pending() {
                return self.card.await_replacement(id);
            }
            return self.hide();
        };
        let Some(distance) = self.distance.or(maneuver.distance) else {
            return self.card.await_replacement(id);
        };
        // Honda 667481a RouteGuidanceBridge uses next-maneuver distance, never trip distance/time.
        let mut info = NextTurn {
            action: 1,
            next_turn: turn,
            road_name: if maneuver.road.trim().is_empty() {
                self.road.clone()
            } else {
                maneuver.road.clone()
            },
            total_distance: distance.max(maneuver.distance.unwrap_or(distance)) as i32,
            remaining_distance: distance as i32,
            detail: TurnDetail::TimeSeconds(0),
        };
        if matches!(&self.card, TurnCard::Current(index, last) if *index == maneuver.index && last == &info) {
            return None;
        }
        // Preserve the standard SHOW for a new maneuver. The Honda profile
        // sends UPDATE instead when its subscribed cluster already has a card.
        let same = matches!(self.card, TurnCard::Current(index, _) if index == maneuver.index);
        self.card = TurnCard::Current(maneuver.index, info.clone());
        if same {
            info.action = 2;
        }
        Some(HostNavigation::TurnChanged(id, info))
    }

    fn hide(&mut self) -> Option<HostNavigation> {
        if matches!(std::mem::take(&mut self.card), TurnCard::Hidden) {
            return None;
        }
        self.id.map(HostNavigation::TurnHidden)
    }
    fn end(&mut self) -> Option<HostNavigation> {
        let id = self.id;
        *self = Self::default();
        id.map(HostNavigation::RouteEnded)
    }
}

#[derive(Default)]
struct Maneuver {
    index: u16,
    kind: Option<u8>,
    side: Option<DrivingSide>,
    road: String,
    distance: Option<u32>,
}
impl Maneuver {
    fn pending(&self) -> bool {
        // A roundabout U-turn also needs the driving side, which may arrive separately.
        self.kind.is_none() || (self.kind == Some(19) && self.side.is_none())
    }

    // P2L's pinned Honda Navigation.swift mapping, including undirected ramps.
    fn turn(&self) -> Option<i32> {
        Some(match self.kind? {
            0 | 3 | 5 | 11 => 1,
            1 | 20 => 7,
            2 | 21 => 3,
            13 | 22 => 0x0b,
            14 | 23 => 0x0c,
            49 | 52 => 8,
            50 | 53 => 2,
            47 => 6,
            48 => 4,
            4 | 18 | 26 => 5,
            19 => {
                if self.side? == DrivingSide::LeftOrClockwiseForRoundabouts {
                    6
                } else {
                    4
                }
            }
            6 | 28..=46 => 9,
            7 => 0x0a,
            10 | 12 | 24 | 25 | 27 => 0x18,
            15 => 0x1d,
            16 => 0x1e,
            _ => return None,
        })
    }
}

fn check_text(value: &str, limit: usize, field: &str) -> AppResult<()> {
    if value.len() > limit {
        return Err(format!("iAP2 {field} exceeds CarLife's {limit}-byte UTF-8 budget").into());
    }
    Ok(())
}
fn check_distance(value: u32) -> AppResult<()> {
    if value > i32::MAX as u32 {
        return Err("iAP2 maneuver distance exceeds CarLife int32".into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/metadata_mapping.rs"]
mod tests;
