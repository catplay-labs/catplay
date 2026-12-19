// Widths used in both SPS and IDR slice syntax.
const FRAME_NUM_BITS: u32 = 12;
const POC_LSB_BITS: u32 = 13;
const INITIAL_QP: i16 = 26;
const DECODED_FRAMES: u32 = 4;

// Fixed CarPlay PPS: CABAC, QP 26, zero chroma offsets, deblocking control,
// transform_8x8_mode allowed, and no custom scaling lists.
const PPS_RBSP: &[u8] = &[0xee, 0x3c, 0xb0];

// ITU-T H.264 Table A-1, cross-checked against x264 common/tables.c.
// level_idc, MaxMBPS, MaxFS, MaxDpbMbs. Levels 1b, 2.0 and 4.1 repeat
// these three limits from the preceding level.
const LEVEL_LIMITS: &[(u8, u64, u64, u64)] = &[
    (10, 1_485, 99, 396),
    (11, 3_000, 396, 900),
    (12, 6_000, 396, 2_376),
    (13, 11_880, 396, 2_376),
    (21, 19_800, 792, 4_752),
    (22, 20_250, 1_620, 8_100),
    (30, 40_500, 1_620, 8_100),
    (31, 108_000, 3_600, 18_000),
    (32, 216_000, 5_120, 20_480),
    (40, 245_760, 8_192, 32_768),
    (42, 522_240, 8_704, 34_816),
    (50, 589_824, 22_080, 110_400),
    (51, 983_040, 36_864, 184_320),
    (52, 2_073_600, 36_864, 184_320),
    (60, 4_177_920, 139_264, 696_320),
    (61, 8_355_840, 139_264, 696_320),
    (62, 16_711_680, 139_264, 696_320),
];

fn automatic_level(mb_width: usize, mb_height: usize, fps: u32) -> Option<u8> {
    let (mb_width, mb_height) = (mb_width as u64, mb_height as u64);
    // Saturation places unrepresentable geometry above every legal level.
    let frame_size = mb_width.saturating_mul(mb_height);
    let mb_rate = frame_size.saturating_mul(u64::from(fps));
    let dpb_size = frame_size.saturating_mul(u64::from(DECODED_FRAMES));
    let largest_side_squared = mb_width.max(mb_height).saturating_pow(2);

    LEVEL_LIMITS
        .iter()
        .find(|&&(idc, max_mbps, max_fs, max_dpb_mbs)| {
            // Annex A.3 caps the cadence of progressive pictures independently
            // of MaxMBPS. The longer axis stands in for checking both axes.
            let max_fps = if idc >= 60 { 300 } else { 172 };
            fps <= max_fps && mb_rate <= max_mbps && frame_size <= max_fs && dpb_size <= max_dpb_mbs && largest_side_squared <= 8 * max_fs
        })
        .map(|&(idc, _, _, _)| idc)
}

