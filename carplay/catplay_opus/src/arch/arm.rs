//! ARMv7 NEON kernels, compiled only for an explicitly NEON-enabled target.

use core::arch::asm;

pub(super) fn inner_prod(x: &[i16], y: &[i16]) -> i32 {
    assert!(y.len() >= x.len());
    let blocks = x.len() / 8;
    let mut sum = 0i32;
    if blocks != 0 {
        // SAFETY: checked slices contain eight i16s per block. VLD1 has no
        // alignment qualifier, so natural i16 alignment suffices. Every vector
        // register used is declared clobbered; compiler preserves ABI registers.
        unsafe {
            asm!(
                "veor q0, q0, q0",
                "2:",
                "vld1.16 {{d2, d3}}, [{x}]!", "vld1.16 {{d4, d5}}, [{y}]!",
                "vmlal.s16 q0, d2, d4", "vmlal.s16 q0, d3, d5",
                "subs {n}, {n}, #1", "bne 2b",
                "vadd.i32 d0, d0, d1", "vpadd.i32 d0, d0, d0", "vmov {sum}, s0",
                x = inout(reg) x.as_ptr() => _, y = inout(reg) y.as_ptr() => _,
                n = inout(reg) blocks => _, sum = lateout(reg) sum,
                out("q0") _, out("q1") _, out("q2") _,
                options(readonly, nostack),
            );
        }
    }
    for i in blocks * 8..x.len() {
        sum = sum.wrapping_add(x[i] as i32 * y[i] as i32);
    }
    sum
}

pub(super) fn xcorr4(x: &[i16], y: &[i16]) -> [i32; 4] {
    assert!(y.len() >= x.len() + 3);
    let blocks = x.len() / 8;
    let mut a0 = 0i32;
    let mut a1 = 0i32;
    let mut a2 = 0i32;
    let mut a3 = 0i32;
    if blocks != 0 {
        // SAFETY: y.len() >= x.len()+3; the fourth lag's last eight-lane load
        // still ends within that slice. X is shared by four accumulators.
        unsafe {
            asm!(
                "veor q0, q0, q0", "veor q1, q1, q1", "veor q2, q2, q2", "veor q3, q3, q3",
                "2:",
                "vld1.16 {{d8, d9}}, [{x}]!",
                "vld1.16 {{d10, d11}}, [{y}]",
                "vmlal.s16 q0, d8, d10", "vmlal.s16 q0, d9, d11",
                "add {tmp}, {y}, #2", "vld1.16 {{d10, d11}}, [{tmp}]",
                "vmlal.s16 q1, d8, d10", "vmlal.s16 q1, d9, d11",
                "add {tmp}, {y}, #4", "vld1.16 {{d10, d11}}, [{tmp}]",
                "vmlal.s16 q2, d8, d10", "vmlal.s16 q2, d9, d11",
                "add {tmp}, {y}, #6", "vld1.16 {{d10, d11}}, [{tmp}]",
                "vmlal.s16 q3, d8, d10", "vmlal.s16 q3, d9, d11",
                "add {y}, {y}, #16", "subs {n}, {n}, #1", "bne 2b",
                "vadd.i32 d0, d0, d1", "vpadd.i32 d0, d0, d0", "vmov {a0}, s0",
                "vadd.i32 d2, d2, d3", "vpadd.i32 d2, d2, d2", "vmov {a1}, s4",
                "vadd.i32 d4, d4, d5", "vpadd.i32 d4, d4, d4", "vmov {a2}, s8",
                "vadd.i32 d6, d6, d7", "vpadd.i32 d6, d6, d6", "vmov {a3}, s12",
                x = inout(reg) x.as_ptr() => _, y = inout(reg) y.as_ptr() => _,
                n = inout(reg) blocks => _, tmp = out(reg) _,
                a0 = lateout(reg) a0, a1 = lateout(reg) a1, a2 = lateout(reg) a2, a3 = lateout(reg) a3,
                out("q0") _, out("q1") _, out("q2") _, out("q3") _, out("q4") _, out("q5") _,
                options(readonly, nostack),
            );
        }
    }
    let mut sum = [a0, a1, a2, a3];
    for i in blocks * 8..x.len() {
        let a = x[i] as i32;
        for lag in 0..4 {
            sum[lag] = sum[lag].wrapping_add(a * y[i + lag] as i32);
        }
    }
    sum
}
