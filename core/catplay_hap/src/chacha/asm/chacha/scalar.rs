//! Scalar ChaCha20 alternates column and diagonal quarter rounds.
//! ARM and AArch64 use register rotates for the quarter rounds.

#[inline(always)]
fn quarter_round(state: &mut [u32; 16], ai: usize, bi: usize, ci: usize, di: usize) {
    let (mut a, mut b, mut c, mut d) = (state[ai], state[bi], state[ci], state[di]);
    #[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
    {
        use core::arch::asm;
        // SAFETY: register-only arithmetic; every changed register is declared.
        unsafe {
            #[cfg(target_arch = "arm")]
            asm!(
                // Low registers and register rotates also work on Thumb-1.
                "adds r0, r0, r1", "eors r3, r0", "movs r4, #16", "rors r3, r4",
                "adds r2, r2, r3", "eors r1, r2", "movs r4, #20", "rors r1, r4",
                "adds r0, r0, r1", "eors r3, r0", "movs r4, #24", "rors r3, r4",
                "adds r2, r2, r3", "eors r1, r2", "movs r4, #25", "rors r1, r4",
                inout("r0") a, inout("r1") b, inout("r2") c, inout("r3") d,
                out("r4") _, options(nomem, nostack),
            );
            #[cfg(target_arch = "aarch64")]
            asm!(
                "add {a:w}, {a:w}, {b:w}", "eor {d:w}, {d:w}, {a:w}", "ror {d:w}, {d:w}, #16",
                "add {c:w}, {c:w}, {d:w}", "eor {b:w}, {b:w}, {c:w}", "ror {b:w}, {b:w}, #20",
                "add {a:w}, {a:w}, {b:w}", "eor {d:w}, {d:w}, {a:w}", "ror {d:w}, {d:w}, #24",
                "add {c:w}, {c:w}, {d:w}", "eor {b:w}, {b:w}, {c:w}", "ror {b:w}, {b:w}, #25",
                a = inout(reg) a, b = inout(reg) b, c = inout(reg) c, d = inout(reg) d,
                options(nomem, nostack),
            );
        }
    }
    #[cfg(not(any(target_arch = "arm", target_arch = "aarch64")))]
    {
        a = a.wrapping_add(b);
        d = (d ^ a).rotate_left(16);
        c = c.wrapping_add(d);
        b = (b ^ c).rotate_left(12);
        a = a.wrapping_add(b);
        d = (d ^ a).rotate_left(8);
        c = c.wrapping_add(d);
        b = (b ^ c).rotate_left(7);
    }
    (state[ai], state[bi], state[ci], state[di]) = (a, b, c, d);
}

pub(in crate::chacha) fn apply(data: &mut [u8], raw: bool, key: &[u32; 8], counter: &mut [u32; 4]) {
    for data in data.chunks_mut(64) {
        let initial = super::initial_state(key, counter);
        let mut state = initial;
        for _ in 0..10 {
            quarter_round(&mut state, 0, 4, 8, 12);
            quarter_round(&mut state, 1, 5, 9, 13);
            quarter_round(&mut state, 2, 6, 10, 14);
            quarter_round(&mut state, 3, 7, 11, 15);
            quarter_round(&mut state, 0, 5, 10, 15);
            quarter_round(&mut state, 1, 6, 11, 12);
            quarter_round(&mut state, 2, 7, 8, 13);
            quarter_round(&mut state, 3, 4, 9, 14);
        }
        let mut stream = [0; 64];
        for (i, (&word, initial)) in state.iter().zip(initial).enumerate() {
            stream[i * 4..i * 4 + 4].copy_from_slice(&word.wrapping_add(initial).to_le_bytes());
        }
        super::write_stream(data, &stream[..data.len()], raw);
        counter[0] = counter[0].wrapping_add(1);
    }
}
