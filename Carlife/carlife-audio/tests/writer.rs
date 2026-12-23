use lycarplay_carlife_audio::{DEFAULT_CH4_RATE, Packet, PcmError, PcmFormat, PcmReport, PcmWriter, Role};
use std::{
    io,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct Sink {
    packets: Vec<Packet>,
    block_control: bool,
}
type Output = Arc<Mutex<Sink>>;
fn drain(tx: &Output) -> Vec<Packet> {
    std::mem::take(&mut tx.lock().unwrap().packets)
}
fn writer_for(tx: Output, role: Role, format: PcmFormat, rate: u32) -> Result<PcmWriter, PcmError> {
    let limit = if role == Role::Media { 28 } else { 4 };
    PcmWriter::new(
        move |packet| {
            let mut sink = tx.lock().unwrap();
            match &packet {
                Packet::Data { .. }
                    if sink
                        .packets
                        .iter()
                        .filter(|p| matches!(p, Packet::Data { .. }))
                        .count()
                        >= limit =>
                {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                Packet::Format(_) | Packet::Ended { .. } if sink.block_control => return Err(io::ErrorKind::WouldBlock.into()),
                _ => {}
            }
            sink.packets.push(packet);
            Ok(())
        },
        role,
        format,
        rate,
    )
}
fn data(packet: &Packet) -> &[u8] {
    let Packet::Data { data, .. } = packet else {
        panic!("expected PCM")
    };
    data
}
fn timestamp(packet: &Packet) -> u32 {
    match packet {
        Packet::Data { timestamp_ms, .. } | Packet::Ended { timestamp_ms } => *timestamp_ms,
        Packet::Format(_) => panic!("expected timestamp"),
    }
}
fn format(packet: &Packet) -> PcmFormat {
    let Packet::Format(format) = packet else {
        panic!("expected format")
    };
    *format
}
fn pcm(message: &Packet) -> Vec<i16> {
    data(message)
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect()
}

fn accounting(report: PcmReport) {
    assert_eq!(
        report.output_samples + report.padded_samples,
        report.accepted_samples + report.dropped_samples + report.buffered_samples as u64
    );
}

#[test]
fn media_waits_for_exact_4096_byte_packet_and_preserves_little_endian_samples() {
    let tx = Output::default();
    let mut writer = writer_for(tx.clone(), Role::Media, PcmFormat::MEDIA, DEFAULT_CH4_RATE).unwrap();
    assert_eq!(writer.output_format(), PcmFormat::MEDIA);
    let init = drain(&tx).pop().unwrap();

    assert_eq!(format(&init), PcmFormat::MEDIA);

    let samples: Vec<_> = (0..2048).map(|n| (n * 31 - 32768) as i16).collect();
    let first = writer.push(&samples[..2047]).unwrap();
    assert_eq!(first.buffered_samples, 2046);
    assert_eq!(first.partial_input_samples, 1);
    assert!(drain(&tx).is_empty());
    let last = writer.push(&samples[2047..]).unwrap();
    assert_eq!(last.accepted_samples, 2048);
    assert_eq!(last.buffered_samples, 0);
    assert_eq!(last.partial_input_samples, 0);
    let packet = drain(&tx).pop().unwrap();

    assert_eq!(data(&packet).len(), 4096);
    assert_eq!(&data(&packet)[..2], &[0, 128]);
    assert_eq!(pcm(&packet), samples);
    writer.finish().unwrap();
    assert!(matches!(drain(&tx).as_slice(), [Packet::Ended { .. }]));
    accounting(writer.stats());
}

#[test]
fn arbitrary_media_chunks_are_continuous_and_tail_is_padded_before_stop() {
    let tx = Output::default();
    let mut writer = writer_for(tx.clone(), Role::Media, PcmFormat::MEDIA, DEFAULT_CH4_RATE).unwrap();
    let samples: Vec<_> = (0..2048 * 3 + 94)
        .map(|n| (n * 571 % 30000) as i16)
        .collect();
    for chunk in samples.chunks(137) {
        writer.push(chunk).unwrap();
        assert!(writer.stats().buffered_samples < 2048);
        assert!(writer.stats().partial_input_samples < 2);
        accounting(writer.stats());
    }
    let end = writer.finish().unwrap();
    assert_eq!(end.padded_samples, 2048 - 94);
    assert!(end.finished);
    let messages = drain(&tx);
    assert!(matches!(messages.first(), Some(Packet::Format(_))));
    assert!(matches!(messages.last(), Some(Packet::Ended { .. })));
    let data = &messages[1..messages.len() - 1];
    assert_eq!(data.len(), 4);
    assert_eq!(data.iter().map(timestamp).collect::<Vec<_>>(), [0, 21, 42, 64]);
    assert!(
        data.iter()
            .all(|m| matches!(m,Packet::Data{data,..} if data.len()==4096))
    );
    let output: Vec<_> = data.iter().flat_map(pcm).collect();
    assert_eq!(&output[..samples.len()], samples);
    assert!(output[samples.len()..].iter().all(|s| *s == 0));
    assert_eq!(timestamp(messages.last().unwrap()), 85);
    assert_eq!(writer.stats().input_samples, samples.len() as u64);
    accounting(writer.stats());
}

#[test]
fn voice_tail_and_stop_follow_twenty_ms_packets() {
    let tx = Output::default();
    let mut writer = writer_for(tx.clone(), Role::Voice, PcmFormat::MICROPHONE, DEFAULT_CH4_RATE).unwrap();
    assert_eq!(writer.output_format(), PcmFormat::MICROPHONE);
    let report = writer.push(&[1234; 321]).unwrap();
    assert_eq!(report.accepted_samples, 320);
    assert_eq!(report.buffered_samples, 1);
    let end = writer.finish().unwrap();
    assert_eq!(end.padded_samples, 319);
    assert_eq!(end.accepted_samples, 320);
    let messages = drain(&tx);
    assert!(matches!(
        messages.as_slice(),
        [Packet::Format(_), Packet::Data { .. }, Packet::Data { .. }, Packet::Ended { .. }]
    ));
    assert_eq!(format(&messages[0]), PcmFormat::MICROPHONE);
    assert_eq!(data(&messages[1]).len(), 640);
    assert_eq!(data(&messages[2]).len(), 640);
    assert_eq!(timestamp(&messages[2]), 20);
    assert_eq!(timestamp(&messages[3]), 40);
    let tail = pcm(&messages[2]);
    assert_eq!(tail[0], 1234);
    assert!(tail[1..].iter().all(|s| *s == 0));
    accounting(writer.stats());
}

#[test]
fn configured_voice_rate_resamples_before_packetization() {
    let tx = Output::default();
    let mut writer = writer_for(tx.clone(), Role::Voice, PcmFormat::MICROPHONE, 24000).unwrap();
    let report = writer.push(&[1000; 320]).unwrap();
    assert_eq!(report.output_samples, 480);
    assert_eq!(report.accepted_samples, 480);
    writer.finish().unwrap();
    let messages = drain(&tx);
    assert_eq!(format(&messages[0]).sample_rate, 24000);
    assert_eq!(data(&messages[1]).len(), 960);
    assert_eq!(timestamp(&messages[2]), 20);
    accounting(writer.stats());
}

#[test]
fn siri_twenty_four_khz_input_becomes_one_default_voice_packet_per_twenty_ms() {
    let tx = Output::default();
    let input = PcmFormat {
        sample_rate: 24000,
        ..PcmFormat::MICROPHONE
    };
    let mut writer = writer_for(tx.clone(), Role::Voice, input, DEFAULT_CH4_RATE).unwrap();
    for chunk in [1000; 480].chunks(37) {
        writer.push(chunk).unwrap();
    }
    assert_eq!(writer.stats().output_samples, 320);
    assert_eq!(writer.stats().accepted_packets, 1);
    assert_eq!(writer.finish().unwrap().padded_samples, 0);
    let messages = drain(&tx);
    assert_eq!(messages.len(), 3);
    assert_eq!(format(&messages[0]), PcmFormat::MICROPHONE);
    assert_eq!(data(&messages[1]).len(), 640);
    assert!(pcm(&messages[1])[32..].iter().all(|sample| *sample == 1000));
    assert_eq!(timestamp(&messages[2]), 20);
    accounting(writer.stats());
}

#[test]
fn queue_full_consumes_input_reports_losses_and_keeps_sample_clock() {
    let tx = Output::default();
    let mut writer = writer_for(tx.clone(), Role::Voice, PcmFormat::MICROPHONE, DEFAULT_CH4_RATE).unwrap();
    let error = writer.push(&[77; 320 * 5 + 17]).unwrap_err();
    assert!(error.full());
    let report = error.report();
    assert_eq!(report.input_samples, 1617);
    assert_eq!(report.accepted_samples, 1280);
    assert_eq!(report.dropped_samples, 320);
    assert_eq!(report.accepted_packets, 4);
    assert_eq!(report.dropped_packets, 1);
    assert_eq!(report.queue_full_events, 1);
    assert_eq!(report.buffered_samples, 17);
    assert_eq!(drain(&tx).len(), 5); // INIT, then exactly 80 ms of accepted PCM.
    writer.push(&[88; 303]).unwrap();
    writer.finish().unwrap();
    let after_gap = drain(&tx);
    assert!(matches!(after_gap[0], Packet::Data { .. }));
    assert_eq!(timestamp(&after_gap[0]), 100);
    assert!(matches!(after_gap[1], Packet::Ended { .. }));
    assert_eq!(timestamp(&after_gap[1]), 120);
    assert_eq!(writer.stats().dropped_samples, 320);
    accounting(writer.stats());
}

#[test]
fn media_overflow_matches_the_existing_twenty_eight_packet_limit() {
    let tx = Output::default();
    let mut writer = writer_for(tx.clone(), Role::Media, PcmFormat::MEDIA, DEFAULT_CH4_RATE).unwrap();
    let input = vec![1; 2048 * (28 + 3)];
    let error = writer.push(&input).unwrap_err();
    assert!(error.full());
    let report = error.report();
    assert_eq!(report.input_samples, input.len() as u64);
    assert_eq!(report.accepted_packets, 28);
    assert_eq!(report.accepted_samples, 28 * 2048);
    assert_eq!(report.dropped_packets, 3);
    assert_eq!(report.dropped_samples, 3 * 2048);
    assert_eq!(report.queue_full_events, 3);
    assert_eq!(
        tx.lock()
            .unwrap()
            .packets
            .iter()
            .skip(1)
            .map(|p| data(p).len())
            .sum::<usize>(),
        28 * 4096
    );
    writer.finish().unwrap(); // STOP uses a reserved control credit.
    let messages = drain(&tx);
    assert_eq!(messages.len(), 30);
    assert!(matches!(messages.last(), Some(Packet::Ended { .. })));
    accounting(writer.stats());
}

#[test]
fn finish_retains_full_tail_until_retry_and_never_sends_stop_first() {
    let tx = Output::default();
    let mut writer = writer_for(tx.clone(), Role::Voice, PcmFormat::MICROPHONE, DEFAULT_CH4_RATE).unwrap();
    writer.push(&[9; 1280 + 13]).unwrap();
    let error = writer.finish().unwrap_err();
    assert!(error.full());
    let report = error.report();
    assert_eq!(report.padded_samples, 307);
    assert_eq!(report.accepted_samples, 0);
    assert_eq!(report.dropped_samples, 0);
    assert_eq!(report.buffered_samples, 320);
    assert!(!report.finished);
    assert!(matches!(writer.push(&[1]), Err(PcmError::Closed)));
    let initial = drain(&tx);
    assert_eq!(initial.len(), 5);
    assert!(initial.iter().all(|m| !matches!(m, Packet::Ended { .. })));

    let retry = writer.finish().unwrap();
    assert_eq!(retry.accepted_samples, 320);
    assert_eq!(retry.padded_samples, 0);
    assert!(retry.finished);
    let tail_and_stop = drain(&tx);
    assert!(matches!(tail_and_stop.as_slice(), [Packet::Data { .. }, Packet::Ended { .. }]));
    assert_eq!(timestamp(&tail_and_stop[0]), 80);
    assert_eq!(timestamp(&tail_and_stop[1]), 100);
    let tail = pcm(&tail_and_stop[0]);
    assert_eq!(&tail[..13], &[9; 13]);
    assert!(tail[13..].iter().all(|s| *s == 0));
    assert_eq!(writer.stats().queue_full_events, 1);
    assert_eq!(writer.finish().unwrap().accepted_samples, 0);
    assert!(drain(&tx).is_empty());
    accounting(writer.stats());
}

#[test]
fn stop_queue_full_retry_does_not_duplicate_tail_or_padding() {
    let tx = Output::default();
    let mut writer = writer_for(tx.clone(), Role::Voice, PcmFormat::MICROPHONE, DEFAULT_CH4_RATE).unwrap();
    tx.lock().unwrap().block_control = true;
    writer.push(&[12]).unwrap();
    let error = writer.finish().unwrap_err();
    assert!(error.full());
    assert_eq!(error.report().accepted_samples, 320);
    assert_eq!(error.report().padded_samples, 319);
    assert_eq!(error.report().buffered_samples, 0);
    assert_eq!(
        drain(&tx)
            .iter()
            .filter(|m| matches!(m, Packet::Data { .. }))
            .count(),
        1
    );
    tx.lock().unwrap().block_control = false;
    let retry = writer.finish().unwrap();
    assert_eq!(retry.accepted_samples, 0);
    assert_eq!(retry.padded_samples, 0);
    assert!(matches!(drain(&tx).as_slice(), [Packet::Ended { .. }]));
    accounting(writer.stats());
}

#[test]
fn full_init_is_returned_without_a_partially_created_stream() {
    let tx = Output::default();
    tx.lock().unwrap().block_control = true;
    let error = writer_for(tx.clone(), Role::Voice, PcmFormat::MICROPHONE, DEFAULT_CH4_RATE)
        .err()
        .unwrap();
    assert!(error.full());
    assert_eq!(error.report().input_samples, 0);
    assert_eq!(error.report().queue_full_events, 1);
    assert!(drain(&tx).is_empty());
}

#[test]
fn format_rejection_is_propagated_before_any_pcm() {
    let error = PcmWriter::new(
        |packet| {
            assert!(matches!(packet, Packet::Format(_)));
            Err(io::ErrorKind::InvalidData.into())
        },
        Role::Voice,
        PcmFormat::MICROPHONE,
        24000,
    )
    .err()
    .unwrap();
    assert!(matches!(error,PcmError::Queue{source,..} if source.kind()==io::ErrorKind::InvalidData));
}

#[test]
fn incomplete_stereo_frame_can_be_completed_after_finish_validation_error() {
    let tx = Output::default();
    let mut writer = writer_for(tx.clone(), Role::Media, PcmFormat::MEDIA, DEFAULT_CH4_RATE).unwrap();
    writer.push(&[7]).unwrap();
    assert!(matches!(
        writer.finish(),
        Err(PcmError::IncompleteInputFrame { samples: 1, channels: 2 })
    ));
    writer.push(&[9]).unwrap();
    writer.finish().unwrap();
    let messages = drain(&tx);
    let samples = pcm(&messages[1]);
    assert_eq!(&samples[..2], &[7, 9]);
    assert!(samples[2..].iter().all(|s| *s == 0));
    assert_eq!(writer.stats().input_samples, 2);
    accounting(writer.stats());
}

#[test]
fn empty_stream_finish_is_idempotent_and_configuration_errors_queue_nothing() {
    let tx = Output::default();
    for input in [
        PcmFormat {
            sample_rate: 22050,
            ..PcmFormat::MEDIA
        },
        PcmFormat {
            channels: 3,
            ..PcmFormat::MEDIA
        },
        PcmFormat {
            sample_bits: 32,
            ..PcmFormat::MEDIA
        },
    ] {
        assert!(matches!(
            writer_for(tx.clone(), Role::Media, input, DEFAULT_CH4_RATE),
            Err(PcmError::UnsupportedFormat(_))
        ));
    }
    assert!(writer_for(tx.clone(), Role::Voice, PcmFormat::MICROPHONE, 12000).is_err());
    assert!(drain(&tx).is_empty());
    let mut writer = writer_for(tx.clone(), Role::Media, PcmFormat::MEDIA, DEFAULT_CH4_RATE).unwrap();
    assert_eq!(writer.push(&[]).unwrap(), PcmReport::default());
    assert!(writer.finish().unwrap().finished);
    assert!(writer.finish().unwrap().finished);
    assert!(matches!(writer.push(&[]), Err(PcmError::Closed)));
    assert!(matches!(drain(&tx).as_slice(), [Packet::Format(_), Packet::Ended { .. }]));
    accounting(writer.stats());
}

#[test]
fn vr_resamples_stereo_to_fixed_16khz_mono_and_pads_a_twenty_ms_tail() {
    let tx = Output::default();
    let mut writer = writer_for(tx.clone(), Role::Vr, PcmFormat::MEDIA, 24_000).unwrap();
    let output = PcmFormat {
        sample_rate: 16_000,
        channels: 1,
        sample_bits: 16,
    };
    assert_eq!(writer.output_format(), output);
    // 30 ms at 48 kHz, split mid-frame. The downmix settles to -1000.
    let samples = [1000, -3000].repeat(1440);
    for chunk in samples.chunks(137) {
        writer.push(chunk).unwrap();
    }
    assert_eq!(writer.stats().output_samples, 480);
    assert_eq!(writer.stats().accepted_packets, 1);
    assert_eq!(writer.stats().buffered_samples, 160);
    assert_eq!(writer.finish().unwrap().padded_samples, 160);
    accounting(writer.stats());

    let messages = drain(&tx);
    assert!(matches!(
        messages.as_slice(),
        [
            Packet::Format(_),
            Packet::Data { timestamp_ms: 0, .. },
            Packet::Data { timestamp_ms: 20, .. },
            Packet::Ended { timestamp_ms: 40 }
        ]
    ));
    assert_eq!(format(&messages[0]), output);
    assert_eq!(data(&messages[1]).len(), 640);
    assert_eq!(data(&messages[2]).len(), 640);
    assert!(pcm(&messages[1])[16..].iter().all(|s| *s == -1000));
    let tail = pcm(&messages[2]);
    assert_eq!(&tail[..160], &[-1000; 160]);
    assert_eq!(&tail[160..], &[0; 160]);
}

#[test]
fn navi_flushes_resampled_chunks_up_to_10240_bytes_with_continuous_pts_and_no_tail_padding() {
    let tx = Output::default();
    let sink = tx.clone();
    let mut writer = PcmWriter::new(
        move |p| {
            sink.lock().unwrap().packets.push(p);
            Ok(())
        },
        Role::Navi,
        PcmFormat::MICROPHONE,
        DEFAULT_CH4_RATE,
    )
    .unwrap();
    let first: Vec<i16> = (0..100).map(|i| i + 1).collect();
    let r1 = writer.push(&first).unwrap();
    assert_eq!(r1.accepted_samples, 100);
    assert_eq!(r1.buffered_samples, 0);
    assert_eq!(r1.accepted_packets, 1);

    let second: Vec<i16> = (100..421).map(|i| i + 1).collect();
    let r2 = writer.push(&second).unwrap();
    assert_eq!(r2.accepted_samples, 321);
    assert_eq!(r2.buffered_samples, 0);

    // 100 ms (3200 B) stays a single packet because only >10240 B chunks split.
    let third: Vec<i16> = (421..2021).map(|i| i + 1).collect();
    let r3 = writer.push(&third).unwrap();
    assert_eq!(r3.accepted_samples, 1600);
    assert_eq!(r3.accepted_packets, 1);
    assert_eq!(r3.buffered_samples, 0);

    // 6000 samples (12000 B) exceeds 10240 B and splits into 10240 B + 1760 B.
    let fourth: Vec<i16> = (2021..8021).map(|i| (i % 30000) as i16 + 1).collect();
    let r4 = writer.push(&fourth).unwrap();
    assert_eq!(r4.accepted_samples, 6000);
    assert_eq!(r4.accepted_packets, 2);
    assert_eq!(r4.buffered_samples, 0);

    let end = writer.finish().unwrap();
    assert_eq!(end.padded_samples, 0);
    assert_eq!(end.accepted_packets, 0);
    accounting(writer.stats());

    let messages = drain(&tx);
    assert_eq!(messages.len(), 7);
    assert_eq!(format(&messages[0]), PcmFormat::MICROPHONE);
    assert_eq!(messages[1..].iter().map(timestamp).collect::<Vec<_>>(), [0, 6, 26, 126, 446, 501]);
    assert_eq!(
        messages[1..6]
            .iter()
            .map(|m| data(m).len())
            .collect::<Vec<_>>(),
        [200, 642, 3200, 10240, 1760]
    );
    let combined: Vec<i16> = messages[1..6].iter().flat_map(pcm).collect();
    let expected: Vec<i16> = [first, second, third, fourth].concat();
    assert_eq!(combined, expected);
}

#[test]
fn navi_preserves_resampled_pcm_across_variable_chunks() {
    let input_24k = PcmFormat {
        sample_rate: 24_000,
        channels: 1,
        sample_bits: 16,
    };
    let tx_24 = Output::default();
    let sink_24 = tx_24.clone();
    let mut navi_24 = PcmWriter::new(
        move |p| {
            sink_24.lock().unwrap().packets.push(p);
            Ok(())
        },
        Role::Navi,
        input_24k,
        DEFAULT_CH4_RATE,
    )
    .unwrap();
    let src: Vec<i16> = (0..10_000).map(|i| ((i * 193) % 20000) as i16).collect();
    let mut ref_resampler = lycarplay_carlife_audio::Resampler::new(input_24k, PcmFormat::MICROPHONE).unwrap();
    let mut expected_resampled = Vec::new();
    ref_resampler
        .process_into(&src, &mut expected_resampled)
        .unwrap();
    for chunk in [&src[..150], &src[150..525], &src[525..]] {
        navi_24.push(chunk).unwrap();
        assert_eq!(navi_24.stats().buffered_samples, 0);
    }
    assert_eq!(navi_24.finish().unwrap().padded_samples, 0);
    accounting(navi_24.stats());
    let msgs_24 = drain(&tx_24);
    let pcm_24: Vec<i16> = msgs_24[1..msgs_24.len() - 1].iter().flat_map(pcm).collect();
    assert_eq!(pcm_24, expected_resampled);
    assert!(
        msgs_24[1..msgs_24.len() - 1]
            .iter()
            .all(|m| data(m).len() <= 10_240)
    );
}

#[test]
fn navi_uses_the_same_byte_limit_at_48_khz() {
    let fmt_48k = PcmFormat {
        sample_rate: 48_000,
        channels: 1,
        sample_bits: 16,
    };
    let tx_48 = Output::default();
    let mut navi_48 = writer_for(tx_48.clone(), Role::Navi, fmt_48k, 48_000).unwrap();
    assert_eq!(navi_48.output_format(), fmt_48k);
    let samples_48: Vec<i16> = (0..6000).map(|i| (i % 1000) as i16).collect();
    navi_48.push(&samples_48).unwrap();
    assert_eq!(navi_48.finish().unwrap().padded_samples, 0);
    accounting(navi_48.stats());
    let msgs_48 = drain(&tx_48);
    assert_eq!(data(&msgs_48[1]).len(), 10_240);
    assert_eq!(timestamp(&msgs_48[1]), 0);
    assert_eq!(data(&msgs_48[2]).len(), 1760);
    assert_eq!(timestamp(&msgs_48[2]), 106);
    assert_eq!(timestamp(&msgs_48[3]), 125);
}

#[test]
fn navi_rejected_short_packet_advances_pts_without_replaying_samples() {
    let tx = Output::default();
    let mut writer = writer_for(tx.clone(), Role::Navi, PcmFormat::MICROPHONE, DEFAULT_CH4_RATE).unwrap();
    for _ in 0..4 {
        writer.push(&[1; 160]).unwrap();
    }
    let error = writer.push(&[2; 80]).unwrap_err();
    assert!(error.full());
    let report = error.report();
    assert_eq!(report.dropped_samples, 80);
    assert_eq!(report.dropped_packets, 1);
    assert_eq!(report.buffered_samples, 0);
    assert_eq!(drain(&tx).len(), 5);
    writer.push(&[3; 5120]).unwrap();
    writer.finish().unwrap();
    let messages = drain(&tx);
    assert_eq!(messages.len(), 2);
    assert_eq!(timestamp(&messages[0]), 45);
    assert_eq!(pcm(&messages[0]), vec![3; 5120]);
    assert!(matches!(messages[1], Packet::Ended { timestamp_ms: 365 }));
    accounting(writer.stats());
}
