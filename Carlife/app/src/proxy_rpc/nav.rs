use crate::monitor::Monitor;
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
                .emit(json!({"event":"navigation_update","iap2_id":"0x5201","source":"phone_csm","fields":format!("{update:?}")}));
            let Some(mut state) = self.link.metadata_for(self.epoch) else {
                return Ok(());
            };
            let events = state
                .adapter
                .route_update(update, Instant::now())
                .map_err(|error| format!("map iAP2 RouteGuidanceUpdate 0x5201: {error:#?}"))?;
            for event in events.into_iter().flatten() {
                state.navigation(&self.link, event);
            }
            if let Some(kind) = state.adapter.unmapped_maneuver() {
                self.monitor
                    .emit(json!({"event":"navigation_metadata_unmapped","apple_maneuver":kind}));
            }
        }
        if let Some(update) = packet.cast::<RouteGuidanceManeuverInformation>() {
            self.monitor
                .emit(json!({"event":"navigation_maneuver","iap2_id":"0x5202","source":"phone_csm","fields":format!("{update:?}")}));
            let Some(mut state) = self.link.metadata_for(self.epoch) else {
                return Ok(());
            };
            let event = state
                .adapter
                .maneuver_update(update, Instant::now())
                .map_err(|error| format!("map iAP2 RouteGuidanceManeuverInformation 0x5202: {error:#?}"))?;
            if let Some(event) = event {
                state.navigation(&self.link, event);
            }
            if let Some(kind) = state.adapter.unmapped_maneuver() {
                self.monitor
                    .emit(json!({"event":"navigation_metadata_unmapped","apple_maneuver":kind}));
            }
        }
        if let Some(update) = packet.cast::<LaneGuidanceInformation>() {
            self.monitor
                .emit(json!({"event":"navigation_lanes","source":"phone_csm","fields":format!("{update:?}")}));
        }
        if let Some(update) = packet.cast::<NowPlayingUpdate>() {
            self.monitor
                .emit(json!({"event":"now_playing_update","iap2_id":"0x5001","source":"phone_csm","fields":format!("{update:?}")}));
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
