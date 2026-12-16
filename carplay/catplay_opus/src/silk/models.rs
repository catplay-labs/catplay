// Immutable model descriptors; numeric tables remain in tables.rs.
use super::tables as raw;
use crate::range::StaticIcdf8;
macro_rules! models {
    ($($name:ident),* $(,)?) => {$(
        pub(super) const $name: StaticIcdf8 = {
            const LENGTHS: [u8; raw::$name.len()] = StaticIcdf8::lengths(&raw::$name);
            StaticIcdf8::new(&raw::$name, &LENGTHS)
        };
    )*
        #[cfg(test)]
        #[test]
        fn static_models_match_checked_prefixes_at_every_offset() {
            $(
                for offset in 0..raw::$name.len() {
                    let suffix = &raw::$name[offset..];
                    let length = suffix.iter().position(|&v| v == 0).unwrap() + 1;
                    let checked = crate::range::Icdf8::new(&suffix[..length], 8).unwrap();
                    assert_eq!($name.model(offset).values(), checked.values());
                }
            )*
        }
    };
}
models!(
    NLSF_CB1_ICDF_NB_MB,
    NLSF_CB2_ICDF_NB_MB,
    NLSF_CB1_ICDF_WB,
    NLSF_CB2_ICDF_WB,
    GAIN_ICDF,
    DELTA_GAIN_ICDF,
    LBRR_FLAGS_2_ICDF,
    LBRR_FLAGS_3_ICDF,
    LTPSCALE_ICDF,
    TYPE_OFFSET_VAD_ICDF,
    TYPE_OFFSET_NO_VAD_ICDF,
    NLSF_INTERPOLATION_FACTOR_ICDF,
    UNIFORM4_ICDF,
    UNIFORM6_ICDF,
    UNIFORM8_ICDF,
    NLSF_EXT_ICDF,
    PITCH_LAG_ICDF,
    PITCH_DELTA_ICDF,
    PITCH_CONTOUR_ICDF,
    PITCH_CONTOUR_NB_ICDF,
    PITCH_CONTOUR_10_MS_ICDF,
    PITCH_CONTOUR_10_MS_NB_ICDF,
    PULSES_PER_BLOCK_ICDF,
    RATE_LEVELS_ICDF,
    SHELL_CODE_TABLE0,
    SHELL_CODE_TABLE1,
    SHELL_CODE_TABLE2,
    SHELL_CODE_TABLE3,
    LTP_PER_INDEX_ICDF,
    LTP_GAIN_ICDF_0,
    LTP_GAIN_ICDF_1,
    LTP_GAIN_ICDF_2,
);
