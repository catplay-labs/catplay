// SILK packet loss concealment and comfort noise.
use super::{
    decoder::{Control, Decoder},
    math::*,
    nlsf,
};

#[derive(Clone)]
pub(crate) struct Plc {
    pitch_q8: i32,
    ltp_q14: [i16; 5],
    previous_lpc: [i16; 16],
    last_lost: bool,
    seed: i32,
    pub random_scale_q14: i16,
    concealed_energy: i32,
    concealed_shift: u32,
    previous_ltp_scale: i16,
    pub previous_gain_q16: [i32; 2],
    fs_khz: usize,
    subframes: usize,
    subframe_length: usize,
}
impl Plc {
    pub const fn new() -> Self {
        Self {
            pitch_q8: 0,
            ltp_q14: [0; 5],
            previous_lpc: [0; 16],
            last_lost: false,
            seed: 0,
            random_scale_q14: 0,
            concealed_energy: 0,
            concealed_shift: 0,
            previous_ltp_scale: 0,
            previous_gain_q16: [65536; 2],
            fs_khz: 0,
            subframes: 2,
            subframe_length: 20,
        }
    }
    fn configure(&mut self, fs: usize, length: usize) {
        if self.fs_khz != fs {
            self.pitch_q8 = (length as i32) << 7;
            self.previous_gain_q16 = [65536; 2];
            self.subframe_length = 20;
            self.subframes = 2;
            self.fs_khz = fs;
        }
    }
}
#[derive(Clone)]
pub(crate) struct Cng {
    excitation: [i32; 320],
    nlsf: [i16; 16],
    synthesis: [i32; 16],
    gain_q16: i32,
    seed: i32,
    fs_khz: usize,
}
impl Cng {
    pub const fn new() -> Self {
        Self {
            excitation: [0; 320],
            nlsf: [0; 16],
            synthesis: [0; 16],
            gain_q16: 0,
            seed: 3176576,
            fs_khz: 0,
        }
    }
}

impl Decoder {
    pub(crate) fn update_plc(&mut self, c: &Control) {
        let len = self.frame_length();
        let fs = self.fs_khz;
        let sublen = fs * 5;
        let order = self.codebook().order;
        self.plc.configure(fs, len);
        let p = &mut self.plc;
        self.previous_signal = self.indices.signal;
        let mut gain = 0_i32;
        if self.indices.signal == 2 {
            for j in 0..self.subframes {
                if j * sublen >= c.pitch[self.subframes - 1] as usize {
                    break;
                }
                let k = self.subframes - 1 - j;
                let current = c.ltp_q14[k * 5..k * 5 + 5]
                    .iter()
                    .map(|&v| i32::from(v))
                    .sum::<i32>();
                if current > gain {
                    gain = current;
                    p.ltp_q14.copy_from_slice(&c.ltp_q14[k * 5..k * 5 + 5]);
                    p.pitch_q8 = c.pitch[k] << 8;
                }
            }
            p.ltp_q14 = [0, 0, gain as i16, 0, 0];
            if gain < 11469 {
                let scale = ((11469 << 10) / gain.max(1)) as i16;
                for value in &mut p.ltp_q14 {
                    *value = ((i32::from(*value) * i32::from(scale)) >> 10) as i16;
                }
            } else if gain > 15565 {
                let scale = ((15565 << 14) / gain.max(1)) as i16;
                for value in &mut p.ltp_q14 {
                    *value = ((i32::from(*value) * i32::from(scale)) >> 14) as i16;
                }
            }
        } else {
            p.pitch_q8 = (fs as i32 * 18) << 8;
            p.ltp_q14.fill(0);
        }
        p.previous_lpc[..order].copy_from_slice(&c.pred_q12[1][..order]);
        p.previous_ltp_scale = c.ltp_scale_q14 as i16;
        p.previous_gain_q16
            .copy_from_slice(&c.gains_q16[self.subframes - 2..self.subframes]);
        p.subframe_length = sublen;
        p.subframes = self.subframes;
    }

