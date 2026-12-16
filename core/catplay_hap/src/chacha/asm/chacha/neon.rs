//! ARM NEON processes three ChaCha20 blocks in parallel and handles the tail one block at a time.

use super::{apply_blocks, initial_state};
use core::arch::asm;

fn blocks_1(key: &[u32; 8], counter: &[u32; 4], output: &mut [u8; 64]) {
    let mut initial = [[0u32; 16]; 1];
    for (i, state) in initial.iter_mut().enumerate() {
        let mut ctr = *counter;
        ctr[0] = ctr[0].wrapping_add(i as u32);
        *state = initial_state(key, &ctr);
    }
    // SAFETY: input and output each contain 64 bytes. Vector loads/stores
    // accept unaligned buffers. All temporary registers are declared clobbered;
    // no code relies on argument registers or manipulates the stack.
    unsafe {
        asm!(
            "vld1.32 {{d0-d3}}, [{input}]!",
            "vld1.32 {{d4-d7}}, [{input}]!",
            "2:",
            "vadd.i32 q0, q0, q1",
            "veor q3, q3, q0",
            "vshl.i32 q4, q3, #16",
            "vsri.32 q4, q3, #16",
            "vmov q3, q4",
            "vadd.i32 q2, q2, q3",
            "veor q1, q1, q2",
            "vshl.i32 q4, q1, #12",
            "vsri.32 q4, q1, #20",
            "vmov q1, q4",
            "vadd.i32 q0, q0, q1",
            "veor q3, q3, q0",
            "vshl.i32 q4, q3, #8",
            "vsri.32 q4, q3, #24",
            "vmov q3, q4",
            "vadd.i32 q2, q2, q3",
            "veor q1, q1, q2",
            "vshl.i32 q4, q1, #7",
            "vsri.32 q4, q1, #25",
            "vmov q1, q4",
            "vext.32 q1, q1, q1, #1",
            "vext.32 q2, q2, q2, #2",
            "vext.32 q3, q3, q3, #3",
            "vadd.i32 q0, q0, q1",
            "veor q3, q3, q0",
            "vshl.i32 q4, q3, #16",
            "vsri.32 q4, q3, #16",
            "vmov q3, q4",
            "vadd.i32 q2, q2, q3",
            "veor q1, q1, q2",
            "vshl.i32 q4, q1, #12",
            "vsri.32 q4, q1, #20",
            "vmov q1, q4",
            "vadd.i32 q0, q0, q1",
            "veor q3, q3, q0",
            "vshl.i32 q4, q3, #8",
            "vsri.32 q4, q3, #24",
            "vmov q3, q4",
            "vadd.i32 q2, q2, q3",
            "veor q1, q1, q2",
            "vshl.i32 q4, q1, #7",
            "vsri.32 q4, q1, #25",
            "vmov q1, q4",
            "vext.32 q1, q1, q1, #3",
            "vext.32 q2, q2, q2, #2",
            "vext.32 q3, q3, q3, #1",
            "subs {rounds}, {rounds}, #1",
            "bne 2b",
            "vld1.32 {{d8-d9}}, [{original}]!",
            "vadd.i32 q0, q0, q4",
            "vst1.32 {{d0-d1}}, [{output}]!",
            "vld1.32 {{d8-d9}}, [{original}]!",
            "vadd.i32 q1, q1, q4",
            "vst1.32 {{d2-d3}}, [{output}]!",
            "vld1.32 {{d8-d9}}, [{original}]!",
            "vadd.i32 q2, q2, q4",
            "vst1.32 {{d4-d5}}, [{output}]!",
            "vld1.32 {{d8-d9}}, [{original}]!",
            "vadd.i32 q3, q3, q4",
            "vst1.32 {{d6-d7}}, [{output}]!",
            input = inout(reg) initial.as_ptr() => _,
            original = inout(reg) initial.as_ptr() => _,
            output = inout(reg) output.as_mut_ptr() => _,
            rounds = inout(reg) 10u32 => _,
            out("q0") _,
            out("q1") _,
            out("q2") _,
            out("q3") _,
            out("q4") _,
            options(nostack),
        );
    }
}

