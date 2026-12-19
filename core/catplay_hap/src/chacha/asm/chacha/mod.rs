//! ChaCha20 state and instruction kernels, selected entirely at compile time.
#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
#[path = "aarch64.rs"]
mod backend;
#[cfg(all(target_arch = "arm", target_feature = "neon", target_endian = "little"))]
#[path = "neon.rs"]
mod backend;
#[cfg(all(any(target_arch = "x86", target_arch = "x86_64"), target_feature = "sse2"))]
#[path = "x86.rs"]
mod backend;
#[cfg(any(target_arch = "mips", target_arch = "mips64"))]
#[path = "mips.rs"]
mod backend;
#[cfg(target_arch = "riscv32")]
#[path = "riscv32.rs"]
mod backend;
#[cfg(not(any(
    all(any(target_arch = "x86", target_arch = "x86_64"), target_feature = "sse2"),
    all(
        any(target_arch = "arm", target_arch = "aarch64"),
        target_feature = "neon",
        target_endian = "little"
    ),
    target_arch = "riscv32",
    target_arch = "mips",
    target_arch = "mips64",
)))]
#[path = "scalar.rs"]
mod backend;

#[inline(always)]
fn initial_state(key: &[u32; 8], counter: &[u32; 4]) -> [u32; 16] {
    let mut state = [0; 16];
    state[..4].copy_from_slice(&[0x61707865, 0x3320646e, 0x79622d32, 0x6b206574]);
    state[4..12].copy_from_slice(key);
    state[12..].copy_from_slice(counter);
    state
}

#[cfg(not(any(target_arch = "riscv32", target_arch = "mips", target_arch = "mips64")))]
#[inline]
fn write_stream(data: &mut [u8], stream: &[u8], raw: bool) {
    if raw {
        data.copy_from_slice(stream);
    } else {
        crate::xor_cipher::xor(data, stream);
    }
}

/// Consume full batches; the caller handles the tail with a single-block kernel.
#[cfg(any(
    all(any(target_arch = "x86", target_arch = "x86_64"), target_feature = "sse2"),
    all(
        any(target_arch = "arm", target_arch = "aarch64"),
        target_feature = "neon",
        target_endian = "little"
    ),
))]
#[inline(always)]
fn apply_blocks<'a, const BYTES: usize>(
    data: &'a mut [u8],
    raw: bool,
    key: &[u32; 8],
    counter: &mut [u32; 4],
    generate: fn(&[u32; 8], &[u32; 4], &mut [u8; BYTES]),
) -> &'a mut [u8] {
    let full = data.len() / BYTES * BYTES;
    let (batches, tail) = data.split_at_mut(full);
    for batch in batches.chunks_exact_mut(BYTES) {
        if raw {
            generate(key, counter, batch.try_into().unwrap());
        } else {
            let mut stream = [0; BYTES];
            generate(key, counter, &mut stream);
            write_stream(batch, &stream, false);
        }
        counter[0] = counter[0].wrapping_add((BYTES / 64) as u32);
    }
    tail
}

/// ChaCha20 with a 256-bit key, 96-bit nonce and 32-bit block counter.
/// Each call consumes whole blocks; unused bytes of the final block are discarded.
#[derive(Clone)]
pub struct FastChaCha20 {
    key: [u32; 8],
    counter: [u32; 4],
}

impl FastChaCha20 {
    pub fn new(key: &[u8; 32], nonce: &[u8; 12]) -> Self {
        let key = core::array::from_fn(|i| u32::from_le_bytes(key[i * 4..i * 4 + 4].try_into().unwrap()));
        let mut counter = [0; 4];
        for (word, bytes) in counter[1..].iter_mut().zip(nonce.chunks_exact(4)) {
            *word = u32::from_le_bytes(bytes.try_into().unwrap());
        }
        Self { key, counter }
    }

    pub fn new_with_counter(key: [u8; 32], nonce: [u8; 12], counter: u32) -> Self {
        let mut cipher = Self::new(&key, &nonce);
        cipher.set_counter(counter);
        cipher
    }

    /// XOR in place using the backend selected at compile time.
    pub fn apply_keystream(&mut self, data: &mut [u8]) {
        backend::apply(data, false, &self.key, &mut self.counter);
    }

    /// Overwrite with raw keystream without reading the previous contents.
    pub fn keystream_only(&mut self, data: &mut [u8]) {
        backend::apply(data, true, &self.key, &mut self.counter);
    }

    pub fn reset(&mut self) {
        self.set_counter(0);
    }

    pub fn set_counter(&mut self, counter: u32) {
        self.counter[0] = counter;
    }

    /// Seek to the block containing pos; the byte offset within it is discarded.
    pub fn seek(&mut self, pos: u64) {
        self.set_counter((pos / 64) as u32);
    }

    pub fn current_pos(&self) -> u64 {
        u64::from(self.counter[0]) * 64
    }
}