    pub(crate) fn conceal_core(&mut self, c: &mut Control, frame: &mut [i16]) {
        let fs = self.fs_khz;
        let order = self.codebook().order;
        let sublen = fs * 5;
        let memory = fs * 20;
        let len = self.frame_length();
        self.plc.configure(fs, len);
        let p = &mut self.plc;
        let gains = [p.previous_gain_q16[0] >> 6, p.previous_gain_q16[1] >> 6];
        if self.first_frame {
            p.previous_lpc.fill(0);
        }
        let mut previous_excitation = [0_i16; 160];
        for k in 0..2 {
            for i in 0..sublen {
                previous_excitation[k * sublen + i] =
                    sat16(smulww(self.excitation_q14[(k + self.subframes - 2) * sublen + i], gains[k]) >> 8);
            }
        }
        let (energy1, shift1) = sum_sqr_shift(&previous_excitation[..sublen]);
        let (energy2, shift2) = sum_sqr_shift(&previous_excitation[sublen..2 * sublen]);
        let random_start = if (energy1 >> shift2) < (energy2 >> shift1) {
            ((p.subframes - 1) * p.subframe_length).saturating_sub(128)
        } else {
            (p.subframes * p.subframe_length).saturating_sub(128)
        };
        let mut random_scale = i32::from(p.random_scale_q14);
        let harmonic_gain = [32440, 31130][self.loss_count.min(1)];
        let mut random_gain = if self.previous_signal == 2 {
            [31130, 26214][self.loss_count.min(1)]
        } else {
            [32440, 29491][self.loss_count.min(1)]
        };
        bwexpander(&mut p.previous_lpc[..order], 64881);
        let a = p.previous_lpc;
        if self.loss_count == 0 {
            random_scale = 16384;
            if self.previous_signal == 2 {
                for &v in &p.ltp_q14 {
                    random_scale = (random_scale - i32::from(v)) as i16 as i32;
                }
                random_scale = random_scale.max(3277);
                random_scale = (random_scale * i32::from(p.previous_ltp_scale)) >> 14;
            } else {
                let inverse = lpc_inverse_pred_gain(&p.previous_lpc[..order]);
                let scale = inverse.clamp((1 << 30) >> 8, (1 << 30) >> 3) << 3;
                random_gain = smulwb(scale, random_gain) >> 14;
            }
        }
        let mut seed = p.seed;
        let mut lag = rshift_round(p.pitch_q8, 8) as usize;
        let start = memory - lag - order - 2;
        let mut ltp = [0_i16; 320];
        let mut ltp_q14 = [0_i32; 640];
        lpc_analysis_filter(&mut ltp[start..memory], &self.output_history[start..memory], &a[..order]);
        let inverse = inverse32_var_q(p.previous_gain_q16[1], 46).min(i32::MAX >> 1);
        for i in start + order..memory {
            ltp_q14[i] = smulwb(inverse, i32::from(ltp[i]));
        }
        let mut position = memory;
        for _ in 0..self.subframes {
            for _ in 0..sublen {
                let at = position - lag + 2;
                let mut prediction = 2_i32;
                for j in 0..5 {
                    prediction = smlawb(prediction, ltp_q14[at - j], i32::from(p.ltp_q14[j]));
                }
                seed = random(seed);
                let random_index = ((seed >> 25) & 127) as usize;
                ltp_q14[position] = smlawb(prediction, self.excitation_q14[random_start + random_index], random_scale).wrapping_shl(2);
                position += 1;
            }
            for v in &mut p.ltp_q14 {
                *v = ((i32::from(*v) * harmonic_gain) >> 15) as i16;
            }
            random_scale = (i32::from(random_scale as i16) * i32::from(random_gain as i16)) >> 15;
            p.pitch_q8 = smlawb(p.pitch_q8, p.pitch_q8, 655).min((18 * fs as i32) << 8);
            lag = rshift_round(p.pitch_q8, 8) as usize;
        }
        ltp_q14[memory - 16..memory].copy_from_slice(&self.lpc_state_q14);
        for (i, sample) in frame.iter_mut().enumerate() {
            let at = memory + i;
            let mut prediction = (order >> 1) as i32;
            for j in 0..order {
                prediction = smlawb(prediction, ltp_q14[at - j - 1], i32::from(a[j]));
            }
            ltp_q14[at] = ltp_q14[at].saturating_add(lshift_sat(prediction, 4));
            *sample = sat16(rshift_round(smulww(ltp_q14[at], gains[1]), 8));
        }
        self.lpc_state_q14
            .copy_from_slice(&ltp_q14[memory + len - 16..memory + len]);
        p.seed = seed;
        p.random_scale_q14 = random_scale as i16;
        c.pitch.fill(lag as i32);
        self.loss_count += 1;
    }

