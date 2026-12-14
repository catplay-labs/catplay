use lycarplay_carlife_audio::{
    MICROPHONE_CAPACITY_SAMPLES, MicrophoneError, MicrophoneInput, MicrophonePushReport,
    MicrophoneReadReport,
};
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicBool, Ordering},
};

fn bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

#[test]
fn clone_shares_signed_little_endian_input_and_underflow_is_counted_silence() {
    let input = MicrophoneInput::new();
    let recorder = input.clone();
    let source = [0, 1, -1, i16::MIN, i16::MAX];
    assert_eq!(
        input.push(&bytes(&source)).unwrap(),
        MicrophonePushReport {
            accepted_samples: 5,
            overwritten_samples: 0,
        }
    );
    let mut output = [123; 9];
    assert_eq!(
        recorder.fill(&mut output),
        MicrophoneReadReport {
            provided_samples: 5,
            silence_samples: 4,
        }
    );
    assert_eq!(&output[..5], &source);
    assert_eq!(&output[5..], &[0; 4]);
    let status = input.status();
    assert_eq!(status.capacity_samples, 2560);
    assert_eq!(status.queued_samples, 0);
    assert_eq!(status.received_samples, 5);
    assert_eq!(status.provided_samples, 5);
    assert_eq!(status.silence_samples, 4);
}

#[test]
fn malformed_payload_is_rejected_without_mutating_queued_audio() {
    let input = MicrophoneInput::new();
    input.push(&bytes(&[12, -34])).unwrap();
    let before = input.status();
    assert_eq!(input.push(&[1]), Err(MicrophoneError::OddByteLength(1)));
    assert_eq!(
        input.push(&[0; 4098]),
        Err(MicrophoneError::PayloadTooLarge(4098))
    );
    assert_eq!(input.status(), before);
    let mut output = [0; 2];
    input.fill(&mut output);
    assert_eq!(output, [12, -34]);
}

#[test]
fn maximum_legal_ch5_packet_preserves_the_entire_speech_onset() {
    let input = MicrophoneInput::new();
    let source: Vec<i16> = (0..2048).collect();
    let report = input.push(&bytes(&source)).unwrap();
    assert_eq!(report.accepted_samples, 2048);
    assert_eq!(report.overwritten_samples, 0);
    assert_eq!(input.status().capacity_samples, MICROPHONE_CAPACITY_SAMPLES);
    assert_eq!(input.status().queued_samples, 2048);
    let mut output = [99; 2058];
    let report = input.fill(&mut output);
    assert_eq!(report.provided_samples, 2048);
    assert_eq!(report.silence_samples, 10);
    assert_eq!(&output[..2048], &source);
    assert_eq!(&output[2048..], &[0; 10]);
    assert_eq!(input.status().overwritten_samples, 0);
}

#[test]
fn overwriting_across_payloads_keeps_latest_samples_in_order() {
    let input = MicrophoneInput::new();
    let first: Vec<i16> = (0..1600).collect();
    let second: Vec<i16> = (1600..3200).collect();
    input.push(&bytes(&first)).unwrap();
    assert_eq!(
        input.push(&bytes(&second)).unwrap().overwritten_samples,
        640
    );
    let mut output = [0; 2560];
    input.fill(&mut output);
    assert_eq!(output.as_slice(), &(640..3200).collect::<Vec<i16>>());
}

#[test]
fn smallest_configured_input_holds_one_maximum_packet_without_prefill() {
    let input = MicrophoneInput::with_capacity_samples(2048);
    let source: Vec<i16> = (0..2048).collect();
    assert_eq!(input.push(&bytes(&source)).unwrap().overwritten_samples, 0);
    let mut first = [-1; 160];
    assert_eq!(input.fill(&mut first).provided_samples, 160);
    assert_eq!(&first, &source[..160]);
    assert_eq!(input.status().capacity_samples, 2048);
}

#[test]
fn clear_counts_discarded_samples_and_preserves_lifetime_counters() {
    let input = MicrophoneInput::default();
    input.push(&bytes(&[7; 640])).unwrap();
    input.fill(&mut [0; 80]);
    assert_eq!(input.clear(), 560);
    assert_eq!(input.clear(), 0);
    let status = input.status();
    assert_eq!(status.received_samples, 640);
    assert_eq!(status.provided_samples, 80);
    assert_eq!(status.cleared_samples, 560);
    assert_eq!(status.queued_samples, 0);
    assert_eq!(input.fill(&mut [9; 10]).silence_samples, 10);
    assert_eq!(input.push(&[]).unwrap(), MicrophonePushReport::default());
    input.push(&bytes(&[3, 4])).unwrap();
    assert_eq!(input.status().received_samples, 642);
    assert_eq!(input.status().cleared_samples, 560);
}

#[test]
fn concurrent_rx_and_recorder_account_for_every_received_sample() {
    let input = MicrophoneInput::new();
    let rx = input.clone();
    let recorder = input.clone();
    let barrier = Arc::new(Barrier::new(2));
    let rx_barrier = barrier.clone();
    let done = Arc::new(AtomicBool::new(false));
    let rx_done = done.clone();
    let producer = std::thread::spawn(move || {
        rx_barrier.wait();
        for start in (1..=8000).step_by(80) {
            let samples: Vec<i16> = (start..start + 80).collect();
            rx.push(&bytes(&samples)).unwrap();
        }
        rx_done.store(true, Ordering::Release);
    });
    barrier.wait();
    let mut received = Vec::new();
    while !done.load(Ordering::Acquire) || recorder.status().queued_samples != 0 {
        let mut output = [0; 128];
        let report = recorder.fill(&mut output);
        received.extend_from_slice(&output[..report.provided_samples]);
        std::thread::yield_now();
    }
    producer.join().unwrap();
    assert!(received.windows(2).all(|w| w[0] < w[1]));
    let status = input.status();
    assert_eq!(status.received_samples, 8000);
    assert_eq!(status.queued_samples, 0);
    assert_eq!(status.provided_samples, received.len() as u64);
    assert_eq!(
        status.received_samples,
        status.provided_samples + status.overwritten_samples
    );
}
