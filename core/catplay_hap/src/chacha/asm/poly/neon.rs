//! ARM NEON processes four Poly1305 blocks together using precomputed powers of r.
//! Short inputs and partial blocks use the scalar routine with the same accumulator.

use core::arch::asm;

/// The scalar context occupies ten words. Two padding words align the four key powers.
#[derive(Clone)]
#[repr(align(16))]
pub(super) struct State {
    ctx: [u32; 52],
    pad: [u32; 4],
}

impl State {
    pub(super) fn new(key: &[u8; 32]) -> Self {
        let scalar = super::arm::State::new(key);
        let mut ctx = [0; 52];
        ctx[..10].copy_from_slice(&scalar.ctx);
        ctx[12] = u32::MAX; // A 26-bit limb cannot equal this marker for uninitialized powers.
        Self { ctx, pad: scalar.pad }
    }

    pub(super) fn blocks(&mut self, input: &[u8], partial: bool) {
        debug_assert_eq!(input.len() % 16, 0);
        debug_assert!(!partial || input.len() == 16);
        if input.is_empty() {
            return;
        }
        // SAFETY: context is aligned and input holds complete blocks. Scalar
        // and NEON routines accept the same radix-tagged context. A partial
        // block takes only the scalar path, with its implicit high bit clear.
        unsafe {
            if input.len() < 64 || partial {
                super::arm::blocks(self.ctx.as_mut_ptr(), input.as_ptr(), input.len(), u32::from(!partial));
            } else {
                blocks(self.ctx.as_mut_ptr(), input.as_ptr(), input.len());
            }
        }
    }

    pub(super) fn finalize(self) -> [u8; 16] {
        let mut tag = [0; 16];
        // SAFETY: context/pad are aligned and output holds sixteen bytes;
        // the scalar finalizer reads the radix flag before reducing the accumulator.
        unsafe {
            super::arm::emit(self.ctx.as_ptr(), tag.as_mut_ptr(), self.pad.as_ptr());
        }
        tag
    }
}

#[repr(align(16))]
struct Zeros([u32; 16]);