    pub(crate) fn comfort_noise(&mut self, c: &Control, frame: &mut [i16]) {
        let order = self.codebook().order;
        let sublen = self.fs_khz * 5;
        let len = frame.len();
        let s = &mut self.cng;
        if self.fs_khz != s.fs_khz {
            let step = 32767 / (order + 1);
            for i in 0..order {
                s.nlsf[i] = ((i + 1) * step) as i16;
            }
            s.gain_q16 = 0;
            s.seed = 3176576;
            s.fs_khz = self.fs_khz;
        }
        if self.loss_count == 0 && self.previous_signal == 0 {
            for i in 0..order {
                s.nlsf[i] = (i32::from(s.nlsf[i]) + smulwb(i32::from(self.previous_nlsf[i]) - i32::from(s.nlsf[i]), 16348)) as i16;
            }
            let mut highest = 0;
            for k in 1..self.subframes {
                if c.gains_q16[k] > c.gains_q16[highest] {
                    highest = k;
                }
            }
            s.excitation
                .copy_within(0..(self.subframes - 1) * sublen, sublen);
            s.excitation[..sublen].copy_from_slice(&self.excitation_q14[highest * sublen..(highest + 1) * sublen]);
            for k in 0..self.subframes {
                s.gain_q16 = smlawb(s.gain_q16, c.gains_q16[k] - s.gain_q16, 4634);
                if smulww(s.gain_q16, 46396) > c.gains_q16[k] {
                    s.gain_q16 = c.gains_q16[k];
                }
            }
        }
        if self.loss_count > 0 {
            let mut gain = smulww(i32::from(self.plc.random_scale_q14), self.plc.previous_gain_q16[1]);
            if gain >= (1 << 21) || s.gain_q16 > (1 << 23) {
                gain = (gain >> 16) * (gain >> 16);
                gain = ((s.gain_q16 >> 16) * (s.gain_q16 >> 16)).wrapping_sub(gain.wrapping_shl(5));
                gain = sqrt_approx(gain).wrapping_shl(16);
            } else {
                gain = smulww(gain, gain);
                gain = smulww(s.gain_q16, s.gain_q16).wrapping_sub(gain.wrapping_shl(5));
                gain = sqrt_approx(gain).wrapping_shl(8);
            }
            let gain_q10 = gain >> 6;
            let mut signal = [0_i32; 336];
            signal[..16].copy_from_slice(&s.synthesis);
            let mut mask = 255;
            while mask > len {
                mask >>= 1;
            }
            for i in 0..len {
                s.seed = random(s.seed);
                signal[16 + i] = s.excitation[((s.seed >> 24) as usize) & mask];
            }
            let mut a = [0_i16; 16];
            nlsf::to_lpc(&s.nlsf[..order], &mut a[..order]);
            for i in 0..len {
                let mut prediction = (order >> 1) as i32;
                for j in 0..order {
                    prediction = smlawb(prediction, signal[16 + i - j - 1], i32::from(a[j]));
                }
                signal[16 + i] = signal[16 + i].saturating_add(lshift_sat(prediction, 4));
                frame[i] = frame[i].saturating_add(sat16(rshift_round(smulww(signal[16 + i], gain_q10), 8)));
            }
            s.synthesis.copy_from_slice(&signal[len..len + 16]);
        } else {
            s.synthesis[..order].fill(0);
        }
    }

    pub(crate) fn glue_frames(&mut self, frame: &mut [i16]) {
        let p = &mut self.plc;
        if self.loss_count > 0 {
            (p.concealed_energy, p.concealed_shift) = sum_sqr_shift(frame);
            p.last_lost = true;
        } else {
            if p.last_lost {
                let (mut energy, shift) = sum_sqr_shift(frame);
                if shift > p.concealed_shift {
                    p.concealed_energy >>= shift - p.concealed_shift;
                } else if shift < p.concealed_shift {
                    energy >>= p.concealed_shift - shift;
                }
                if energy > p.concealed_energy {
                    let leading = (p.concealed_energy as u32).leading_zeros() - 1;
                    p.concealed_energy = p.concealed_energy.wrapping_shl(leading);
                    energy >>= 24_u32.saturating_sub(leading);
                    let fraction = p.concealed_energy / energy.max(1);
                    let mut gain = sqrt_approx(fraction) << 4;
                    let slope = ((65536 - gain) / frame.len() as i32) << 2;
                    for value in frame {
                        *value = smulwb(gain, i32::from(*value)) as i16;
                        gain += slope;
                        if gain > 65536 {
                            break;
                        }
                    }
                }
            }
            p.last_lost = false;
        }
    }
}
