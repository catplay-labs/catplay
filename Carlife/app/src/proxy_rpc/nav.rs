use crate::{monitor::Monitor, proxy_rpc::metadata_mapping::MetadataAdapter};
use async_trait::async_trait;
use catplay_csm::{
    decoder::{CsmFlag, CsmPacketBox, CsmPacketId},
    msg::*,
};
use catplay_iap2_client::{CsmClientHandleRef, CsmSession, CsmSessionResult, tokio::ClientSessionHelper};
use catplay_mfi::MfiDeficeRef;
use serde_json::json;
use std::time::Instant;
pub(crate) const DISPLAY_ID: u16 = 4002;

// Bound both arrays independently. A missing packed TLV stays null, an empty one stays [].
fn prefix(values: &[u16]) -> &[u16] {
    &values[..values.len().min(8)]
}

pub struct NavSession {
    mfi: MfiDeficeRef,
    id: IdentificationInformation,
    monitor: Monitor,
    link: crate::proxy_rpc::car_manager::CarManager,
    epoch: u64,
    subscribed: bool,
    identified: bool,
    authenticated: bool,
}
impl NavSession {
    pub fn new(mfi: MfiDeficeRef, monitor: Monitor, link: crate::proxy_rpc::car_manager::CarManager, phone: u64) -> Self {
        let id = IdentificationInformation {
            name: "CatPlay P2L".into(),
            model_identifier: "Linux".into(),
            manufacturer: "lycarplay".into(),
            serial_number: "LY0123456789".into(),
            firmware_version: env!("CARGO_PKG_VERSION").into(),
            hardware_version: "linux".into(),
            messages_sent_by_accessory: IdentificationInformation::pack_ids(&[
                AuthenticationCertificate::PACKET_ID,
                AuthenticationResponse::PACKET_ID,
                StartNowPlayingUpdates::PACKET_ID,
                StopNowPlayingUpdates::PACKET_ID,
                StartRouteGuidanceUpdates::PACKET_ID,
                StopRouteGuidanceUpdates::PACKET_ID,
            ]),
            messages_received_from_device: IdentificationInformation::pack_ids(&[
                RequestAuthenticationCertificate::PACKET_ID,
                RequestAuthenticationChallengeResponse::PACKET_ID,
                AuthenticationFailed::PACKET_ID,
                AuthenticationSucceeded::PACKET_ID,
                RouteGuidanceUpdate::PACKET_ID,
                RouteGuidanceManeuverInformation::PACKET_ID,
                LaneGuidanceInformation::PACKET_ID,
                NowPlayingUpdate::PACKET_ID,
            ]),
            power_providing_capability: PowerProvidingCapability::Advanced,
            maximum_current_drawn_from_device: 0,
            supported_language: vec!["en".into()],
            current_language: "en".into(),
            wireless_car_play_transport_component: vec![WirelessCarPlayTransportComponent {
                transport_component_identifier: 2,
                transport_component_name: "Wireless".into(),
                transport_supports_iap2_connection: CsmFlag::Yes,
                transport_supports_car_play: CsmFlag::Yes,
                ..Default::default()
            }],
            route_guidance_display_component: vec![RouteGuidanceDisplayComponent {
                identifier: DISPLAY_ID,
                name: "Honda HUD".into(),
                max_current_road_name_length: Some(64),
                max_destination_name_length: Some(64),
                max_after_maneuver_road_name_length: Some(64),
                max_maneuver_description_length: Some(128),
                max_guidance_maneuver_storage_capacity: Some(8),
                max_lane_guidance_description_length: Some(64),
                max_lane_guidance_storage_capacity: Some(8),
            }],
            ..Default::default()
        };
        Self {
            mfi,
            id,
            epoch: link.open_metadata(phone),
            link,
            monitor,
            subscribed: false,
            identified: false,
            authenticated: false,
        }
    }
}

