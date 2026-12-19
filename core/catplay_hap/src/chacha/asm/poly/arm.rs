//! Scalar ARM Poly1305 propagates carries across 32-bit limbs after each block.
//! Byte loads and stores support unaligned input and output on either endianness.

use core::arch::asm;

/// The first ten words store h[5], r[4] and the radix flag shared with NEON.
#[derive(Clone)]
pub(super) struct State {
    pub(super) ctx: [u32; 10],
    pub(super) pad: [u32; 4],
}

impl State {
    pub(super) fn new(key: &[u8; 32]) -> Self {
        let mut ctx = [0; 10];
        ctx[5..9].copy_from_slice(&super::clamped_r(key));
        Self {
            ctx,
            pad: super::decode_words(&key[16..]),
        }
    }

    pub(super) fn blocks(&mut self, input: &[u8], partial: bool) {
        debug_assert_eq!(input.len() % 16, 0);
        debug_assert!(!partial || input.len() == 16);
        if input.is_empty() {
            return;
        }
        // SAFETY: context is aligned and input contains only complete blocks.
        unsafe {
            blocks(self.ctx.as_mut_ptr(), input.as_ptr(), input.len(), u32::from(!partial));
        }
    }

    pub(super) fn finalize(self) -> [u8; 16] {
        let mut tag = [0; 16];
        // SAFETY: aligned context/pad; output is exactly sixteen writable bytes.
        unsafe {
            emit(self.ctx.as_ptr(), tag.as_mut_ptr(), self.pad.as_ptr());
        }
        tag
    }
}

