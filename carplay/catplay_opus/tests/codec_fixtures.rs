use catplay_opus::opus_decoder::{Decoder24k, DecoderScratch};

fn word(data: &[u8], position: &mut usize) -> u32 {
    let value = u32::from_le_bytes(data[*position..*position + 4].try_into().unwrap());
    *position += 4;
    value
}
#[test]
fn committed_silk_hybrid_celt_streams_match_expected_pcm() {
    let data: &[u8] = if catplay_opus::fixed::FAST_INT64 {
        include_bytes!("data/codec-fast64.bin")
    } else {
        include_bytes!("data/codec-split32.bin")
    };
    assert_eq!(&data[..8], b"OPUSC001");
    let mut position = 8;
    assert_eq!(word(data, &mut position), u32::from(catplay_opus::fixed::FAST_INT64));
    let mut decoder = Decoder24k::new();
    let mut scratch = DecoderScratch::new();
    let mut pcm = [0i16; 2880];
    let mut case = 0;
    let mut stream = 0;
    loop {
        let operation = word(data, &mut position);
        if operation == u32::MAX {
            break;
        }
        if operation == 0 {
            decoder.reset();
            stream += 1;
            continue;
        }
        let samples = word(data, &mut position) as usize;
        let length = word(data, &mut position) as usize;
        let range = word(data, &mut position);
        let packet = &data[position..position + length];
        position += length;
        let expected = &data[position..position + samples * 2];
        position += samples * 2;
        let actual = match operation {
            1 => decoder.decode(packet, &mut pcm[..samples], &mut scratch),
            2 => decoder.conceal(samples, &mut pcm[..samples], &mut scratch),
            3 => decoder.decode_fec(packet, samples, &mut pcm[..samples], &mut scratch),
            _ => panic!("invalid operation"),
        }
        .unwrap();
        assert_eq!(actual, samples);
        assert_eq!(decoder.final_range(), range, "case={case}");
        for (index, pair) in expected.as_chunks::<2>().0.iter().enumerate() {
            let value = i16::from_le_bytes([pair[0], pair[1]]);
            assert_eq!(
                pcm[index], value,
                "stream={stream} case={case} operation={operation} samples={samples} index={index}"
            );
        }
        case += 1;
    }
    assert_eq!(position, data.len());
    assert_eq!(stream, 5);
    assert_eq!(case, 100);
}
