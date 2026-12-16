//! Poly1305 streaming state and compile-time-selected arithmetic.
#[cfg(all(target_arch = "arm", target_feature = "v5te", not(target_feature = "thumb-mode")))]
mod arm;
#[cfg(target_arch = "mips")]
#[path = "mips.rs"]
mod backend;
#[cfg(all(target_arch = "riscv32", target_feature = "m"))]
#[path = "riscv32.rs"]
mod backend;
#[cfg(target_arch = "x86_64")]
#[path = "x86.rs"]
mod backend;
#[cfg(all(
    target_arch = "arm",
    target_feature = "v5te",
    not(target_feature = "thumb-mode"),
    not(all(target_feature = "neon", target_endian = "little")),
))]
use arm as backend;
#[cfg(all(
    target_arch = "arm",
    target_feature = "v5te",
    not(target_feature = "thumb-mode"),
    target_feature = "neon",
    target_endian = "little",
))]
#[path = "neon.rs"]
mod backend;
#[cfg(not(any(
    target_arch = "mips",
    all(target_arch = "riscv32", target_feature = "m"),
    target_arch = "x86_64",
    all(target_arch = "arm", target_feature = "v5te", not(target_feature = "thumb-mode")),
)))]
#[path = "scalar.rs"]
mod backend;
#[cfg(not(any(target_arch = "mips", all(target_arch = "riscv32", target_feature = "m"))))]
use backend::State;

#[cfg(any(target_arch = "mips", all(target_arch = "riscv32", target_feature = "m")))]
#[derive(Clone)]
struct State {
    // Last two words preserve HI/LO around MIPS inline assembly.
    ctx: [u32; 14],
    pad: [u32; 4],
}

#[cfg(any(target_arch = "mips", all(target_arch = "riscv32", target_feature = "m")))]
impl State {
    fn new(key: &[u8; 32]) -> Self {
        let mut ctx = [0; 14];
        ctx[5..9].copy_from_slice(&clamped_r(key));
        for i in 0..3 {
            ctx[9 + i] = ctx[6 + i] + (ctx[6 + i] >> 2);
        }
        Self {
            ctx,
            pad: decode_words(&key[16..]),
        }
    }

    fn blocks(&mut self, input: &[u8], partial: bool) {
        debug_assert_eq!(input.len() % 16, 0);
        if input.is_empty() {
            return;
        }
        let padbit = u32::from(!partial);
        if input.as_ptr().addr() & 3 == 0 {
            // SAFETY: context is aligned and has 14 words, and input contains
            // only complete, aligned blocks inside its readable slice.
            unsafe {
                backend::blocks(self.ctx.as_mut_ptr(), input.as_ptr(), input.len(), padbit);
            }
        } else {
            let mut block = [0u32; 4];
            for bytes in input.chunks_exact(16) {
                // SAFETY: copying exactly 16 valid bytes to separate aligned
                // storage avoids align-down loads and reads outside the slice.
                unsafe {
                    core::ptr::copy_nonoverlapping(bytes.as_ptr(), block.as_mut_ptr().cast(), 16);
                    backend::blocks(self.ctx.as_mut_ptr(), block.as_ptr().cast(), 16, padbit);
                }
            }
        }
    }

    fn finalize(mut self) -> [u8; 16] {
        let mut tag = [0; 16];
        // SAFETY: context/pad are aligned native words; emit writes exactly
        // 16 bytes and supports byte-aligned output on either endian target.
        unsafe {
            backend::emit(self.ctx.as_mut_ptr(), tag.as_mut_ptr(), self.pad.as_ptr());
        }
        tag
    }
}

#[derive(Clone)]
#[repr(align(4))]
struct Block([u8; 16]);

/// Incremental Poly1305 with a backend fixed by the compilation target.
#[derive(Clone)]
pub struct FastPoly1305 {
    state: State,
    buffer: Block,
    leftover: usize,
}

impl FastPoly1305 {
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            state: State::new(key),
            buffer: Block([0; 16]),
            leftover: 0,
        }
    }

    pub fn update(&mut self, mut input: &[u8]) {
        if self.leftover != 0 {
            let want = (16 - self.leftover).min(input.len());
            self.buffer.0[self.leftover..self.leftover + want].copy_from_slice(&input[..want]);
            self.leftover += want;
            input = &input[want..];
            if self.leftover == 16 {
                self.state.blocks(&self.buffer.0, false);
                self.leftover = 0;
            }
        }
        let full = input.len() & !15;
        self.state.blocks(&input[..full], false);
        let tail = &input[full..];
        if !tail.is_empty() {
            self.buffer.0[..tail.len()].copy_from_slice(tail);
            self.leftover = tail.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 16] {
        if self.leftover != 0 {
            self.buffer.0[self.leftover] = 1;
            self.buffer.0[self.leftover + 1..].fill(0);
            self.state.blocks(&self.buffer.0, true);
        }
        self.state.finalize()
    }

    pub fn compute(key: &[u8; 32], data: &[u8]) -> [u8; 16] {
        let mut poly = Self::new(key);
        poly.update(data);
        poly.finalize()
    }

    pub fn reset(&mut self, key: &[u8; 32]) {
        *self = Self::new(key);
    }
}

fn decode_words<const N: usize>(bytes: &[u8]) -> [u32; N] {
    core::array::from_fn(|i| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()))
}

fn clamped_r(key: &[u8; 32]) -> [u32; 4] {
    let mut r: [u32; 4] = decode_words(&key[..16]);
    r[0] &= 0x0fff_ffff;
    for word in &mut r[1..] {
        *word &= 0x0fff_fffc;
    }
    r
}
