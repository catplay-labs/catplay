//! Volatile CarLife control transcript. No dependency on debug logging, status
//! snapshots or the system diagnostic archive. Export only on explicit request.
use openlife_md::{Message, service as id};
use serde_json::{Value, json};
use std::{fmt::Write, sync::Mutex, time::Instant};

const MAX_RECORDS: usize = 192;
const PAYLOAD_BUDGET: usize = 96 * 1024;

#[derive(Default)]
pub(crate) struct Handshake(Mutex<Trace>);

#[derive(Clone, Default)]
struct Trace {
    start: Option<Instant>,
    records: Vec<Record>,
    used: usize,
    omitted: u64,
}

#[derive(Clone)]
struct Record {
    at_us: u64,
    outgoing: bool,
    id: u32,
    timestamp_ms: u32,
    payload: Vec<u8>,
}

impl Handshake {
    pub fn reset(&self) {
        *self.0.lock().expect("HU sample mutex poisoned") = Trace::default();
    }

    pub fn observe(&self, outgoing: bool, message: &Message) {
        // Preserve unknown Ch1 extensions too. Exclude periodic vehicle data
        // and projection content: they are not part of the negotiation.
        if message.service_type >> 16 != 1
            || matches!(
                message.service_type,
                id::HU_CAR_VELOCITY
                    | id::HU_CAR_GPS
                    | id::HU_CAR_GYROSCOPE
                    | id::HU_CAR_ACCELERATION
                    | id::HU_CAR_OIL
                    | 0x18029 // gear
                    | id::NEXT_TURN
                    | 0x10047 // assistant guide
                    | id::MEDIA_INFO
                    | id::MEDIA_PROGRESS_BAR
            )
        {
            return;
        }
        let mut trace = self.0.lock().expect("HU sample mutex poisoned");
        let now = Instant::now();
        let start = *trace.start.get_or_insert(now);
        let len = message.body.len();
        if trace.records.len() == MAX_RECORDS || trace.used + len > PAYLOAD_BUDGET {
            trace.omitted = trace.omitted.saturating_add(1);
            return;
        }
        trace.used += len;
        trace.records.push(Record {
            at_us: now.duration_since(start).as_micros() as u64,
            outgoing,
            id: message.service_type,
            timestamp_ms: message.timestamp_ms.unwrap_or_default(),
            // Do not retain a whole transport buffer through a Bytes slice.
            payload: message.body.to_vec(),
        });
    }

    pub fn export(&self) -> Option<Value> {
        let trace = self.0.lock().expect("HU sample mutex poisoned").clone();
        if trace.records.is_empty() {
            return None;
        }
        let frames: Vec<_> = trace
            .records
            .into_iter()
            .map(|record| {
                let mut payload_hex = String::with_capacity(record.payload.len() * 2);
                for byte in record.payload {
                    write!(&mut payload_hex, "{byte:02x}").expect("write to String");
                }
                json!({"at_us":record.at_us,"direction":if record.outgoing {"md_to_hu"} else {"hu_to_md"},
                "channel":1,"id":record.id,"timestamp_ms":record.timestamp_ms,"payload_hex":payload_hex})
            })
            .collect();
        Some(json!({"schema":1,"kind":"carlife_handshake","omitted":trace.omitted,"frames":frames}))
    }
}

#[cfg(test)]
#[path = "../../tests/hu_sample.rs"]
mod tests;