/// Accumulate complete 16-byte blocks into h.
/// Accepts either radix and writes radix 2^32, clearing the radix flag.
///
/// # Safety
/// `ctx` must address ten aligned readable/writable words. `input` must
/// contain `len` readable bytes; `len` is a nonzero multiple of sixteen.
/// `padbit` is 0 for one explicitly padded partial block (`len == 16`),
/// otherwise 1.
#[inline]
pub(super) unsafe fn blocks(ctx: *mut u32, input: *const u8, len: usize, padbit: u32) {
    // r6 (LLVM base), r9 (platform), r11 (frame), and lr are restored.
    // The remaining modified registers and flags are declared to the compiler.
    // The 48-byte stack frame remains 8-byte aligned and is restored on exit.
    unsafe {
        asm!(r#"
            stmdb sp!,{{r6,r9,r11,lr}}
            add r2,r2,r1
            sub sp,sp,#32
            ldr lr,[r0,#36]
            ldmia r0!,{{r4-r8}}
            str r2,[sp,#16]
            str r0,[sp,#12]
            adds r9,r4,r5,lsl#26
            mov r10,r5,lsr#6
            adcs r10,r10,r6,lsl#20
            mov r11,r6,lsr#12
            adcs r11,r11,r7,lsl#14
            mov r12,r7,lsr#18
            adcs r12,r12,r8,lsl#8
            mov r2,#0
            teq lr,#0
            str r2,[r0,#16]
            adc r2,r2,r8,lsr#24
            movne r4,r9
            movne r5,r10
            movne r6,r11
            movne r7,r12
            ldmia r0,{{r9-r12}}
            movne r8,r2
            mov lr,r1
            cmp r3,#0
            str r10,[sp,#20]
            str r11,[sp,#24]
            str r12,[sp,#28]
            b 2f
            2:
            ldrb r0,[lr],#16
            addhi r8,r8,#1
            ldrb r1,[lr,#-15]
            ldrb r2,[lr,#-14]
            ldrb r3,[lr,#-13]
            orr r1,r0,r1,lsl#8
            ldrb r0,[lr,#-12]
            orr r2,r1,r2,lsl#16
            ldrb r1,[lr,#-11]
            orr r3,r2,r3,lsl#24
            ldrb r2,[lr,#-10]
            adds r4,r4,r3
            ldrb r3,[lr,#-9]
            orr r1,r0,r1,lsl#8
            ldrb r0,[lr,#-8]
            orr r2,r1,r2,lsl#16
            ldrb r1,[lr,#-7]
            orr r3,r2,r3,lsl#24
            ldrb r2,[lr,#-6]
            adcs r5,r5,r3
            ldrb r3,[lr,#-5]
            orr r1,r0,r1,lsl#8
            ldrb r0,[lr,#-4]
            orr r2,r1,r2,lsl#16
            ldrb r1,[lr,#-3]
            orr r3,r2,r3,lsl#24
            ldrb r2,[lr,#-2]
            adcs r6,r6,r3
            ldrb r3,[lr,#-1]
            orr r1,r0,r1,lsl#8
            str lr,[sp,#8]
            orr r2,r1,r2,lsl#16
            add r10,r10,r10,lsr#2
            orr r3,r2,r3,lsl#24
            add r11,r11,r11,lsr#2
            adcs r7,r7,r3
            add r12,r12,r12,lsr#2
            umull r2,r3,r5,r9
            adc r8,r8,#0
            umull r0,r1,r4,r9
            umlal r2,r3,r8,r10
            umlal r0,r1,r7,r10
            ldr r10,[sp,#20]
            umlal r2,r3,r6,r12
            umlal r0,r1,r5,r12
            umlal r2,r3,r7,r11
            umlal r0,r1,r6,r11
            umlal r2,r3,r4,r10
            str r0,[sp,#0]
            mul r0,r11,r8
            ldr r11,[sp,#24]
            adds r2,r2,r1
            eor r1,r1,r1
            adc lr,r3,#0
            str r2,[sp,#4]
            mul r2,r12,r8
            eor r3,r3,r3
            umlal r0,r1,r7,r12
            ldr r12,[sp,#28]
            umlal r2,r3,r7,r9
            umlal r0,r1,r6,r9
            umlal r2,r3,r6,r10
            umlal r0,r1,r5,r10
            umlal r2,r3,r5,r11
            umlal r0,r1,r4,r11
            umlal r2,r3,r4,r12
            ldr r4,[sp,#0]
            mul r8,r9,r8
            ldr r5,[sp,#4]
            adds r6,lr,r0
            ldr lr,[sp,#8]
            adc r1,r1,#0
            adds r7,r2,r1
            ldr r0,[sp,#16]
            adc r3,r3,#0
            add r8,r8,r3
            and r1,r8,#-4
            and r8,r8,#3
            add r1,r1,r1,lsr#2
            adds r4,r4,r1
            adcs r5,r5,#0
            adcs r6,r6,#0
            adcs r7,r7,#0
            adc r8,r8,#0
            cmp r0,lr
            bhi 2b
            ldr r0,[sp,#12]
            add sp,sp,#32
            stmdb r0,{{r4-r8}}
            ldmia sp!,{{r6,r9,r11,lr}}
        "#,
            inout("r0") ctx => _,
            inout("r1") input => _,
            inout("r2") len => _,
            inout("r3") padbit => _,
            out("r4") _, out("r5") _, out("r7") _,
            out("r8") _, out("r10") _, out("r12") _,
        );
    }
}

/// Compute the tag from either accumulator radix without modifying the context.
///
/// # Safety
/// `ctx` addresses ten aligned readable words, `pad` four aligned readable
/// words, and `output` sixteen writable bytes; output must not alias either.
#[inline]
pub(super) unsafe fn emit(ctx: *const u32, output: *mut u8, pad: *const u32) {
    // The same reserved-register preservation rules as blocks apply.
    unsafe {
        asm!(r#"
            stmdb sp!,{{r6,r9,r11,lr}}
            ldmia r0,{{r3-r7}}
            ldr ip,[r0,#36]
            adds r8,r3,r4,lsl#26
            mov r9,r4,lsr#6
            adcs r9,r9,r5,lsl#20
            mov r10,r5,lsr#12
            adcs r10,r10,r6,lsl#14
            mov r11,r6,lsr#18
            adcs r11,r11,r7,lsl#8
            mov r0,#0
            adc r0,r0,r7,lsr#24
            tst ip,ip
            movne r3,r8
            movne r4,r9
            movne r5,r10
            movne r6,r11
            movne r7,r0
            adds r8,r3,#5
            adcs r9,r4,#0
            adcs r10,r5,#0
            adcs r11,r6,#0
            adc r0,r7,#0
            tst r0,#4
            movne r3,r8
            ldr r8,[r2,#0]
            movne r4,r9
            ldr r9,[r2,#4]
            movne r5,r10
            ldr r10,[r2,#8]
            movne r6,r11
            ldr r11,[r2,#12]
            adds r3,r3,r8
            adcs r4,r4,r9
            adcs r5,r5,r10
            adc r6,r6,r11
            strb r3,[r1,#0]
            mov r3,r3,lsr#8
            strb r4,[r1,#4]
            mov r4,r4,lsr#8
            strb r5,[r1,#8]
            mov r5,r5,lsr#8
            strb r6,[r1,#12]
            mov r6,r6,lsr#8
            strb r3,[r1,#1]
            mov r3,r3,lsr#8
            strb r4,[r1,#5]
            mov r4,r4,lsr#8
            strb r5,[r1,#9]
            mov r5,r5,lsr#8
            strb r6,[r1,#13]
            mov r6,r6,lsr#8
            strb r3,[r1,#2]
            mov r3,r3,lsr#8
            strb r4,[r1,#6]
            mov r4,r4,lsr#8
            strb r5,[r1,#10]
            mov r5,r5,lsr#8
            strb r6,[r1,#14]
            mov r6,r6,lsr#8
            strb r3,[r1,#3]
            strb r4,[r1,#7]
            strb r5,[r1,#11]
            strb r6,[r1,#15]
            ldmia sp!,{{r6,r9,r11,lr}}
        "#,
            inout("r0") ctx => _,
            inout("r1") output => _,
            inout("r2") pad => _,
            out("r3") _, out("r4") _, out("r5") _,
            out("r7") _, out("r8") _, out("r10") _, out("r12") _,
        );
    }
}