pub(super) fn parameter_sets(width: usize, height: usize, fps: u32) -> Result<Vec<u8>, &'static str> {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 || fps == 0 {
        return Err("CarPlay H.264 requires positive even dimensions and a positive frame rate");
    }

    let mb_width = width.div_ceil(16);
    let mb_height = height.div_ceil(16);
    // Preserve the established Apple level codes for known configurations.
    let level = match (width, height, fps) {
        (800, 480, 30 | 60) | (960, 540, 30) | (1200 | 1280, 720, 30) => 31,
        (960, 540, 60) | (1280, 720, 60) => 32,
        (1920, 720, 30) => 40,
        (1920, 720, 60) => 42,
        _ => automatic_level(mb_width, mb_height, fps).ok_or("CarPlay H.264 resolution or frame rate exceeds supported level limits")?,
    };

    let crop_right = (mb_width * 16 - width) / 2;
    let crop_bottom = (mb_height * 16 - height) / 2;

    let mut sps = BitWriter::default();
    sps.bits(100, 8); // profile_idc: High
    sps.bits(0, 8); // constraints and reserved bits
    sps.bits(u64::from(level), 8);
    sps.ue(0); // seq_parameter_set_id
    sps.ue(1); // chroma_format_idc: 4:2:0
    sps.ue(0); // bit_depth_luma_minus8
    sps.ue(0); // bit_depth_chroma_minus8
    sps.bit(false); // qpprime_y_zero_transform_bypass_flag
    sps.bit(false); // seq_scaling_matrix_present_flag
    sps.ue(FRAME_NUM_BITS - 4); // log2_max_frame_num_minus4
    sps.ue(0); // pic_order_cnt_type
    sps.ue(POC_LSB_BITS - 4); // log2_max_pic_order_cnt_lsb_minus4
    sps.ue(DECODED_FRAMES); // max_num_ref_frames
    sps.bit(false); // gaps_in_frame_num_value_allowed_flag
    sps.ue(mb_width as u32 - 1);
    sps.ue(mb_height as u32 - 1);
    sps.bit(true); // frame_mbs_only_flag
    sps.bit(true); // direct_8x8_inference_flag
    let has_crop = crop_right != 0 || crop_bottom != 0;
    sps.bit(has_crop);
    if has_crop {
        // Crop offsets are in two-pixel units for progressive 4:2:0.
        sps.ue(0); // frame_crop_left_offset
        sps.ue(crop_right as u32);
        sps.ue(0); // frame_crop_top_offset
        sps.ue(crop_bottom as u32);
    }
    sps.bit(true); // vui_parameters_present_flag
    write_vui(&mut sps);
    sps.bit(true); // rbsp_stop_one_bit
    sps.align(false);

    let mut nals = annexb_nal(0x27, &sps.data);
    nals.extend(annexb_nal(0x28, PPS_RBSP));
    Ok(nals)
}

fn write_vui(sps: &mut BitWriter) {
    sps.bit(false); // aspect_ratio_info_present_flag
    sps.bit(false); // overscan_info_present_flag
    sps.bit(true); // video_signal_type_present_flag
    sps.bits(5, 3); // video_format: unspecified
    sps.bit(true); // video_full_range_flag
    sps.bit(true); // colour_description_present_flag
    sps.bits(1, 8); // colour_primaries: BT.709
    sps.bits(13, 8); // transfer_characteristics: sRGB
    sps.bits(6, 8); // matrix_coefficients: SMPTE 170M
    sps.bit(false); // chroma_loc_info_present_flag
    sps.bit(false); // timing_info_present_flag
    sps.bit(false); // nal_hrd_parameters_present_flag
    sps.bit(false); // vcl_hrd_parameters_present_flag
    sps.bit(false); // pic_struct_present_flag
    sps.bit(true); // bitstream_restriction_flag
    sps.bit(true); // motion_vectors_over_pic_boundaries_flag
    sps.ue(2); // max_bytes_per_pic_denom
    sps.ue(1); // max_bits_per_mb_denom
    sps.ue(16); // log2_max_mv_length_horizontal
    sps.ue(16); // log2_max_mv_length_vertical
    sps.ue(0); // max_num_reorder_frames
    sps.ue(DECODED_FRAMES); // max_dec_frame_buffering
}

/// Returns a byte-aligned RBSP prefix to be followed by the CABAC payload.
pub(super) fn idr_header(qp: u8, idr_pic_id: u32) -> Vec<u8> {
    let mut slice = BitWriter::default();
    slice.ue(0); // first_mb_in_slice
    slice.ue(7); // slice_type: I for all slices in this picture
    slice.ue(0); // pic_parameter_set_id
    slice.bits(0, FRAME_NUM_BITS);
    slice.ue(idr_pic_id);
    slice.bits(0, POC_LSB_BITS);
    slice.bit(false); // no_output_of_prior_pics_flag
    slice.bit(false); // long_term_reference_flag
    slice.se(i16::from(qp) - INITIAL_QP);
    slice.ue(1); // disable_deblocking_filter_idc
    slice.align(true); // cabac_alignment_one_bit
    slice.data
}

