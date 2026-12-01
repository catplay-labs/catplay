//! Pixel kernels selected entirely at compile time. ARM NEON requires a build
//! with target_feature = "neon"; no runtime CPU detection is performed.

/// Copy disjoint, initialized pixel ranges. Both pointers must be aligned for u32
/// and valid for `count` pixels. No source reference is formed: the reclaimable
/// backing may be discarded by the kernel and is checked around this operation.
#[inline(always)]
pub(crate) unsafe fn copy_pixels(src: *const u32, dst: *mut u32, count: usize) {
    #[cfg(all(target_arch = "arm", target_abi = "eabihf", target_os = "linux", target_feature = "neon"))]
    unsafe {
        copy_pixels_arm(src, dst, count)
    }
    #[cfg(not(all(target_arch = "arm", target_abi = "eabihf", target_os = "linux", target_feature = "neon")))]
    unsafe {
        copy_pixels_generic(src, dst, count)
    }
}

#[inline(always)]
pub(crate) fn fill_pixels(dst: &mut [u32], pixel: u32) {
    #[cfg(all(target_arch = "arm", target_abi = "eabihf", target_os = "linux", target_feature = "neon"))]
    fill_pixels_arm(dst, pixel);
    #[cfg(any(target_arch = "mips", target_arch = "riscv32"))]
    fill_pixels_scalar32(dst, pixel);
    #[cfg(all(
        not(all(target_arch = "arm", target_abi = "eabihf", target_os = "linux", target_feature = "neon")),
        not(any(target_arch = "mips", target_arch = "riscv32"))
    ))]
    fill_pixels_generic(dst, pixel);
}

#[cfg(not(all(target_arch = "arm", target_abi = "eabihf", target_os = "linux", target_feature = "neon")))]
#[inline]
unsafe fn copy_pixels_generic(src: *const u32, dst: *mut u32, count: usize) {
    unsafe { core::ptr::copy_nonoverlapping(src, dst, count) }
}

// Only repeated-byte words can be represented by memset.
#[inline]
fn is_repeated_byte(pixel: u32) -> bool {
    pixel == (pixel & 255) * 0x01010101
}

#[cfg(all(
    not(all(target_arch = "arm", target_abi = "eabihf", target_os = "linux", target_feature = "neon")),
    not(any(target_arch = "mips", target_arch = "riscv32"))
))]
#[inline]
fn fill_pixels_generic(dst: &mut [u32], pixel: u32) {
    if is_repeated_byte(pixel) {
        unsafe { core::ptr::write_bytes(dst.as_mut_ptr(), pixel as u8, dst.len()) };
    } else {
        dst.fill(pixel);
    }
}

#[cfg(any(target_arch = "mips", target_arch = "riscv32"))]
#[inline]
fn fill_pixels_scalar32(dst: &mut [u32], pixel: u32) {
    // On X1600, nonzero memset loses to the unrolled loop for cache-resident
    // fills. RV32 benefits from memset for nonzero repeated bytes from 32 pixels.
    let repeated_byte = is_repeated_byte(pixel) && (pixel == 0 || (cfg!(target_arch = "riscv32") && dst.len() >= 32));
    if repeated_byte {
        unsafe { core::ptr::write_bytes(dst.as_mut_ptr(), pixel as u8, dst.len()) };
    } else {
        // Eight stores per branch; the RV32 one-word loop was sensitive to
        // instruction-fetch alignment in physical device measurements.
        let mut chunks = dst.chunks_exact_mut(8);
        for chunk in &mut chunks {
            chunk[0] = pixel;
            chunk[1] = pixel;
            chunk[2] = pixel;
            chunk[3] = pixel;
            chunk[4] = pixel;
            chunk[5] = pixel;
            chunk[6] = pixel;
            chunk[7] = pixel;
        }
        chunks.into_remainder().fill(pixel);
    }
}

/// The build target guarantees NEON; the pointer contract matches copy_pixels.
#[cfg(all(target_arch = "arm", target_abi = "eabihf", target_os = "linux", target_feature = "neon"))]
#[inline]
pub(crate) unsafe fn copy_pixels_arm(src: *const u32, dst: *mut u32, count: usize) {
    if count < 8 {
        unsafe { core::ptr::copy_nonoverlapping(src, dst, count) };
        return;
    }
    unsafe {
        core::arch::asm!(
            ".fpu neon",
            "cmp {n}, #0", "beq 4f", "tst {dst}, #15", "beq 2f",
            // Peel at most three words to align destination to 16 bytes.
            "5:", "ldr {tmp}, [{src}], #4", "str {tmp}, [{dst}], #4",
            "subs {n}, {n}, #1", "beq 4f", "tst {dst}, #15", "bne 5b",
            "2:", "cmp {n}, #8", "blo 6f", "3:",
            // PLD is a non-faulting hint, including beyond the end of the range.
            "pld [{src}, #320]",
            "vld1.32 {{d0-d3}}, [{src}]!", "vst1.32 {{d0-d3}}, [{dst}:128]!",
            "sub {n}, {n}, #8", "cmp {n}, #8", "bhs 3b",
            "6:", "cmp {n}, #0", "beq 4f", "7:",
            "ldr {tmp}, [{src}], #4", "str {tmp}, [{dst}], #4",
            "subs {n}, {n}, #1", "bne 7b", "4:",
            src = inout(reg) src => _, dst = inout(reg) dst => _, n = inout(reg) count => _, tmp = out(reg) _,
            out("d0") _, out("d1") _, out("d2") _, out("d3") _,
            options(nostack),
        );
    }
}

#[cfg(all(target_arch = "arm", target_abi = "eabihf", target_os = "linux", target_feature = "neon"))]
#[inline]
fn fill_pixels_arm(dst: &mut [u32], pixel: u32) {
    if is_repeated_byte(pixel) {
        unsafe { core::ptr::write_bytes(dst.as_mut_ptr(), pixel as u8, dst.len()) };
        return;
    }
    if dst.len() < 8 {
        dst.fill(pixel);
        return;
    }
    let pointer = dst.as_mut_ptr();
    let count = dst.len();
    unsafe {
        core::arch::asm!(
            ".fpu neon",
            "cmp {n}, #0", "beq 4f", "tst {dst}, #15", "beq 2f",
            "5:", "str {pixel}, [{dst}], #4", "subs {n}, {n}, #1",
            "beq 4f", "tst {dst}, #15", "bne 5b",
            "2:", "cmp {n}, #8", "blo 6f", "vdup.32 q0, {pixel}", "vmov q1, q0", "3:",
            "vst1.32 {{d0-d3}}, [{dst}:128]!", "sub {n}, {n}, #8",
            "cmp {n}, #8", "bhs 3b",
            "6:", "cmp {n}, #0", "beq 4f", "7:",
            "str {pixel}, [{dst}], #4", "subs {n}, {n}, #1", "bne 7b", "4:",
            dst = inout(reg) pointer => _, n = inout(reg) count => _, pixel = in(reg) pixel,
            out("d0") _, out("d1") _, out("d2") _, out("d3") _,
            options(nostack),
        );
    }
}
