//! Copy PCM16 while reversing bytes within each sample, in either direction.

#[inline]
pub(super) fn swap(src: &[i16], dst: &mut [i16]) {
    debug_assert_eq!(src.len(), dst.len());

    #[cfg(all(target_arch = "arm", target_feature = "neon"))]
    let (src, dst) = neon(src, dst);

    #[cfg(any(
        target_arch = "mips",
        target_arch = "riscv32",
        all(target_arch = "arm", not(target_feature = "neon"))
    ))]
    {
        // RTP payloads and the PCM ring normally start on word boundaries.
        // SAFETY: u32 accepts every bit pattern. align_to checks alignment and
        // the slices are disjoint. Keep partial words on the scalar path.
        let words = unsafe { (src.align_to::<u32>(), dst.align_to_mut::<u32>()) };
        if let (([], input, []), ([], output, [])) = words {
            return packed::swap(input, output);
        }
    }

    for (out, &sample) in dst.iter_mut().zip(src) {
        *out = sample.swap_bytes();
    }
}

#[cfg(all(target_arch = "arm", target_feature = "neon"))]
#[inline]
fn neon<'a, 'b>(src: &'a [i16], dst: &'b mut [i16]) -> (&'a [i16], &'b mut [i16]) {
    use core::arch::arm::{uint8x16x2_t, vld2q_u8, vst2q_u8};
    let (blocks, tail) = src.as_chunks::<16>();
    let (out, rest) = dst.as_chunks_mut::<16>();
    for (i, o) in blocks.iter().zip(out) {
        // Deinterleave even and odd bytes, then interleave in reverse order.
        // SAFETY: NEON is enabled. Each block spans exactly 32 bytes and
        // the byte transfers require no additional alignment.
        unsafe {
            let v = vld2q_u8(i.as_ptr().cast());
            vst2q_u8(o.as_mut_ptr().cast(), uint8x16x2_t(v.1, v.0));
        }
    }
    (tail, rest)
}

#[cfg(any(
    target_arch = "mips",
    target_arch = "riscv32",
    all(target_arch = "arm", not(target_feature = "neon"))
))]
mod packed {
    #[inline(never)]
    pub(super) fn swap(src: &[u32], dst: &mut [u32]) {
        assert!(src.len() == dst.len());
        #[cfg(target_arch = "arm")]
        {
            let (input, s) = src.as_chunks::<8>();
            let (output, d) = dst.as_chunks_mut::<8>();
            // Finish the tail first so its pointers need no registers in the loop.
            swap_tail(s, d);

            // LLVM splits eight words into separate stores on ARM926. Keep
            // them in registers between one LDM and one STM per block.
            #[cfg(all(target_feature = "v5te", not(target_feature = "thumb-mode")))]
            if !input.is_empty() {
                // SAFETY: Each nonempty iteration reads and writes exactly
                // eight aligned words. The equal-length slices are disjoint.
                // All modified registers and flags are declared clobbered.
                unsafe {
                    core::arch::asm!(
                        "2:",
                        "ldmia {src}!, {{r2-r5,r7-r10}}",
                        ".irp word,r2,r3,r4,r5,r7,r8,r9,r10",
                        r"and {tmp}, {mask}, \word, lsr #8",
                        r"and \word, \word, {mask}",
                        r"orr \word, {tmp}, \word, lsl #8",
                        ".endr",
                        "stmia {dst}!, {{r2-r5,r7-r10}}",
                        "subs {n}, {n}, #1",
                        "bne 2b",
                        src = inout(reg) input.as_ptr() => _,
                        dst = inout(reg) output.as_mut_ptr() => _,
                        n = inout(reg) input.len() => _,
                        mask = in(reg) 0x00ff00ffu32,
                        tmp = out(reg) _,
                        out("r2") _, out("r3") _, out("r4") _, out("r5") _,
                        out("r7") _, out("r8") _, out("r9") _, out("r10") _,
                        options(nostack),
                    );
                }
            }
            #[cfg(not(all(target_feature = "v5te", not(target_feature = "thumb-mode"))))]
            for (a, b) in input.iter().zip(output) {
                *b = a.map(swap_pair);
            }
        }
        #[cfg(not(target_arch = "arm"))]
        {
            // X1600 benefits from scheduling all 16 words together. Smaller
            // groups keep RV32 from saving extra registers.
            const GROUP: usize = if cfg!(target_arch = "mips") { 16 } else { 4 };
            let (input, s) = src.as_chunks::<16>();
            let (output, d) = dst.as_chunks_mut::<16>();
            for (a, b) in input.iter().zip(output) {
                for (i, o) in a
                    .as_chunks::<GROUP>()
                    .0
                    .iter()
                    .zip(b.as_chunks_mut::<GROUP>().0)
                {
                    *o = i.map(swap_pair);
                }
            }
            swap_tail(s, d);
        }
    }

    #[inline]
    fn swap_tail(src: &[u32], dst: &mut [u32]) {
        for (out, &v) in dst.iter_mut().zip(src) {
            *out = swap_pair(v);
        }
    }

    #[cfg(target_arch = "mips")]
    #[inline(always)]
    fn swap_pair(v: u32) -> u32 {
        let result;
        // LLVM adds two cancelling rotations to the Rust byte shuffle.
        // SAFETY: WSBH requires MIPS32r2 or later. This path does not support
        // older MIPS CPUs. It only swaps bytes within each register halfword.
        unsafe {
            core::arch::asm!(
                ".set push", ".set noat",
                "wsbh {out}, {v}",
                ".set pop",
                out = lateout(reg) result, v = in(reg) v,
                options(pure, nomem, nostack),
            );
        }
        result
    }

    #[cfg(not(target_arch = "mips"))]
    #[inline(always)]
    fn swap_pair(v: u32) -> u32 {
        let [a, b, c, d] = v.to_ne_bytes();
        u32::from_ne_bytes([b, a, d, c])
    }
}