pub(super) fn annexb_nal(header: u8, rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + 5);
    out.extend_from_slice(&[0, 0, 0, 1, header]);
    let mut zeroes = 0;
    for &byte in rbsp {
        if zeroes == 2 && byte <= 3 {
            out.push(3);
            zeroes = 0;
        }
        out.push(byte);
        zeroes = if byte == 0 { zeroes + 1 } else { 0 };
    }
    out
}

#[derive(Default)]
struct BitWriter {
    data: Vec<u8>,
    bits_in_byte: u8,
}

impl BitWriter {
    fn bit(&mut self, bit: bool) {
        if self.bits_in_byte == 0 {
            self.data.push(0);
        }
        if bit {
            *self.data.last_mut().unwrap() |= 1 << (7 - self.bits_in_byte);
        }
        self.bits_in_byte = (self.bits_in_byte + 1) % 8;
    }

    fn bits(&mut self, value: u64, count: u32) {
        for shift in (0..count).rev() {
            self.bit((value >> shift) & 1 != 0);
        }
    }

    fn ue(&mut self, value: u32) {
        let code = u64::from(value) + 1;
        let width = u64::BITS - code.leading_zeros();
        self.bits(0, width - 1);
        self.bits(code, width);
    }

    fn se(&mut self, value: i16) {
        let doubled = u32::from(value.unsigned_abs()) * 2;
        self.ue(doubled - u32::from(value > 0));
    }

