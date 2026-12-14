use crate::{monitor::Monitor, proxy_rpc::car_manager::CarManager};
use async_trait::async_trait;
use bytes::Bytes;
use catplay_carplay::{
    rtsp_frame::{RtspError, RtspResult},
    screen::rx::ScreenReceiverSink,
    video::{AvccConfigExtended, EncodedVideoFrame},
};
use catplay_util::AsyncShutdown;
use serde_json::json;

pub struct Screen {
    owner: u64,
    stream: u64,
    link: CarManager,
    monitor: Monitor,
    headers: crate::proxy_rpc::avc::ParameterSets,
}
impl Screen {
    pub fn new(link: CarManager, monitor: Monitor, owner: u64) -> Self {
        Self {
            owner,
            stream: monitor.audio_id(),
            link,
            monitor,
            headers: Default::default(),
        }
    }
}
#[async_trait]
impl ScreenReceiverSink for Screen {
    async fn init(&mut self) -> RtspResult<()> {
        Ok(())
    }
    async fn on_connected(&mut self) -> RtspResult<()> {
        self.link.phone_screen_started(self.owner, self.stream);
        self.monitor.emit(json!({"event":"video_stream_started"}));
        Ok(())
    }
    async fn set_avcc_config(&mut self, config: AvccConfigExtended) -> RtspResult<()> {
        if config.hevc {
            return Err(RtspError::NotSupported);
        }
        self.headers
            .configure(Bytes::copy_from_slice(&config.avcc.sps_pps))?;
        self.monitor
            .emit(json!({"event":"video_format","codec":"H264","width":config.width,"height":config.height}));
        Ok(())
    }
    async fn process_frame(&mut self, frame: EncodedVideoFrame) -> RtspResult<()> {
        let timestamp = frame
            .pts
            .0
            .saturating_duration_since(self.link.start())
            .as_millis() as u32;
        if let Some(bytes) = self.headers.prepare(frame.data.freeze())? {
            let idr = crate::proxy_rpc::avc::is_idr(&bytes)?;
            self.link
                .phone_video(self.owner, self.stream, bytes, timestamp, idr);
        }
        Ok(())
    }
}
impl AsyncShutdown for Screen {
    async fn shutdown(&mut self) {
        self.headers = Default::default();
        self.link.phone_screen_stopped(self.owner, self.stream);
        self.monitor.emit(json!({"event":"video_stopped"}));
    }
}