#[inline(always)]
fn blocks_3(key: &[u32; 8], counter: &[u32; 4], output: &mut [u8; 192], raw: bool) {
    let initial = initial_state(key, counter);
    let ptr = output.as_mut_ptr();
    // SAFETY: initial covers four 16-byte rows. All 192 payload bytes belong to
    // output. Both pointers derive from that exclusive borrow. The XOR path
    // reads the payload before writing it, the raw path only writes. The
    // increment in d30[0] affects only the low counter word in each state.
    unsafe {
        asm!(r#"
            vld1.32 {{d0-d3}}, [{input}]!
            vld1.32 {{d4-d7}}, [{input}]
            vmov.i32 q15, #0
            vmov.32 d30[0], {one}
            vmov q4, q0
            vmov q5, q1
            vmov q6, q2
            vadd.i32 q7, q3, q15
            vmov q8, q0
            vmov q9, q1
            vmov q10, q2
            vadd.i32 q11, q7, q15
            // q0..q11 hold three independent states. Rotate in q12..q14
            // while q15 retains the counter increment for feed-forward.
            2:
            vadd.i32 q0, q0, q1
            vadd.i32 q4, q4, q5
            vadd.i32 q8, q8, q9
            veor q3, q3, q0
            veor q7, q7, q4
            veor q11, q11, q8
            vrev32.16 q3, q3
            vrev32.16 q7, q7
            vrev32.16 q11, q11
            vadd.i32 q2, q2, q3
            vadd.i32 q6, q6, q7
            vadd.i32 q10, q10, q11
            veor q1, q1, q2
            veor q5, q5, q6
            veor q9, q9, q10
            vshl.i32 q12, q1, #12
            vshl.i32 q13, q5, #12
            vshl.i32 q14, q9, #12
            vsri.32 q12, q1, #20
            vsri.32 q13, q5, #20
            vsri.32 q14, q9, #20
            vadd.i32 q0, q0, q12
            vadd.i32 q4, q4, q13
            vadd.i32 q8, q8, q14
            veor q3, q3, q0
            veor q7, q7, q4
            veor q11, q11, q8
            vshl.i32 q1, q3, #8
            vshl.i32 q5, q7, #8
            vshl.i32 q9, q11, #8
            vsri.32 q1, q3, #24
            vsri.32 q5, q7, #24
            vsri.32 q9, q11, #24
            vadd.i32 q2, q2, q1
            vadd.i32 q6, q6, q5
            vadd.i32 q10, q10, q9
            veor q12, q12, q2
            veor q13, q13, q6
            veor q14, q14, q10
            vshl.i32 q3, q12, #7
            vshl.i32 q7, q13, #7
            vshl.i32 q11, q14, #7
            vsri.32 q3, q12, #25
            vsri.32 q7, q13, #25
            vsri.32 q11, q14, #25
            vext.32 q12, q1, q1, #3
            vext.32 q13, q5, q5, #3
            vext.32 q14, q9, q9, #3
            vext.32 q2, q2, q2, #2
            vext.32 q6, q6, q6, #2
            vext.32 q10, q10, q10, #2
            vext.32 q1, q3, q3, #1
            vext.32 q5, q7, q7, #1
            vext.32 q9, q11, q11, #1
            vmov q3, q12
            vmov q7, q13
            vmov q11, q14
            vadd.i32 q0, q0, q1
            vadd.i32 q4, q4, q5
            vadd.i32 q8, q8, q9
            veor q3, q3, q0
            veor q7, q7, q4
            veor q11, q11, q8
            vrev32.16 q3, q3
            vrev32.16 q7, q7
            vrev32.16 q11, q11
            vadd.i32 q2, q2, q3
            vadd.i32 q6, q6, q7
            vadd.i32 q10, q10, q11
            veor q1, q1, q2
            veor q5, q5, q6
            veor q9, q9, q10
            vshl.i32 q12, q1, #12
            vshl.i32 q13, q5, #12
            vshl.i32 q14, q9, #12
            vsri.32 q12, q1, #20
            vsri.32 q13, q5, #20
            vsri.32 q14, q9, #20
            vadd.i32 q0, q0, q12
            vadd.i32 q4, q4, q13
            vadd.i32 q8, q8, q14
            veor q3, q3, q0
            veor q7, q7, q4
            veor q11, q11, q8
            vshl.i32 q1, q3, #8
            vshl.i32 q5, q7, #8
            vshl.i32 q9, q11, #8
            vsri.32 q1, q3, #24
            vsri.32 q5, q7, #24
            vsri.32 q9, q11, #24
            vadd.i32 q2, q2, q1
            vadd.i32 q6, q6, q5
            vadd.i32 q10, q10, q9
            veor q12, q12, q2
            veor q13, q13, q6
            veor q14, q14, q10
            vshl.i32 q3, q12, #7
            vshl.i32 q7, q13, #7
            vshl.i32 q11, q14, #7
            vsri.32 q3, q12, #25
            vsri.32 q7, q13, #25
            vsri.32 q11, q14, #25
            vext.32 q12, q1, q1, #1
            vext.32 q13, q5, q5, #1
            vext.32 q14, q9, q9, #1
            vext.32 q2, q2, q2, #2
            vext.32 q6, q6, q6, #2
            vext.32 q10, q10, q10, #2
            vext.32 q1, q3, q3, #3
            vext.32 q5, q7, q7, #3
            vext.32 q9, q11, q11, #3
            vmov q3, q12
            vmov q7, q13
            vmov q11, q14
            subs {rounds}, {rounds}, #1
            bne 2b
            vld1.32 {{d24-d27}}, [{original}]!
            vld1.32 {{d28-d29}}, [{original}]!
            vadd.i32 q0, q0, q12
            vadd.i32 q1, q1, q13
            vadd.i32 q2, q2, q14
            vadd.i32 q4, q4, q12
            vadd.i32 q5, q5, q13
            vadd.i32 q6, q6, q14
            vadd.i32 q8, q8, q12
            vadd.i32 q9, q9, q13
            vadd.i32 q10, q10, q14
            vld1.32 {{d24-d25}}, [{original}]
            vadd.i32 q3, q3, q12
            vadd.i32 q13, q12, q15
            vadd.i32 q14, q13, q15
            vadd.i32 q7, q7, q13
            vadd.i32 q11, q11, q14
            cmp {raw}, #0
            bne 3f
            vld1.8 {{d24-d27}}, [{src}]!
            vld1.8 {{d28-d31}}, [{src}]!
            veor q0, q0, q12
            veor q1, q1, q13
            veor q2, q2, q14
            veor q3, q3, q15
            vld1.8 {{d24-d27}}, [{src}]!
            vld1.8 {{d28-d31}}, [{src}]!
            veor q4, q4, q12
            veor q5, q5, q13
            veor q6, q6, q14
            veor q7, q7, q15
            vld1.8 {{d24-d27}}, [{src}]!
            vld1.8 {{d28-d31}}, [{src}]!
            veor q8, q8, q12
            veor q9, q9, q13
            veor q10, q10, q14
            veor q11, q11, q15
            3:
            vst1.8 {{d0-d3}}, [{output}]!
            vst1.8 {{d4-d7}}, [{output}]!
            vst1.8 {{d8-d11}}, [{output}]!
            vst1.8 {{d12-d15}}, [{output}]!
            vst1.8 {{d16-d19}}, [{output}]!
            vst1.8 {{d20-d23}}, [{output}]!
            "#,
            input = inout(reg) initial.as_ptr() => _,
            original = inout(reg) initial.as_ptr() => _,
            output = inout(reg) ptr => _,
            src = inout(reg) ptr => _,
            one = in(reg) 1u32,
            raw = in(reg) u32::from(raw),
            rounds = inout(reg) 10u32 => _,
            out("q0") _,
            out("q1") _,
            out("q2") _,
            out("q3") _,
            out("q4") _,
            out("q5") _,
            out("q6") _,
            out("q7") _,
            out("q8") _,
            out("q9") _,
            out("q10") _,
            out("q11") _,
            out("q12") _,
            out("q13") _,
            out("q14") _,
            out("q15") _,
            options(nostack),
        );
    }
}

pub(in crate::chacha) fn apply(data: &mut [u8], raw: bool, key: &[u32; 8], counter: &mut [u32; 4]) {
    let (batches, data) = data.as_chunks_mut::<192>();
    for output in batches {
        blocks_3(key, counter, output, raw);
        counter[0] = counter[0].wrapping_add(3);
    }
    let data = apply_blocks(data, raw, key, counter, blocks_1);
    if !data.is_empty() {
        let mut stream = [0; 64];
        blocks_1(key, counter, &mut stream);
        super::write_stream(data, &stream[..data.len()], raw);
        counter[0] = counter[0].wrapping_add(1);
    }
}