    fn align(&mut self, bit: bool) {
        while self.bits_in_byte != 0 {
            self.bit(bit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{annexb_nal, idr_header, parameter_sets};

    const APPLE_PPS: &[u8] = &[0, 0, 0, 1, 0x28, 0xee, 0x3c, 0xb0];

    #[test]
    fn parameter_sets_match_original_apple_nals() {
        // Original CarPlay fixtures in carplay_helpers/tests.rs and the 1200x720 capture.
        let cases: &[(usize, usize, u32, &[u8])] = &[
            (
                800,
                480,
                30,
                &[
                    0, 0, 0, 1, 0x27, 0x64, 0x00, 0x1f, 0xac, 0x13, 0x14, 0x50, 0x32, 0x0f, 0x69, 0xb8, 0x08, 0x68, 0x30, 0x36, 0x82, 0x21,
                    0x19, 0x60,
                ],
            ),
            (
                800,
                480,
                60,
                &[
                    0, 0, 0, 1, 0x27, 0x64, 0x00, 0x1f, 0xac, 0x13, 0x14, 0x50, 0x32, 0x0f, 0x69, 0xb8, 0x08, 0x68, 0x30, 0x36, 0x82, 0x21,
                    0x19, 0x60,
                ],
            ),
            (
                960,
                540,
                30,
                &[
                    0, 0, 0, 1, 0x27, 0x64, 0x00, 0x1f, 0xac, 0x13, 0x14, 0x50, 0x3c, 0x04, 0x5f, 0xb9, 0xb8, 0x08, 0x68, 0x30, 0x36, 0x82,
                    0x21, 0x19, 0x60,
                ],
            ),
            (
                960,
                540,
                60,
                &[
                    0, 0, 0, 1, 0x27, 0x64, 0x00, 0x20, 0xac, 0x13, 0x14, 0x50, 0x3c, 0x04, 0x5f, 0xb9, 0xb8, 0x08, 0x68, 0x30, 0x36, 0x82,
                    0x21, 0x19, 0x60,
                ],
            ),
            (
                1200,
                720,
                30,
                &[
                    0, 0, 0, 1, 0x27, 0x64, 0x00, 0x1f, 0xac, 0x13, 0x14, 0x50, 0x12, 0xc1, 0x6e, 0x9b, 0x80, 0x86, 0x83, 0x03, 0x68, 0x22,
                    0x11, 0x96,
                ],
            ),
            (
                1920,
                720,
                30,
                &[
                    0, 0, 0, 1, 0x27, 0x64, 0x00, 0x28, 0xac, 0x13, 0x14, 0x50, 0x1e, 0x01, 0x6e, 0x9b, 0x80, 0x86, 0x83, 0x03, 0x68, 0x22,
                    0x11, 0x96,
                ],
            ),
            (
                1920,
                720,
                60,
                &[
                    0, 0, 0, 1, 0x27, 0x64, 0x00, 0x2a, 0xac, 0x13, 0x14, 0x50, 0x1e, 0x01, 0x6e, 0x9b, 0x80, 0x86, 0x83, 0x03, 0x68, 0x22,
                    0x11, 0x96,
                ],
            ),
        ];

        for &(width, height, fps, sps) in cases {
            let expected = [sps, APPLE_PPS].concat();
            assert_eq!(parameter_sets(width, height, fps).unwrap(), expected, "{width}x{height}@{fps}");
        }
    }

    #[test]
    fn parameter_sets_use_configured_level_and_dimensions_for_720p() {
        // The 1200x720 SPS has a 13-bit width code of 75 at bit 53 (RBSP).
        // Substituting 80 (1280/16) at that position occupies the same 13 bits.
        let mut sps = [
            0, 0, 0, 1, 0x27, 0x64, 0x00, 0x1f, 0xac, 0x13, 0x14, 0x50, 0x14, 0x01, 0x6e, 0x9b, 0x80, 0x86, 0x83, 0x03, 0x68, 0x22, 0x11,
            0x96,
        ];
        for (fps, level) in [(30, 31), (60, 32)] {
            sps[7] = level;
            assert_eq!(parameter_sets(1280, 720, fps).unwrap(), [&sps[..], APPLE_PPS].concat());
        }
    }

    #[test]
    fn parameter_sets_select_levels_for_untabled_modes() {
        for (width, height, fps, level) in [
            (800, 480, 25, 30),
            (1280, 720, 25, 31),
            (1200, 720, 60, 32),
            (1024, 600, 60, 32),
            (1366, 768, 30, 32),
        ] {
            assert_level(width, height, fps, level);
        }
    }

    #[test]
    fn automatic_level_respects_padded_frame_size() {
        // Level 1.2 and 1.3 can store a frame of at most 396 MBs.
        assert_level(352, 288, 1, 12);
        assert_level(354, 288, 1, 21);
    }

    #[test]
    fn automatic_level_respects_macroblocks_per_second() {
        // 675 MBs at 30 fps exactly reach Level 2.2's 20,250 MB/s limit.
        assert_level(400, 432, 30, 22);
        assert_level(400, 432, 31, 30);
        // 139,264 MBs at 120 fps exactly reach Level 6.2's 16,711,680 MB/s limit.
        assert_level(8192, 4352, 120, 62);
        assert!(parameter_sets(8192, 4352, 121).is_err());
    }

    #[test]
    fn automatic_level_respects_progressive_frame_rate() {
        assert_level(16, 16, 172, 10);
        assert_level(16, 16, 173, 60);
        assert_level(16, 16, 300, 60);
        assert!(parameter_sets(16, 16, 301).is_err());
    }

    #[test]
    fn automatic_level_respects_four_declared_dpb_frames() {
        // Level 1.1's DPB holds 900 MBs, enough for four frames of 225 MBs.
        assert_level(240, 240, 1, 11);
        assert_level(242, 240, 1, 12);
    }

    #[test]
    fn automatic_level_respects_each_padded_dimension() {
        // Level 1.0 permits up to 28 MBs per axis even if frame size fits.
        for (width, height) in [(448, 16), (16, 448)] {
            assert_level(width, height, 1, 10);
        }
        for (width, height) in [(450, 16), (16, 450)] {
            assert_level(width, height, 1, 11);
        }
        // Even Level 6.2 permits at most 1055 MBs on either axis.
        assert_level(16880, 2, 1, 60);
        assert!(parameter_sets(16882, 2, 1).is_err());
        assert!(parameter_sets(2, 16882, 1).is_err());
    }

    #[test]
    fn parameter_sets_reject_invalid_geometry_or_rate() {
        for (width, height, fps) in [
            (0, 480, 30),
            (800, 0, 30),
            (800, 480, 0),
            (801, 480, 30),
            (800, 481, 30),
            (usize::MAX - 1, 2, 30),
            (usize::MAX - 1, usize::MAX - 1, u32::MAX),
        ] {
            assert!(parameter_sets(width, height, fps).is_err(), "{width}x{height}@{fps}");
        }
    }

    fn assert_level(width: usize, height: usize, fps: u32, expected: u8) {
        let parameters = parameter_sets(width, height, fps).unwrap_or_else(|error| panic!("{width}x{height}@{fps}: {error}"));
        assert_eq!(parameters[7], expected, "{width}x{height}@{fps}");
    }

    #[test]
    fn idr_header_matches_existing_carplay_slice_at_qp23() {
        // First six RBSP bytes of the IDR in the 1200x720 current.h264 capture.
        assert_eq!(idr_header(23, 0), [0x88, 0x80, 0x04, 0x00, 0x01, 0xd7]);
    }

    #[test]
    fn idr_header_signals_picture_id_and_qp_with_cabac_alignment() {
        for (qp, id) in [(0, 1), (23, 2), (26, 3), (51, 65_535)] {
            let header = idr_header(qp, id);
            let mut reader = HeaderReader { data: &header, pos: 0 };
            assert_eq!(reader.ue(), 0, "first_mb_in_slice");
            assert_eq!(reader.ue(), 7, "slice_type");
            assert_eq!(reader.ue(), 0, "pic_parameter_set_id");
            assert_eq!(reader.bits(12), 0, "frame_num");
            assert_eq!(reader.ue(), id, "idr_pic_id");
            assert_eq!(reader.bits(13), 0, "pic_order_cnt_lsb");
            assert_eq!(reader.bits(1), 0, "no_output_of_prior_pics_flag");
            assert_eq!(reader.bits(1), 0, "long_term_reference_flag");
            let code = reader.ue() as i32;
            let qp_delta = if code % 2 == 0 { -code / 2 } else { (code + 1) / 2 };
            assert_eq!(qp_delta, i32::from(qp) - 26, "slice_qp_delta");
            assert_eq!(reader.ue(), 1, "disable_deblocking_filter_idc");
            while reader.pos % 8 != 0 {
                assert_eq!(reader.bits(1), 1, "cabac_alignment_one_bit");
            }
            assert_eq!(reader.pos / 8, header.len());
        }
    }

    struct HeaderReader<'a> {
        data: &'a [u8],
        pos: usize,
    }

    impl HeaderReader<'_> {
        fn bits(&mut self, count: usize) -> u32 {
            let mut value = 0;
            for _ in 0..count {
                let bit = self.data[self.pos / 8] >> (7 - self.pos % 8) & 1;
                self.pos += 1;
                value = (value << 1) | u32::from(bit);
            }
            value
        }

        fn ue(&mut self) -> u32 {
            let mut zeroes = 0;
            while self.bits(1) == 0 {
                zeroes += 1;
            }
            (1 << zeroes) - 1 + self.bits(zeroes)
        }
    }

    #[test]
    fn annexb_nal_inserts_emulation_prevention_after_zero_pairs() {
        let rbsp = [0, 0, 0, 0, 0, 1, 0, 0, 2, 0, 0, 3, 0, 0, 4];
        assert_eq!(
            annexb_nal(0x25, &rbsp),
            [0, 0, 0, 1, 0x25, 0, 0, 3, 0, 0, 3, 0, 1, 0, 0, 3, 2, 0, 0, 3, 3, 0, 0, 4]
        );
    }
}
