//! x86-64 Poly1305 multiplies 64-bit limbs in integer registers.
//! Each block uses two unaligned loads, and the final reduction uses conditional moves.

use core::arch::asm;

#[derive(Clone)]
#[repr(C)]
pub(super) struct State {
    h: [u64; 3],
    r: [u64; 2],
    s1: u64,
    hibit: u64,
    pad: [u64; 2],
}

impl State {
    pub(super) fn new(key: &[u8; 32]) -> Self {
        let words = super::clamped_r(key);
        let r = [
            u64::from(words[0]) | (u64::from(words[1]) << 32),
            u64::from(words[2]) | (u64::from(words[3]) << 32),
        ];
        Self {
            h: [0; 3],
            r,
            s1: r[1] + (r[1] >> 2),
            hibit: 0,
            pad: [
                u64::from_le_bytes(key[16..24].try_into().unwrap()),
                u64::from_le_bytes(key[24..32].try_into().unwrap()),
            ],
        }
    }

    pub(super) fn blocks(&mut self, input: &[u8], partial: bool) {
        debug_assert_eq!(input.len() % 16, 0);
        debug_assert!(!partial || input.len() == 16);
        if input.is_empty() {
            return;
        }
        self.hibit = u64::from(!partial);
        // SAFETY: input contains full blocks; qword loads allow any alignment
        // and never leave the slice. The context is repr(C), exclusively
        // borrowed and initialized, with fixed offsets documented above.
        // Every modified register and flags are declared; there are no calls,
        // stack accesses, external symbols or object-format-specific directives.
        unsafe {
            asm!(
                "mov r12, [rcx + 24]",
                "mov r13, [rcx + 40]",
                "mov r14, [rcx]",
                "mov r15, [rcx + 8]",
                "mov r10, [rcx + 16]",
                "mov rax, [rcx + 32]",
                "2:",
                "add r14, [rsi]",
                "adc r15, [rsi + 8]",
                "lea rsi, [rsi + 16]",
                "adc r10, [rcx + 48]",
                // h0*r1
                "mul r14",
                "mov r9, rax",
                "mov rax, r12",
                "mov r11, rdx",
                // h0*r0
                "mul r14",
                "mov r14, rax",
                "mov rax, r12",
                "mov r8, rdx",
                // h1*r0
                "mul r15",
                "add r9, rax",
                "mov rax, r13",
                "adc r11, rdx",
                // h1*s1
                "mul r15",
                "mov r15, r10",
                "add r14, rax",
                "adc r8, rdx",
                // h2*s1
                "imul r15, r13",
                "add r9, r15",
                "mov r15, r8",
                "adc r11, 0",
                // h2*r0
                "imul r10, r12",
                "add r15, r9",
                "mov rax, -4",
                "adc r11, r10",
                // Fold 2^130 to 5, retaining the low two bits of d3.
                "and rax, r11",
                "mov r10, r11",
                "shr r11, 2",
                "and r10, 3",
                "add rax, r11",
                "add r14, rax",
                "adc r15, 0",
                "adc r10, 0",
                "mov rax, [rcx + 32]",
                "cmp rsi, rdi",
                "jb 2b",
                "mov [rcx], r14",
                "mov [rcx + 8], r15",
                "mov [rcx + 16], r10",
                in("rcx") self as *mut Self,
                inout("rsi") input.as_ptr() => _,
                in("rdi") input.as_ptr().add(input.len()),
                out("rax") _, out("rdx") _,
                out("r8") _, out("r9") _, out("r10") _, out("r11") _,
                out("r12") _, out("r13") _, out("r14") _, out("r15") _,
                options(nostack),
            );
        }
    }

    pub(super) fn finalize(self) -> [u8; 16] {
        let mut lo = self.h[0];
        let mut hi = self.h[1];
        let top = self.h[2];
        // SAFETY: the final subtraction and pad addition use only registers.
        // All modified registers and flags are declared. CMOV selects the
        // reduced accumulator before the low 128 bits are returned as the tag.
        unsafe {
            asm!(
                "mov rax, {lo}",
                "mov rdx, {hi}",
                "add rax, 5",
                "adc rdx, 0",
                "adc {top}, 0",
                "shr {top}, 2",
                "cmovnz {lo}, rax",
                "cmovnz {hi}, rdx",
                "add {lo}, {pad0}",
                "adc {hi}, {pad1}",
                lo = inout(reg) lo,
                hi = inout(reg) hi,
                top = inout(reg) top => _,
                pad0 = in(reg) self.pad[0],
                pad1 = in(reg) self.pad[1],
                out("rax") _, out("rdx") _,
                options(nomem, nostack),
            );
        }
        let mut tag = [0; 16];
        tag[..8].copy_from_slice(&lo.to_le_bytes());
        tag[8..].copy_from_slice(&hi.to_le_bytes());
        tag
    }
}