impl Drop for NavSession {
    fn drop(&mut self) {
        self.link.close_metadata(self.epoch);
    }
}
#[async_trait]
impl CsmSession for NavSession {
    fn supports_file_transfer(&self) -> bool {
        false
    }
    async fn start(&mut self, _: CsmClientHandleRef) -> CsmSessionResult<()> {
        self.monitor
            .emit(json!({"event":"iap2_link_started","transport":"AirPlay","navigation_received":false}));
        Ok(())
    }
    async fn respond(&mut self, packet: CsmPacketBox, handle: CsmClientHandleRef) -> CsmSessionResult<()> {
        if let Some(update) = packet.cast::<RouteGuidanceUpdate>() {
            self.monitor
                .emit(json!({"event":"navigation_update","iap2_id":"0x5201","source":"phone_csm"}));
            let state = self.link.metadata_for(self.epoch);
            let now = Instant::now();
            self.link.timeline("phone->app", "iap2.route", || {
                let ids = &update.route_guidance_display_component_id;
                let list = update.route_guidance_maneuver_current_list.as_ref();
                let (filter, end, expiry) = match &state {
                    None => (Some("stale_epoch"), None, None),
                    Some(state) if !state.adapter.accepts_route(update) => (Some("display_id"), None, None),
                    Some(state) => match MetadataAdapter::end_reason(update) {
                        Some(reason) => (None, Some(reason), None),
                        None => (None, None, state.adapter.expiry_reason(now)),
                    },
                };
                json!({
                    "epoch": self.epoch, "iap2_id": "0x5201", "filter": filter, "end": end, "expiry": expiry,
                    "display_ids": prefix(ids), "display_count": ids.len(),
                    "route_state": update.route_guidance_state.map(u8::from),
                    "maneuver_state": update.maneuver_state.map(u8::from),
                    "supported": update.source_supports_route_guidance, "visible": update.route_guidance_visible_in_app,
                    "maneuvers": list.map(|v| prefix(v)), "maneuver_count": list.map(|v| v.len()),
                    "maneuver_total": update.route_guidance_maneuver_total_count,
                    "remaining_m": update.distance_remaining_to_next_maneuver,
                    "road_bytes": update.current_road_name.as_ref().map(|v| v.len()),
                })
            });
            let Some(mut state) = state else { return Ok(()) };
            let events = state.adapter.route_update(update, now).map_err(|error| {
                self.link
                    .timeline("app", "navigation.rejected", || json!({"epoch": self.epoch, "iap2_id":"0x5201"}));
                format!("map iAP2 RouteGuidanceUpdate 0x5201: {error:#?}")
            })?;
            for event in events.into_iter().flatten() {
                state.navigation(&self.link, event, "iap2.route");
            }
            if let Some(kind) = state.adapter.unmapped_maneuver() {
                self.monitor
                    .emit(json!({"event":"navigation_metadata_unmapped","apple_maneuver":kind}));
            }
        }
        if let Some(update) = packet.cast::<RouteGuidanceManeuverInformation>() {
            self.monitor
                .emit(json!({"event":"navigation_maneuver","iap2_id":"0x5202","source":"phone_csm"}));
            let state = self.link.metadata_for(self.epoch);
            let now = Instant::now();
            self.link.timeline("phone->app", "iap2.maneuver", || {
                let (filter, expiry) = match &state {
                    None => (Some("stale_epoch"), None),
                    Some(state) if !state.adapter.accepts_maneuver(update) => (Some("display_id"), None),
                    Some(state) => (None, state.adapter.expiry_reason(now)),
                };
                json!({
                    "epoch": self.epoch, "iap2_id": "0x5202", "filter": filter, "expiry": expiry,
                    "display_id": update.route_guidance_display_component_id, "index": update.index,
                    "maneuver_type": update.maneuver_type.map(u8::from),
                    "driving_side": update.driving_side.map(u8::from), "distance_m": update.distance_between_maneuver,
                    "road_bytes": update.after_maneuver_road_name.as_ref().map(|v| v.len()),
                })
            });
            let Some(mut state) = state else { return Ok(()) };
            let event = state
                .adapter
                .maneuver_update(update, now)
                .map_err(|error| {
                    self.link
                        .timeline("app", "navigation.rejected", || json!({"epoch": self.epoch, "iap2_id":"0x5202"}));
                    format!("map iAP2 RouteGuidanceManeuverInformation 0x5202: {error:#?}")
                })?;
            if let Some(event) = event {
                state.navigation(&self.link, event, "iap2.maneuver");
            }
            if let Some(kind) = state.adapter.unmapped_maneuver() {
                self.monitor
                    .emit(json!({"event":"navigation_metadata_unmapped","apple_maneuver":kind}));
            }
        }
        if packet.cast::<LaneGuidanceInformation>().is_some() {
            self.monitor
                .emit(json!({"event":"navigation_lanes","source":"phone_csm"}));
        }
        if let Some(update) = packet.cast::<NowPlayingUpdate>() {
            self.monitor
                .emit(json!({"event":"now_playing_update","iap2_id":"0x5001","source":"phone_csm"}));
            let Some(mut state) = self.link.metadata_for(self.epoch) else {
                return Ok(());
            };
            let messages = state
                .adapter
                .now_playing(update)
                .map_err(|error| format!("map iAP2 NowPlayingUpdate 0x5001: {error:#?}"))?;
            for item in messages.into_iter().flatten() {
                state.playing(&self.link, item);
            }
        }
        if packet.cast::<AuthenticationSucceeded>().is_some() {
            self.authenticated = true;
        }
        let auth_handled = ClientSessionHelper::handle_auth(Some(self.mfi.clone()), &packet, handle.clone()).await?;
        let handled = if auth_handled {
            false
        } else {
            ClientSessionHelper::handle_id(&packet, handle.clone(), &mut self.identified, &self.id).await?
        };
        if self.identified && self.authenticated && !self.subscribed {
            handle.send(&StartRouteGuidanceUpdates {
                route_guidance_display_component_id: vec![DISPLAY_ID],
                source_name: CsmFlag::Yes,
                source_supports_route_guidance: CsmFlag::Yes,
                supports_exit_info: CsmFlag::Yes,
                destination_time_zone_offset_minutes: CsmFlag::Yes,
                ..Default::default()
            })?;
            self.link.timeline(
                "app->phone",
                "iap2.subscribe",
                || json!({"epoch": self.epoch, "iap2_id":"0x5200", "display_id":DISPLAY_ID}),
            );
            handle.send(&StartNowPlayingUpdates {
                media_item_attributes: Some(StartNowPlayingUpdatesMediaItemAttributes {
                    media_item_persistent_identifier: CsmFlag::Yes,
                    media_item_title: CsmFlag::Yes,
                    media_item_artist: CsmFlag::Yes,
                    media_item_album_title: CsmFlag::Yes,
                    media_item_playback_duration_in_milliseconds: CsmFlag::Yes,
                    ..Default::default()
                }),
                playback_attributes: Some(StartNowPlayingUpdatesPlaybackAttributes {
                    playback_elapsed_time_in_milliseconds: CsmFlag::Yes,
                    playback_app_name: CsmFlag::Yes,
                    ..Default::default()
                }),
                ..Default::default()
            })?;
            self.monitor
                .emit(json!({"event":"now_playing_subscription_sent","iap2_id":"0x5000","metadata_received":false}));
            self.subscribed = true;
            self.monitor.emit(json!({"event":"navigation_subscription_sent","iap2_id":"0x5200","display_component":DISPLAY_ID,"navigation_received":false}));
        }
        if handled {
            return Ok(());
        }
        Ok(())
    }
}