/// # Safety
/// `ctx` points to the 52 readable and writable words of a 16-byte-aligned `State::ctx`.
/// `input` addresses `len` readable bytes; `len >= 64` and is a multiple of 16.
#[inline]
unsafe fn blocks(ctx: *mut u32, input: *const u8, len: usize) {
    // Inactive lanes read from this aligned zero block at the end of the input.
    let zeros = Zeros([0; 16]);
    // r6 is LLVM's reserved base register. Preserve it and lr internally;
    // d8-d15 are preserved per AAPCS. The stack remains 8-byte aligned.
    unsafe {
        asm!(r#"
            ldr ip,[r0,#36]
            stmdb sp!,{{r6,lr}}
            vstmdb sp!,{{d8-d15}}
            tst ip,ip
            bne 2f
            stmdb sp!,{{r1-r3,lr}}
            bl 9f
            ldr r4,[r0,#0]
            ldr r5,[r0,#4]
            ldr r6,[r0,#8]
            ldr r7,[r0,#12]
            ldr ip,[r0,#16]
            and r2,r4,#0x03ffffff
            mov r3,r4,lsr#26
            veor d10,d10,d10
            mov r4,r5,lsr#20
            orr r3,r3,r5,lsl#6
            veor d12,d12,d12
            mov r5,r6,lsr#14
            orr r4,r4,r6,lsl#12
            veor d14,d14,d14
            mov r6,r7,lsr#8
            orr r5,r5,r7,lsl#18
            veor d16,d16,d16
            and r3,r3,#0x03ffffff
            orr r6,r6,ip,lsl#24
            veor d18,d18,d18
            and r4,r4,#0x03ffffff
            mov r1,#1
            and r5,r5,#0x03ffffff
            str r1,[r0,#36]
            vmov.32 d10[0],r2
            vmov.32 d12[0],r3
            vmov.32 d14[0],r4
            vmov.32 d16[0],r5
            vmov.32 d18[0],r6
            mov r5,r8
            ldmia sp!,{{r1-r3,lr}}
            b 3f
            2: @ load an existing radix-26 accumulator
            veor d10,d10,d10
            veor d12,d12,d12
            veor d14,d14,d14
            veor d16,d16,d16
            veor d18,d18,d18
            vld4.32 {{d10[0],d12[0],d14[0],d16[0]}},[r0]!
            mov r5,r8
            vld1.32 {{d18[0]}},[r0]
            sub r0,r0,#16
            3: @ accumulator loaded; handle an odd leading block
            add r4,r1,#32
            mov r3,r3,lsl#24
            tst r2,#31
            beq 4f
            vld4.32 {{d20[0],d22[0],d24[0],d26[0]}},[r1]!
            vmov.32 d28[0],r3
            sub r2,r2,#16
            add r4,r1,#32
            vsri.u32 d28,d26,#8
            vshl.u32 d26,d26,#18
            vsri.u32 d26,d24,#14
            vshl.u32 d24,d24,#12
            vadd.i32 d29,d28,d18
            vbic.i32 d26,#0xfc000000
            vsri.u32 d24,d22,#20
            vshl.u32 d22,d22,#6
            vbic.i32 d24,#0xfc000000
            vsri.u32 d22,d20,#26
            vadd.i32 d27,d26,d16
            vbic.i32 d20,#0xfc000000
            vbic.i32 d22,#0xfc000000
            vadd.i32 d25,d24,d14
            vadd.i32 d21,d20,d10
            vadd.i32 d23,d22,d12
            mov r7,r5
            add r6,r0,#48
            cmp r2,r2
            b 7f
            4: @ load paired input lanes
            subs r2,r2,#64
            movlo r4,r5
            vmov.i32 q14,#1<<24
            vld4.32 {{d20,d22,d24,d26}},[r1]
            add r1,r1,#64
            vld4.32 {{d21,d23,d25,d27}},[r4]
            add r4,r4,#64
            addhi r7,r0,#(48+1*9*4)
            addhi r6,r0,#(48+3*9*4)
            vsri.u32 q14,q13,#8
            vshl.u32 q13,q13,#18
            vsri.u32 q13,q12,#14
            vshl.u32 q12,q12,#12
            vbic.i32 q13,#0xfc000000
            vsri.u32 q12,q11,#20
            vshl.u32 q11,q11,#6
            vbic.i32 q12,#0xfc000000
            vsri.u32 q11,q10,#26
            vbic.i32 q10,#0xfc000000
            vbic.i32 q11,#0xfc000000
            bls 6f
            vld4.32 {{d0[1],d1[1],d2[1],d3[1]}},[r7]!
            vld4.32 {{d0[0],d1[0],d2[0],d3[0]}},[r6]!
            vld4.32 {{d4[1],d5[1],d6[1],d7[1]}},[r7]!
            vld4.32 {{d4[0],d5[0],d6[0],d7[0]}},[r6]!
            b 5f
            5: @ four-block multiplication and interleaved lazy reduction
            vadd.i32 d24,d24,d14
            vmull.u32 q7,d25,d0[1]
            vadd.i32 d20,d20,d10
            vmull.u32 q5,d21,d0[1]
            vadd.i32 d26,d26,d16
            vmull.u32 q8,d27,d0[1]
            vmlal.u32 q7,d23,d1[1]
            vadd.i32 d22,d22,d12
            vmull.u32 q6,d23,d0[1]
            vadd.i32 d28,d28,d18
            vmull.u32 q9,d29,d0[1]
            subs r2,r2,#64
            vmlal.u32 q5,d29,d2[1]
            movlo r4,r5
            vmlal.u32 q8,d25,d1[1]
            vld1.32 {{d8[1]}},[r7,:32]
            vmlal.u32 q6,d21,d1[1]
            vmlal.u32 q9,d27,d1[1]
            vmlal.u32 q5,d27,d4[1]
            vmlal.u32 q8,d23,d3[1]
            vmlal.u32 q9,d25,d3[1]
            vmlal.u32 q6,d29,d4[1]
            vmlal.u32 q7,d21,d3[1]
            vmlal.u32 q8,d21,d5[1]
            vmlal.u32 q5,d25,d6[1]
            vmlal.u32 q9,d23,d5[1]
            vmlal.u32 q6,d27,d6[1]
            vmlal.u32 q7,d29,d6[1]
            vmlal.u32 q8,d29,d8[1]
            vmlal.u32 q5,d23,d8[1]
            vmlal.u32 q9,d21,d7[1]
            vmlal.u32 q6,d25,d8[1]
            vmlal.u32 q7,d27,d8[1]
            vld4.32 {{d21,d23,d25,d27}},[r4]
            add r4,r4,#64
            vmlal.u32 q8,d26,d0[0]
            vmlal.u32 q5,d20,d0[0]
            vmlal.u32 q9,d28,d0[0]
            vmlal.u32 q6,d22,d0[0]
            vmlal.u32 q7,d24,d0[0]
            vld1.32 {{d8[0]}},[r6,:32]
            vmlal.u32 q8,d24,d1[0]
            vmlal.u32 q5,d28,d2[0]
            vmlal.u32 q9,d26,d1[0]
            vmlal.u32 q6,d20,d1[0]
            vmlal.u32 q7,d22,d1[0]
            vmlal.u32 q8,d22,d3[0]
            vmlal.u32 q5,d26,d4[0]
            vmlal.u32 q9,d24,d3[0]
            vmlal.u32 q6,d28,d4[0]
            vmlal.u32 q7,d20,d3[0]
            vmlal.u32 q8,d20,d5[0]
            vmlal.u32 q5,d24,d6[0]
            vmlal.u32 q9,d22,d5[0]
            vmlal.u32 q6,d26,d6[0]
            vmlal.u32 q8,d28,d8[0]
            vmlal.u32 q7,d28,d6[0]
            vmlal.u32 q5,d22,d8[0]
            vmlal.u32 q9,d20,d7[0]
            vmov.i32 q14,#1<<24
            vmlal.u32 q6,d24,d8[0]
            vmlal.u32 q7,d26,d8[0]
            vld4.32 {{d20,d22,d24,d26}},[r1]
            add r1,r1,#64
            vshr.u64 q15,q8,#26
            vmovn.i64 d16,q8
            vshr.u64 q4,q5,#26
            vmovn.i64 d10,q5
            vadd.i64 q9,q9,q15
            vbic.i32 d16,#0xfc000000
            vsri.u32 q14,q13,#8
            vadd.i64 q6,q6,q4
            vshl.u32 q13,q13,#18
            vbic.i32 d10,#0xfc000000
            vshrn.u64 d30,q9,#26
            vmovn.i64 d18,q9
            vshr.u64 q4,q6,#26
            vmovn.i64 d12,q6
            vadd.i64 q7,q7,q4
            vsri.u32 q13,q12,#14
            vbic.i32 d18,#0xfc000000
            vshl.u32 q12,q12,#12
            vbic.i32 d12,#0xfc000000
            vadd.i32 d10,d10,d30
            vshl.u32 d30,d30,#2
            vbic.i32 q13,#0xfc000000
            vshrn.u64 d8,q7,#26
            vmovn.i64 d14,q7
            vaddl.u32 q5,d10,d30
            vsri.u32 q12,q11,#20
            vadd.i32 d16,d16,d8
            vshl.u32 q11,q11,#6
            vbic.i32 d14,#0xfc000000
            vbic.i32 q12,#0xfc000000
            vshrn.u64 d30,q5,#26
            vmovn.i64 d10,q5
            vsri.u32 q11,q10,#26
            vbic.i32 q10,#0xfc000000
            vshr.u32 d8,d16,#26
            vbic.i32 d16,#0xfc000000
            vbic.i32 d10,#0xfc000000
            vadd.i32 d12,d12,d30
            vadd.i32 d18,d18,d8
            vbic.i32 q11,#0xfc000000
            bhi 5b
            6: @ finish the loaded pairs
            add r7,r0,#(48+0*9*4)
            add r6,r0,#(48+1*9*4)
            adds r2,r2,#32
            movne r2,#0
            bne 7f
            vadd.i32 d25,d24,d14
            vadd.i32 d21,d20,d10
            vadd.i32 d27,d26,d16
            vadd.i32 d23,d22,d12
            vadd.i32 d29,d28,d18
            7: @ multiply the final lanes by the appropriate key powers
            vld4.32 {{d0[1],d1[1],d2[1],d3[1]}},[r7]!
            vld4.32 {{d0[0],d1[0],d2[0],d3[0]}},[r6]!
            vadd.i32 d24,d24,d14
            vmull.u32 q7,d25,d0
            vadd.i32 d20,d20,d10
            vmull.u32 q5,d21,d0
            vadd.i32 d26,d26,d16
            vmull.u32 q8,d27,d0
            vadd.i32 d22,d22,d12
            vmull.u32 q6,d23,d0
            vadd.i32 d28,d28,d18
            vmull.u32 q9,d29,d0
            vmlal.u32 q5,d29,d2
            vld4.32 {{d4[1],d5[1],d6[1],d7[1]}},[r7]!
            vmlal.u32 q8,d25,d1
            vld4.32 {{d4[0],d5[0],d6[0],d7[0]}},[r6]!
            vmlal.u32 q6,d21,d1
            vmlal.u32 q9,d27,d1
            vmlal.u32 q7,d23,d1
            vmlal.u32 q8,d23,d3
            vld1.32 {{d8[1]}},[r7,:32]
            vmlal.u32 q5,d27,d4
            vld1.32 {{d8[0]}},[r6,:32]
            vmlal.u32 q9,d25,d3
            vmlal.u32 q6,d29,d4
            vmlal.u32 q7,d21,d3
            vmlal.u32 q8,d21,d5
            addne r7,r0,#(48+2*9*4)
            vmlal.u32 q5,d25,d6
            addne r6,r0,#(48+3*9*4)
            vmlal.u32 q9,d23,d5
            vmlal.u32 q6,d27,d6
            vmlal.u32 q7,d29,d6
            vmlal.u32 q8,d29,d8
            vorn q0,q0,q0
            vmlal.u32 q5,d23,d8
            vshr.u64 q0,q0,#38
            vmlal.u32 q9,d21,d7
            vmlal.u32 q6,d25,d8
            vmlal.u32 q7,d27,d8
            beq 8f
            vld4.32 {{d0[1],d1[1],d2[1],d3[1]}},[r7]!
            vld4.32 {{d0[0],d1[0],d2[0],d3[0]}},[r6]!
            vmlal.u32 q7,d24,d0
            vmlal.u32 q5,d20,d0
            vmlal.u32 q8,d26,d0
            vmlal.u32 q6,d22,d0
            vmlal.u32 q9,d28,d0
            vmlal.u32 q5,d28,d2
            vld4.32 {{d4[1],d5[1],d6[1],d7[1]}},[r7]!
            vmlal.u32 q8,d24,d1
            vld4.32 {{d4[0],d5[0],d6[0],d7[0]}},[r6]!
            vmlal.u32 q6,d20,d1
            vmlal.u32 q9,d26,d1
            vmlal.u32 q7,d22,d1
            vmlal.u32 q8,d22,d3
            vld1.32 {{d8[1]}},[r7,:32]
            vmlal.u32 q5,d26,d4
            vld1.32 {{d8[0]}},[r6,:32]
            vmlal.u32 q9,d24,d3
            vmlal.u32 q6,d28,d4
            vmlal.u32 q7,d20,d3
            vmlal.u32 q8,d20,d5
            vmlal.u32 q5,d24,d6
            vmlal.u32 q9,d22,d5
            vmlal.u32 q6,d26,d6
            vmlal.u32 q7,d28,d6
            vmlal.u32 q8,d28,d8
            vorn q0,q0,q0
            vmlal.u32 q5,d22,d8
            vshr.u64 q0,q0,#38
            vmlal.u32 q9,d20,d7
            vmlal.u32 q6,d24,d8
            vmlal.u32 q7,d26,d8
            8: @ horizontal addition and full accumulator reduction
            vadd.i64 d16,d16,d17
            vadd.i64 d10,d10,d11
            vadd.i64 d18,d18,d19
            vadd.i64 d12,d12,d13
            vadd.i64 d14,d14,d15
            vshr.u64 q15,q8,#26
            vand.i64 q8,q8,q0
            vshr.u64 q4,q5,#26
            vand.i64 q5,q5,q0
            vadd.i64 q9,q9,q15
            vadd.i64 q6,q6,q4
            vshr.u64 q15,q9,#26
            vand.i64 q9,q9,q0
            vshr.u64 q4,q6,#26
            vand.i64 q6,q6,q0
            vadd.i64 q7,q7,q4
            vadd.i64 q5,q5,q15
            vshl.u64 q15,q15,#2
            vshr.u64 q4,q7,#26
            vand.i64 q7,q7,q0
            vadd.i64 q5,q5,q15
            vadd.i64 q8,q8,q4
            vshr.u64 q15,q5,#26
            vand.i64 q5,q5,q0
            vshr.u64 q4,q8,#26
            vand.i64 q8,q8,q0
            vadd.i64 q6,q6,q15
            vadd.i64 q9,q9,q4
            cmp r2,#0
            bne 4b
            vst4.32 {{d10[0],d12[0],d14[0],d16[0]}},[r0]!
            vst1.32 {{d18[0]}},[r0]
            vldmia sp!,{{d8-d15}}
            ldmia sp!,{{r6,lr}}
            b 13f
            9: @ initialize cached r, r^2, r^3, r^4 powers if needed
            ldr r3,[r0,#48]
            cmp r3,#-1
            bne 12f
            ldr r4,[r0,#20]
            ldr r5,[r0,#24]
            ldr r6,[r0,#28]
            ldr r7,[r0,#32]
            and r2,r4,#0x03ffffff
            mov r3,r4,lsr#26
            mov r4,r5,lsr#20
            orr r3,r3,r5,lsl#6
            mov r5,r6,lsr#14
            orr r4,r4,r6,lsl#12
            mov r6,r7,lsr#8
            orr r5,r5,r7,lsl#18
            and r3,r3,#0x03ffffff
            and r4,r4,#0x03ffffff
            and r5,r5,#0x03ffffff
            vdup.32 d0,r2
            add r2,r3,r3,lsl#2
            vdup.32 d1,r3
            add r3,r4,r4,lsl#2
            vdup.32 d2,r2
            vdup.32 d3,r4
            add r4,r5,r5,lsl#2
            vdup.32 d4,r3
            vdup.32 d5,r5
            add r5,r6,r6,lsl#2
            vdup.32 d6,r4
            vdup.32 d7,r6
            vdup.32 d8,r5
            mov r5,#2
            10: @ square key powers and defer full carry propagation
            vmull.u32 q5,d0,d0[1]
            vmull.u32 q6,d1,d0[1]
            vmull.u32 q7,d3,d0[1]
            vmull.u32 q8,d5,d0[1]
            vmull.u32 q9,d7,d0[1]
            vmlal.u32 q5,d7,d2[1]
            vmlal.u32 q6,d0,d1[1]
            vmlal.u32 q7,d1,d1[1]
            vmlal.u32 q8,d3,d1[1]
            vmlal.u32 q9,d5,d1[1]
            vmlal.u32 q5,d5,d4[1]
            vmlal.u32 q6,d7,d4[1]
            vmlal.u32 q8,d1,d3[1]
            vmlal.u32 q7,d0,d3[1]
            vmlal.u32 q9,d3,d3[1]
            vmlal.u32 q5,d3,d6[1]
            vmlal.u32 q8,d0,d5[1]
            vmlal.u32 q6,d5,d6[1]
            vmlal.u32 q7,d7,d6[1]
            vmlal.u32 q9,d1,d5[1]
            vmlal.u32 q8,d7,d8[1]
            vmlal.u32 q5,d1,d8[1]
            vmlal.u32 q6,d3,d8[1]
            vmlal.u32 q7,d5,d8[1]
            vmlal.u32 q9,d0,d7[1]
            vshr.u64 q15,q8,#26
            vmovn.i64 d16,q8
            vshr.u64 q4,q5,#26
            vmovn.i64 d10,q5
            vadd.i64 q9,q9,q15
            vbic.i32 d16,#0xfc000000
            vadd.i64 q6,q6,q4
            vbic.i32 d10,#0xfc000000
            vshrn.u64 d30,q9,#26
            vmovn.i64 d18,q9
            vshr.u64 q4,q6,#26
            vmovn.i64 d12,q6
            vadd.i64 q7,q7,q4
            vbic.i32 d18,#0xfc000000
            vbic.i32 d12,#0xfc000000
            vadd.i32 d10,d10,d30
            vshl.u32 d30,d30,#2
            vshrn.u64 d8,q7,#26
            vmovn.i64 d14,q7
            vadd.i32 d10,d10,d30
            vadd.i32 d16,d16,d8
            vbic.i32 d14,#0xfc000000
            vshr.u32 d30,d10,#26
            vbic.i32 d10,#0xfc000000
            vshr.u32 d8,d16,#26
            vbic.i32 d16,#0xfc000000
            vadd.i32 d12,d12,d30
            vadd.i32 d18,d18,d8
            subs r5,r5,#1
            beq 11f
            add r6,r0,#(48+0*9*4)
            add r7,r0,#(48+1*9*4)
            vtrn.32 d0,d10
            vtrn.32 d3,d14
            vtrn.32 d5,d16
            vtrn.32 d1,d12
            vtrn.32 d7,d18
            vshl.u32 d4,d3,#2
            vshl.u32 d6,d5,#2
            vshl.u32 d2,d1,#2
            vshl.u32 d8,d7,#2
            vadd.i32 d4,d4,d3
            vadd.i32 d2,d2,d1
            vadd.i32 d6,d6,d5
            vadd.i32 d8,d8,d7
            vst4.32 {{d0[0],d1[0],d2[0],d3[0]}},[r6]!
            vst4.32 {{d0[1],d1[1],d2[1],d3[1]}},[r7]!
            vst4.32 {{d4[0],d5[0],d6[0],d7[0]}},[r6]!
            vst4.32 {{d4[1],d5[1],d6[1],d7[1]}},[r7]!
            vst1.32 {{d8[0]}},[r6,:32]
            vst1.32 {{d8[1]}},[r7,:32]
            b 10b
            11: @ store r^3 and r^4
            add r6,r0,#(48+2*4*9)
            add r7,r0,#(48+3*4*9)
            vmov d0,d10
            vshl.u32 d2,d12,#2
            vmov d1,d12
            vshl.u32 d4,d14,#2
            vmov d3,d14
            vshl.u32 d6,d16,#2
            vmov d5,d16
            vshl.u32 d8,d18,#2
            vmov d7,d18
            vadd.i32 d2,d2,d12
            vadd.i32 d4,d4,d14
            vadd.i32 d6,d6,d16
            vadd.i32 d8,d8,d18
            vst4.32 {{d0[0],d1[0],d2[0],d3[0]}},[r6]!
            vst4.32 {{d0[1],d1[1],d2[1],d3[1]}},[r7]!
            vst4.32 {{d4[0],d5[0],d6[0],d7[0]}},[r6]!
            vst4.32 {{d4[1],d5[1],d6[1],d7[1]}},[r7]!
            vst1.32 {{d8[0]}},[r6]
            vst1.32 {{d8[1]}},[r7]
            12: @ return from local key setup
            bx lr
            13: @ all stack and preserved registers restored
        "#,
            inout("r0") ctx => _,
            inout("r1") input => _,
            inout("r2") len => _,
            inout("r3") 1u32 => _,
            in("r8") zeros.0.as_ptr(),
            out("r4") _, out("r5") _, out("r7") _, out("r12") _,
            out("q0") _, out("q1") _, out("q2") _, out("q3") _,
            out("q8") _, out("q9") _, out("q10") _, out("q11") _,
            out("q12") _, out("q13") _, out("q14") _, out("q15") _,
        );
    }
}
