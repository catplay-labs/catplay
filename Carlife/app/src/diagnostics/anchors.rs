//! Extract only the numeric fields needed to align an independent HU trace.
use super::{AudioPath, Diagnostics};
use openlife_md::{Field, Fields, Message, ModuleControl, service as id, subscription};
use serde_json::json;

pub(super) fn control(d: &Diagnostics, m: &Message, direction: &'static str, stage: &'static str) {
    if !d.timeline_enabled() {
        return;
    }
    let service = m.service_type;
    let mut fields = json!({"id":service,"stage":stage});
    let event = match service {
        id::MODULE_STATUS => {
            let mut list = Fields::new(&m.body);
            let mut states = Vec::new();
            while let Some(f) = list.next_field() {
                if let Field::Bytes { number: 2, value } = f
                    && let Some(pair) = ModuleControl::decode(value)
                {
                    states.push([pair.module, pair.state]);
                }
            }
            fields["modules"] = json!(states);
            "MODULE_STATUS"
        }
        id::HU_MODULE_CONTROL => {
            fields["control"] = json!(ModuleControl::decode(&m.body).map(|m| [m.module, m.state]));
            "HU_MODULE_CONTROL"
        }
        id::HU_DATA_SUBSCRIBE_START | id::HU_DATA_SUBSCRIBE_STOP | id::HU_DATA_SUBSCRIBE => {
            if let Some(v) = subscription::decode(&m.body) {
                fields["module_count"] = json!(v.len());
                fields["modules_truncated"] = json!(v.len() > 32);
                fields["turn_by_turn"] = json!(v.iter().any(|s| s.module == subscription::TURN_BY_TURN));
                fields["modules"] = json!(v.iter().take(32).map(|s| s.module).collect::<Vec<_>>());
            }
            match service {
                id::HU_DATA_SUBSCRIBE_START => "HU_DATA_SUBSCRIBE_START",
                id::HU_DATA_SUBSCRIBE_STOP => "HU_DATA_SUBSCRIBE_STOP",
                _ => "HU_DATA_SUBSCRIBE",
            }
        }
        id::NEXT_TURN => {
            let mut turn = Fields::new(&m.body);
            while let Some(f) = turn.next_field() {
                if let Field::Varint { number, value } = f {
                    let name = match number {
                        1 => "action",
                        2 => "turn",
                        4 => "total_distance",
                        5 => "remaining_distance",
                        _ => continue,
                    };
                    fields[name] = json!(value);
                }
            }
            "NEXT_TURN"
        }
        id::MIC_RECOG_START => {
            d.audio_boundary(AudioPath::Mic, "MIC_RECOG_START");
            "MIC_RECOG_START"
        }
        id::MIC_RECORD_END => {
            d.audio_boundary(AudioPath::Mic, "MIC_RECORD_END");
            "MIC_RECORD_END"
        }
        id::HU_PROTOCOL_VERSION => "HU_PROTOCOL_VERSION",
        _ => return,
    };
    d.timeline(direction, event, || fields);
}

// The transport owns the payload. Retain just its framing metadata across await.
pub(super) struct AudioHeader {
    id: u32,
    pts: u32,
    bytes: usize,
}
impl AudioHeader {
    pub fn read(chunk: &openlife_md::Chunk) -> Option<Self> {
        let header = chunk.body.get(..12)?;
        Some(Self {
            id: u32::from_be_bytes(header[8..12].try_into().unwrap()),
            pts: u32::from_be_bytes(header[4..8].try_into().unwrap()),
            bytes: chunk.body.len() - 12,
        })
    }
    pub fn observe(self, d: &Diagnostics, stage: &'static str) {
        use AudioPath::*;
        let (path, event) = match self.id {
            id::NAVI_TTS_INIT => (Tts, "NAVI_TTS_INIT"),
            id::NAVI_TTS_END => (Tts, "NAVI_TTS_END"),
            id::VR_INIT => (Vr, "VR_INIT"),
            id::VR_STOP => (Vr, "VR_STOP"),
            id::NAVI_TTS_DATA => return d.audio_packet(Tts, self.pts, self.bytes, stage),
            id::VR_DATA => return d.audio_packet(Vr, self.pts, self.bytes, stage),
            id::VR_MIC_DATA => return d.audio_packet(Mic, self.pts, self.bytes, stage),
            _ => return,
        };
        d.audio_boundary(path, event);
        d.timeline("MD->HU", event, || json!({"stage":stage,"id":self.id}));
    }
}

#[cfg(test)]
#[path = "../../tests/timeline_anchors.rs"]
mod tests;
