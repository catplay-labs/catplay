//! Run eight ChaCha blocks in YMM registers while integer multiplies
//! authenticate the previous ciphertext on TX or the current input on RX.

use core::arch::asm;

use super::Direction;

#[repr(C, align(16))]
struct Context {
    key: [u8; 32],
    counter: u32,
    nonce: [u8; 12],
}

#[inline]
pub(super) fn xcrypt(direction: Direction, key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
    let mut ctx = Context {
        key: *key,
        counter: 0,
        nonce: *nonce,
    };
    // SAFETY: this module requires AVX2 and BMI2. The caller checked the counter
    // limit. The only writable ranges are the exclusive payload and ctx.key[..16].
    // The kernel accepts unaligned data and AAD, including empty slices.
    unsafe {
        crypt(
            data.as_mut_ptr(),
            usize::from(direction == Direction::Decrypt),
            data.len(),
            aad.as_ptr(),
            aad.len(),
            &mut ctx,
        );
    }
    *ctx.key.first_chunk().unwrap()
}

// Keep the kernel out of line so callers share one copy of the large asm block.
#[inline(never)]
unsafe fn crypt(data: *mut u8, decrypt: usize, len: usize, aad: *const u8, aad_len: usize, ctx: *mut Context) {
    // SAFETY: the caller provides the required CPU features and valid buffers.
    // The block restores RSP and SysV callee-saved registers on both exits.
    // Its only calls are to a local AAD helper and cannot unwind.
    unsafe {
        asm!(
            r#"
// Fold the top limbs using 2^130 = 5 modulo p. Return h in r10:r11:r12.
.macro hap_poly_reduce
	movq	%r13,%r10
	movq	%r14,%r11
	movq	%r15,%r12
	andq	$(3),%r12
	movq	%r15,%r13
	andq	$-4,%r13
	movq	%r9,%r14
	shrdq	$(2),%r9,%r15
	shrq	$(2),%r9
	addq	%r13,%r15
	adcq	%r14,%r9
	addq	%r15,%r10
	adcq	%r9,%r11
	adcq	$(0),%r12
.endm

// Multiply the accumulator by the clamped r and reduce.
.macro hap_poly_mul
	movq	0(%rbp),%rax
	movq	%rax,%r15
	mulq	%r10
	movq	%rax,%r13
	movq	%rdx,%r14
	movq	0(%rbp),%rax
	mulq	%r11
	imulq	%r12,%r15
	addq	%rax,%r14
	adcq	%rdx,%r15
	movq	8(%rbp),%rax
	movq	%rax,%r9
	mulq	%r10
	addq	%rax,%r14
	adcq	$(0),%rdx
	movq	%rdx,%r10
	movq	8(%rbp),%rax
	mulq	%r11
	addq	%rax,%r15
	adcq	$(0),%rdx
	imulq	%r12,%r9
	addq	%r10,%r15
	adcq	%rdx,%r9
	hap_poly_reduce
.endm

// BMI2 multiply and reduce, leaving the carry flag available between products.
.macro hap_poly_mulx
	movq	0(%rbp),%rdx
	movq	%rdx,%r15
	mulxq	%r10,%r13,%r14
	mulxq	%r11,%rax,%rdx
	imulq	%r12,%r15
	addq	%rax,%r14
	adcq	%rdx,%r15
	movq	8(%rbp),%rdx
	mulxq	%r10,%r10,%rax
	addq	%r10,%r14
	mulxq	%r11,%r11,%r9
	adcq	%r11,%r15
	adcq	$(0),%r9
	imulq	%r12,%rdx
	addq	%rax,%r15
	adcq	%rdx,%r9
	hap_poly_reduce
.endm

// One ChaCha round on two blocks. YMM3 is the shift temporary.
.macro hap_chacha_round a, b, c, d
	vpaddd	\b,\a,\a
	vpxor	\a,\d,\d
	vpshufb	202b(%rip),\d,\d
	vpaddd	\d,\c,\c
	vpxor	\c,\b,\b
	vpsrld	$(20),\b,%ymm3
	vpslld	$(12),\b,\b
	vpxor	%ymm3,\b,\b
	vpaddd	\b,\a,\a
	vpxor	\a,\d,\d
	vpshufb	201b(%rip),\d,\d
	vpaddd	\d,\c,\c
	vpxor	\c,\b,\b
	vpslld	$(7),\b,%ymm3
	vpsrld	$(25),\b,\b
	vpxor	%ymm3,\b,\b
.endm

// Set up four pairs of states, advancing the counter by eight blocks.
.macro hap_init_eight
	vmovdqa	200b(%rip),%ymm0
	vmovdqa	64(%rbp),%ymm4
	vmovdqa	96(%rbp),%ymm8
	vmovdqa	%ymm0,%ymm1
	vmovdqa	%ymm4,%ymm5
	vmovdqa	%ymm8,%ymm9
	vmovdqa	%ymm0,%ymm2
	vmovdqa	%ymm4,%ymm6
	vmovdqa	%ymm8,%ymm10
	vmovdqa	%ymm0,%ymm3
	vmovdqa	%ymm4,%ymm7
	vmovdqa	%ymm8,%ymm11
	vmovdqa	205b(%rip),%ymm12
	vpaddd	160(%rbp),%ymm12,%ymm15
	vpaddd	%ymm15,%ymm12,%ymm14
	vpaddd	%ymm14,%ymm12,%ymm13
	vpaddd	%ymm13,%ymm12,%ymm12
	vmovdqa	%ymm15,256(%rbp)
	vmovdqa	%ymm14,224(%rbp)
	vmovdqa	%ymm13,192(%rbp)
	vmovdqa	%ymm12,160(%rbp)
.endm

// Numeric local labels let LLVM duplicate this asm block.
	testq	%rsi,%rsi
	movq	%rdi,%rsi
	jnz	300f
	jmp	400f

// Constants used by both directions.
.balign 64

// chacha20_consts
200:
.byte	'e','x','p','a','n','d',' ','3','2','-','b','y','t','e',' ','k'
.byte	'e','x','p','a','n','d',' ','3','2','-','b','y','t','e',' ','k'

// rol8
201:
.byte	3,0,1,2, 7,4,5,6, 11,8,9,10, 15,12,13,14
.byte	3,0,1,2, 7,4,5,6, 11,8,9,10, 15,12,13,14

// rol16
202:
.byte	2,3,0,1, 6,7,4,5, 10,11,8,9, 14,15,12,13
.byte	2,3,0,1, 6,7,4,5, 10,11,8,9, 14,15,12,13

// avx2_init
203:
.long	0,0,0,0

// sse_inc
204:
.long	1,0,0,0

// avx2_inc
205:
.long	2,0,0,0,2,0,0,0

// clamp
206:
.quad	0x0FFFFFFC0FFFFFFF, 0x0FFFFFFC0FFFFFFC
.quad	0xFFFFFFFFFFFFFFFF, 0xFFFFFFFFFFFFFFFF
.balign 16

// and_masks
207:
.byte	0xff,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0xff,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0xff,0xff,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0x00,0x00,0x00,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0x00,0x00,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0x00,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0x00,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0x00,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0x00,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0x00
.byte	0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff,0xff

// Authenticate AAD, padding a partial block with zeroes.
.balign 64

// poly_hash_ad
208:
	xorq	%r10,%r10
	xorq	%r11,%r11
	xorq	%r12,%r12
	cmpq	$13,%r8
	jne	210f

// poly_fast_tls_ad
209:
	movq	(%rcx),%r10
	movq	5(%rcx),%r11
	shrq	$24,%r11
	movq	$1,%r12
	hap_poly_mul
	ret

// hash_ad_loop
210:
	cmpq	$16,%r8
	jb	211f
	addq	0(%rcx),%r10
	adcq	8(%rcx),%r11
	adcq	$1,%r12
	hap_poly_mul
	leaq	16(%rcx),%rcx
	subq	$16,%r8
	jmp	210b

// hash_ad_tail
211:
	cmpq	$0,%r8
	je	213f
	xorq	%r13,%r13
	xorq	%r14,%r14
	xorq	%r15,%r15
	addq	%r8,%rcx

// hash_ad_tail_loop
212:
	shldq	$8,%r13,%r14
	shlq	$8,%r13
	movzbq	-1(%rcx),%r15
	xorq	%r15,%r13
	decq	%rcx
	decq	%r8
	jne	212b
	addq	%r13,%r10
	adcq	%r14,%r11
	adcq	$1,%r12
	hap_poly_mul

// hash_ad_done
213:
	ret

// Decrypt and authenticate in place.
.balign 64

// open
300:
	pushq	%rbp
	pushq	%rbx
	pushq	%r12
	pushq	%r13
	pushq	%r14
	pushq	%r15
	pushq	%r9
	subq	$320,%rsp
	leaq	32(%rsp),%rbp
	andq	$-32,%rbp
	movq	%rdx,%rbx
	movq	%r8,32(%rbp)
	movq	%rbx,40(%rbp)
	vzeroupper
	vmovdqa	200b(%rip),%ymm0
	vbroadcasti128	0(%r9),%ymm4
	vbroadcasti128	16(%r9),%ymm8
	vbroadcasti128	32(%r9),%ymm12
	vpaddd	203b(%rip),%ymm12,%ymm12
	cmpq	$192,%rbx
	jbe	326f
	cmpq	$320,%rbx
	jbe	332f
	vmovdqa	%ymm4,64(%rbp)
	vmovdqa	%ymm8,96(%rbp)
	vmovdqa	%ymm12,160(%rbp)
	movq	$10,%r10

// open_avx2_init_rounds
301:
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	decq	%r10
	jne	301b
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm3
	vpand	206b(%rip),%ymm3,%ymm3
	vmovdqa	%ymm3,0(%rbp)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm4
	movq	%r8,%r8
	call	208b
	xorq	%rcx,%rcx

// open_avx2_init_hash
302:
	addq	0(%rsi,%rcx,1),%r10
	adcq	8(%rsi,%rcx,1),%r11
	adcq	$1,%r12
	hap_poly_mul
	addq	$16,%rcx
	cmpq	$64,%rcx
	jne	302b
	vpxor	0(%rsi),%ymm0,%ymm0
	vpxor	32(%rsi),%ymm4,%ymm4
	vmovdqu	%ymm0,0(%rdi)
	vmovdqu	%ymm4,32(%rdi)
	leaq	64(%rsi),%rsi
	leaq	64(%rdi),%rdi
	subq	$64,%rbx

// open_avx2_main_loop
303:
	cmpq	$512,%rbx
	jb	305f
	hap_init_eight
	xorq	%rcx,%rcx

// open_avx2_main_loop_rounds
304:
	addq	0(%rsi,%rcx,1),%r10
	adcq	8(%rsi,%rcx,1),%r11
	adcq	$1,%r12
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	movq	0(%rbp),%rdx
	movq	%rdx,%r15
	mulxq	%r10,%r13,%r14
	mulxq	%r11,%rax,%rdx
	imulq	%r12,%r15
	addq	%rax,%r14
	adcq	%rdx,%r15
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	movq	8(%rbp),%rdx
	mulxq	%r10,%r10,%rax
	addq	%r10,%r14
	mulxq	%r11,%r11,%r9
	adcq	%r11,%r15
	adcq	$0,%r9
	imulq	%r12,%rdx
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	addq	%rax,%r15
	adcq	%rdx,%r9
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	hap_poly_reduce
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	addq	16(%rsi,%rcx,1),%r10
	adcq	24(%rsi,%rcx,1),%r11
	adcq	$1,%r12
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	movq	0(%rbp),%rdx
	movq	%rdx,%r15
	mulxq	%r10,%r13,%r14
	mulxq	%r11,%rax,%rdx
	imulq	%r12,%r15
	addq	%rax,%r14
	adcq	%rdx,%r15
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$4,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$12,%ymm15,%ymm15,%ymm15
	vpalignr	$4,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$12,%ymm14,%ymm14,%ymm14
	movq	8(%rbp),%rdx
	mulxq	%r10,%r10,%rax
	addq	%r10,%r14
	mulxq	%r11,%r11,%r9
	adcq	%r11,%r15
	adcq	$0,%r9
	imulq	%r12,%rdx
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	addq	%rax,%r15
	adcq	%rdx,%r9
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	hap_poly_reduce
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	addq	32(%rsi,%rcx,1),%r10
	adcq	40(%rsi,%rcx,1),%r11
	adcq	$1,%r12
	leaq	48(%rcx),%rcx
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	movq	0(%rbp),%rdx
	movq	%rdx,%r15
	mulxq	%r10,%r13,%r14
	mulxq	%r11,%rax,%rdx
	imulq	%r12,%r15
	addq	%rax,%r14
	adcq	%rdx,%r15
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	movq	8(%rbp),%rdx
	mulxq	%r10,%r10,%rax
	addq	%r10,%r14
	mulxq	%r11,%r11,%r9
	adcq	%r11,%r15
	adcq	$0,%r9
	imulq	%r12,%rdx
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	addq	%rax,%r15
	adcq	%rdx,%r9
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$12,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$4,%ymm15,%ymm15,%ymm15
	vpalignr	$12,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$4,%ymm14,%ymm14,%ymm14
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	hap_poly_reduce
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	cmpq	$60*8,%rcx
	jne	304b
	vpaddd	200b(%rip),%ymm3,%ymm3
	vpaddd	64(%rbp),%ymm7,%ymm7
	vpaddd	96(%rbp),%ymm11,%ymm11
	vpaddd	256(%rbp),%ymm15,%ymm15
	vpaddd	200b(%rip),%ymm2,%ymm2
	vpaddd	64(%rbp),%ymm6,%ymm6
	vpaddd	96(%rbp),%ymm10,%ymm10
	vpaddd	224(%rbp),%ymm14,%ymm14
	vpaddd	200b(%rip),%ymm1,%ymm1
	vpaddd	64(%rbp),%ymm5,%ymm5
	vpaddd	96(%rbp),%ymm9,%ymm9
	vpaddd	192(%rbp),%ymm13,%ymm13
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vmovdqa	%ymm0,128(%rbp)
	addq	480(%rsi),%r10
	adcq	488(%rsi),%r11
	adcq	$1,%r12
	vperm2i128	$0x02,%ymm3,%ymm7,%ymm0
	vperm2i128	$0x13,%ymm3,%ymm7,%ymm7
	vperm2i128	$0x02,%ymm11,%ymm15,%ymm3
	vperm2i128	$0x13,%ymm11,%ymm15,%ymm11
	vpxor	0(%rsi),%ymm0,%ymm0
	vpxor	32(%rsi),%ymm3,%ymm3
	vpxor	64(%rsi),%ymm7,%ymm7
	vpxor	96(%rsi),%ymm11,%ymm11
	vmovdqu	%ymm0,0(%rdi)
	vmovdqu	%ymm3,32(%rdi)
	vmovdqu	%ymm7,64(%rdi)
	vmovdqu	%ymm11,96(%rdi)
	vmovdqa	128(%rbp),%ymm0
	hap_poly_mul
	vperm2i128	$0x02,%ymm2,%ymm6,%ymm3
	vperm2i128	$0x13,%ymm2,%ymm6,%ymm6
	vperm2i128	$0x02,%ymm10,%ymm14,%ymm2
	vperm2i128	$0x13,%ymm10,%ymm14,%ymm10
	vpxor	128(%rsi),%ymm3,%ymm3
	vpxor	160(%rsi),%ymm2,%ymm2
	vpxor	192(%rsi),%ymm6,%ymm6
	vpxor	224(%rsi),%ymm10,%ymm10
	vmovdqu	%ymm3,128(%rdi)
	vmovdqu	%ymm2,160(%rdi)
	vmovdqu	%ymm6,192(%rdi)
	vmovdqu	%ymm10,224(%rdi)
	addq	496(%rsi),%r10
	adcq	504(%rsi),%r11
	adcq	$1,%r12
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm3
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm5
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm9
	vpxor	256(%rsi),%ymm3,%ymm3
	vpxor	288(%rsi),%ymm1,%ymm1
	vpxor	320(%rsi),%ymm5,%ymm5
	vpxor	352(%rsi),%ymm9,%ymm9
	vmovdqu	%ymm3,256(%rdi)
	vmovdqu	%ymm1,288(%rdi)
	vmovdqu	%ymm5,320(%rdi)
	vmovdqu	%ymm9,352(%rdi)
	hap_poly_mul
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm3
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm4
	vperm2i128	$0x02,%ymm8,%ymm12,%ymm0
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm8
	vpxor	384(%rsi),%ymm3,%ymm3
	vpxor	416(%rsi),%ymm0,%ymm0
	vpxor	448(%rsi),%ymm4,%ymm4
	vpxor	480(%rsi),%ymm8,%ymm8
	vmovdqu	%ymm3,384(%rdi)
	vmovdqu	%ymm0,416(%rdi)
	vmovdqu	%ymm4,448(%rdi)
	vmovdqu	%ymm8,480(%rdi)
	leaq	512(%rsi),%rsi
	leaq	512(%rdi),%rdi
	subq	$512,%rbx
	jmp	303b

// open_avx2_main_loop_done
305:
	testq	%rbx,%rbx
	vzeroupper
	je	337f
	cmpq	$384,%rbx
	ja	318f
	cmpq	$256,%rbx
	ja	313f
	cmpq	$128,%rbx
	ja	308f
	vmovdqa	200b(%rip),%ymm0
	vmovdqa	64(%rbp),%ymm4
	vmovdqa	96(%rbp),%ymm8
	vmovdqa	205b(%rip),%ymm12
	vpaddd	160(%rbp),%ymm12,%ymm12
	vmovdqa	%ymm12,160(%rbp)
	xorq	%r8,%r8
	movq	%rbx,%rcx
	andq	$-16,%rcx
	testq	%rcx,%rcx
	je	307f

// open_avx2_tail_128_rounds_and_x1hash
306:
	addq	0(%rsi,%r8,1),%r10
	adcq	8(%rsi,%r8,1),%r11
	adcq	$1,%r12
	hap_poly_mul

// open_avx2_tail_128_rounds
307:
	addq	$16,%r8
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	cmpq	%rcx,%r8
	jb	306b
	cmpq	$160,%r8
	jne	307b
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm3
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x02,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm12
	vmovdqa	%ymm3,%ymm8
	jmp	323f

// open_avx2_tail_256
308:
	vmovdqa	200b(%rip),%ymm0
	vmovdqa	64(%rbp),%ymm4
	vmovdqa	96(%rbp),%ymm8
	vmovdqa	%ymm0,%ymm1
	vmovdqa	%ymm4,%ymm5
	vmovdqa	%ymm8,%ymm9
	vmovdqa	205b(%rip),%ymm12
	vpaddd	160(%rbp),%ymm12,%ymm13
	vpaddd	%ymm13,%ymm12,%ymm12
	vmovdqa	%ymm12,160(%rbp)
	vmovdqa	%ymm13,192(%rbp)
	movq	%rbx,128(%rbp)
	movq	%rbx,%rcx
	subq	$128,%rcx
	shrq	$4,%rcx
	movq	$10,%r8
	cmpq	$10,%rcx
	cmovgq	%r8,%rcx
	movq	%rsi,%rbx
	xorq	%r8,%r8

// open_avx2_tail_256_rounds_and_x1hash
309:
	addq	0(%rbx),%r10
	adcq	8(%rbx),%r11
	adcq	$1,%r12
	hap_poly_mulx
	leaq	16(%rbx),%rbx

// open_avx2_tail_256_rounds
310:
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	incq	%r8
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	hap_chacha_round %ymm2, %ymm6, %ymm10, %ymm14
	vpalignr	$4,%ymm14,%ymm14,%ymm14
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$12,%ymm6,%ymm6,%ymm6
	cmpq	%rcx,%r8
	jb	309b
	cmpq	$10,%r8
	jne	310b
	movq	%rbx,%r8
	subq	%rsi,%rbx
	movq	%rbx,%rcx
	movq	128(%rbp),%rbx

// open_avx2_tail_256_hash
311:
	addq	$16,%rcx
	cmpq	%rbx,%rcx
	jg	312f
	addq	0(%r8),%r10
	adcq	8(%r8),%r11
	adcq	$1,%r12
	hap_poly_mulx
	leaq	16(%r8),%r8
	jmp	311b

// open_avx2_tail_256_done
312:
	vpaddd	200b(%rip),%ymm1,%ymm1
	vpaddd	64(%rbp),%ymm5,%ymm5
	vpaddd	96(%rbp),%ymm9,%ymm9
	vpaddd	192(%rbp),%ymm13,%ymm13
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm3
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm5
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm9
	vpxor	0(%rsi),%ymm3,%ymm3
	vpxor	32(%rsi),%ymm1,%ymm1
	vpxor	64(%rsi),%ymm5,%ymm5
	vpxor	96(%rsi),%ymm9,%ymm9
	vmovdqu	%ymm3,0(%rdi)
	vmovdqu	%ymm1,32(%rdi)
	vmovdqu	%ymm5,64(%rdi)
	vmovdqu	%ymm9,96(%rdi)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm3
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x02,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm12
	vmovdqa	%ymm3,%ymm8
	leaq	128(%rsi),%rsi
	leaq	128(%rdi),%rdi
	subq	$128,%rbx
	jmp	323f

// open_avx2_tail_384
313:
	vmovdqa	200b(%rip),%ymm0
	vmovdqa	64(%rbp),%ymm4
	vmovdqa	96(%rbp),%ymm8
	vmovdqa	%ymm0,%ymm1
	vmovdqa	%ymm4,%ymm5
	vmovdqa	%ymm8,%ymm9
	vmovdqa	%ymm0,%ymm2
	vmovdqa	%ymm4,%ymm6
	vmovdqa	%ymm8,%ymm10
	vmovdqa	205b(%rip),%ymm12
	vpaddd	160(%rbp),%ymm12,%ymm14
	vpaddd	%ymm14,%ymm12,%ymm13
	vpaddd	%ymm13,%ymm12,%ymm12
	vmovdqa	%ymm12,160(%rbp)
	vmovdqa	%ymm13,192(%rbp)
	vmovdqa	%ymm14,224(%rbp)
	movq	%rbx,128(%rbp)
	movq	%rbx,%rcx
	subq	$256,%rcx
	shrq	$4,%rcx
	addq	$6,%rcx
	movq	$10,%r8
	cmpq	$10,%rcx
	cmovgq	%r8,%rcx
	movq	%rsi,%rbx
	xorq	%r8,%r8

// open_avx2_tail_384_rounds_and_x2hash
314:
	addq	0(%rbx),%r10
	adcq	8(%rbx),%r11
	adcq	$1,%r12
	hap_poly_mulx
	leaq	16(%rbx),%rbx

// open_avx2_tail_384_rounds_and_x1hash
315:
	hap_chacha_round %ymm2, %ymm6, %ymm10, %ymm14
	vpalignr	$12,%ymm14,%ymm14,%ymm14
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$4,%ymm6,%ymm6,%ymm6
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	addq	0(%rbx),%r10
	adcq	8(%rbx),%r11
	adcq	$1,%r12
	hap_poly_mul
	leaq	16(%rbx),%rbx
	incq	%r8
	hap_chacha_round %ymm2, %ymm6, %ymm10, %ymm14
	vpalignr	$4,%ymm14,%ymm14,%ymm14
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$12,%ymm6,%ymm6,%ymm6
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	cmpq	%rcx,%r8
	jb	314b
	cmpq	$10,%r8
	jne	315b
	movq	%rbx,%r8
	subq	%rsi,%rbx
	movq	%rbx,%rcx
	movq	128(%rbp),%rbx

// open_avx2_384_tail_hash
316:
	addq	$16,%rcx
	cmpq	%rbx,%rcx
	jg	317f
	addq	0(%r8),%r10
	adcq	8(%r8),%r11
	adcq	$1,%r12
	hap_poly_mulx
	leaq	16(%r8),%r8
	jmp	316b

// open_avx2_384_tail_done
317:
	vpaddd	200b(%rip),%ymm2,%ymm2
	vpaddd	64(%rbp),%ymm6,%ymm6
	vpaddd	96(%rbp),%ymm10,%ymm10
	vpaddd	224(%rbp),%ymm14,%ymm14
	vpaddd	200b(%rip),%ymm1,%ymm1
	vpaddd	64(%rbp),%ymm5,%ymm5
	vpaddd	96(%rbp),%ymm9,%ymm9
	vpaddd	192(%rbp),%ymm13,%ymm13
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vperm2i128	$0x02,%ymm2,%ymm6,%ymm3
	vperm2i128	$0x13,%ymm2,%ymm6,%ymm6
	vperm2i128	$0x02,%ymm10,%ymm14,%ymm2
	vperm2i128	$0x13,%ymm10,%ymm14,%ymm10
	vpxor	0(%rsi),%ymm3,%ymm3
	vpxor	32(%rsi),%ymm2,%ymm2
	vpxor	64(%rsi),%ymm6,%ymm6
	vpxor	96(%rsi),%ymm10,%ymm10
	vmovdqu	%ymm3,0(%rdi)
	vmovdqu	%ymm2,32(%rdi)
	vmovdqu	%ymm6,64(%rdi)
	vmovdqu	%ymm10,96(%rdi)
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm3
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm5
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm9
	vpxor	128(%rsi),%ymm3,%ymm3
	vpxor	160(%rsi),%ymm1,%ymm1
	vpxor	192(%rsi),%ymm5,%ymm5
	vpxor	224(%rsi),%ymm9,%ymm9
	vmovdqu	%ymm3,128(%rdi)
	vmovdqu	%ymm1,160(%rdi)
	vmovdqu	%ymm5,192(%rdi)
	vmovdqu	%ymm9,224(%rdi)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm3
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x02,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm12
	vmovdqa	%ymm3,%ymm8
	leaq	256(%rsi),%rsi
	leaq	256(%rdi),%rdi
	subq	$256,%rbx
	jmp	323f

// open_avx2_tail_512
318:
	hap_init_eight
	xorq	%rcx,%rcx
	movq	%rsi,%r8

// open_avx2_tail_512_rounds_and_x2hash
319:
	addq	0(%r8),%r10
	adcq	8(%r8),%r11
	adcq	$1,%r12
	hap_poly_mul
	leaq	16(%r8),%r8

// open_avx2_tail_512_rounds_and_x1hash
320:
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	addq	0(%r8),%r10
	adcq	8(%r8),%r11
	adcq	$1,%r12
	hap_poly_mulx
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$4,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$12,%ymm15,%ymm15,%ymm15
	vpalignr	$4,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$12,%ymm14,%ymm14,%ymm14
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	addq	16(%r8),%r10
	adcq	24(%r8),%r11
	adcq	$1,%r12
	hap_poly_mulx
	leaq	32(%r8),%r8
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$12,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$4,%ymm15,%ymm15,%ymm15
	vpalignr	$12,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$4,%ymm14,%ymm14,%ymm14
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	incq	%rcx
	cmpq	$4,%rcx
	jl	319b
	cmpq	$10,%rcx
	jne	320b
	movq	%rbx,%rcx
	subq	$384,%rcx
	andq	$-16,%rcx

// open_avx2_tail_512_hash
321:
	testq	%rcx,%rcx
	je	322f
	addq	0(%r8),%r10
	adcq	8(%r8),%r11
	adcq	$1,%r12
	hap_poly_mulx
	leaq	16(%r8),%r8
	subq	$16,%rcx
	jmp	321b

// open_avx2_tail_512_done
322:
	vpaddd	200b(%rip),%ymm3,%ymm3
	vpaddd	64(%rbp),%ymm7,%ymm7
	vpaddd	96(%rbp),%ymm11,%ymm11
	vpaddd	256(%rbp),%ymm15,%ymm15
	vpaddd	200b(%rip),%ymm2,%ymm2
	vpaddd	64(%rbp),%ymm6,%ymm6
	vpaddd	96(%rbp),%ymm10,%ymm10
	vpaddd	224(%rbp),%ymm14,%ymm14
	vpaddd	200b(%rip),%ymm1,%ymm1
	vpaddd	64(%rbp),%ymm5,%ymm5
	vpaddd	96(%rbp),%ymm9,%ymm9
	vpaddd	192(%rbp),%ymm13,%ymm13
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vmovdqa	%ymm0,128(%rbp)
	vperm2i128	$0x02,%ymm3,%ymm7,%ymm0
	vperm2i128	$0x13,%ymm3,%ymm7,%ymm7
	vperm2i128	$0x02,%ymm11,%ymm15,%ymm3
	vperm2i128	$0x13,%ymm11,%ymm15,%ymm11
	vpxor	0(%rsi),%ymm0,%ymm0
	vpxor	32(%rsi),%ymm3,%ymm3
	vpxor	64(%rsi),%ymm7,%ymm7
	vpxor	96(%rsi),%ymm11,%ymm11
	vmovdqu	%ymm0,0(%rdi)
	vmovdqu	%ymm3,32(%rdi)
	vmovdqu	%ymm7,64(%rdi)
	vmovdqu	%ymm11,96(%rdi)
	vmovdqa	128(%rbp),%ymm0
	vperm2i128	$0x02,%ymm2,%ymm6,%ymm3
	vperm2i128	$0x13,%ymm2,%ymm6,%ymm6
	vperm2i128	$0x02,%ymm10,%ymm14,%ymm2
	vperm2i128	$0x13,%ymm10,%ymm14,%ymm10
	vpxor	128(%rsi),%ymm3,%ymm3
	vpxor	160(%rsi),%ymm2,%ymm2
	vpxor	192(%rsi),%ymm6,%ymm6
	vpxor	224(%rsi),%ymm10,%ymm10
	vmovdqu	%ymm3,128(%rdi)
	vmovdqu	%ymm2,160(%rdi)
	vmovdqu	%ymm6,192(%rdi)
	vmovdqu	%ymm10,224(%rdi)
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm3
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm5
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm9
	vpxor	256(%rsi),%ymm3,%ymm3
	vpxor	288(%rsi),%ymm1,%ymm1
	vpxor	320(%rsi),%ymm5,%ymm5
	vpxor	352(%rsi),%ymm9,%ymm9
	vmovdqu	%ymm3,256(%rdi)
	vmovdqu	%ymm1,288(%rdi)
	vmovdqu	%ymm5,320(%rdi)
	vmovdqu	%ymm9,352(%rdi)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm3
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x02,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm12
	vmovdqa	%ymm3,%ymm8
	leaq	384(%rsi),%rsi
	leaq	384(%rdi),%rdi
	subq	$384,%rbx

// open_avx2_tail_128_xor
323:
	cmpq	$32,%rbx
	jb	324f
	subq	$32,%rbx
	vpxor	(%rsi),%ymm0,%ymm0
	vmovdqu	%ymm0,(%rdi)
	leaq	32(%rsi),%rsi
	leaq	32(%rdi),%rdi
	vmovdqa	%ymm4,%ymm0
	vmovdqa	%ymm8,%ymm4
	vmovdqa	%ymm12,%ymm8
	jmp	323b

// open_avx2_tail_32_xor
324:
	cmpq	$16,%rbx
	vmovdqa	%xmm0,%xmm1
	jb	325f
	subq	$16,%rbx
	vpxor	(%rsi),%xmm0,%xmm1
	vmovdqu	%xmm1,(%rdi)
	leaq	16(%rsi),%rsi
	leaq	16(%rdi),%rdi
	vperm2i128	$0x11,%ymm0,%ymm0,%ymm0
	vmovdqa	%xmm0,%xmm1

// open_avx2_exit
325:
	vzeroupper
	jmp	334f

// open_avx2_192
326:
	vmovdqa	%ymm0,%ymm1
	vmovdqa	%ymm0,%ymm2
	vmovdqa	%ymm4,%ymm5
	vmovdqa	%ymm4,%ymm6
	vmovdqa	%ymm8,%ymm9
	vmovdqa	%ymm8,%ymm10
	vpaddd	205b(%rip),%ymm12,%ymm13
	vmovdqa	%ymm12,%ymm11
	vmovdqa	%ymm13,%ymm15
	movq	$10,%r10

// open_avx2_192_rounds
327:
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	decq	%r10
	jne	327b
	vpaddd	%ymm2,%ymm0,%ymm0
	vpaddd	%ymm2,%ymm1,%ymm1
	vpaddd	%ymm6,%ymm4,%ymm4
	vpaddd	%ymm6,%ymm5,%ymm5
	vpaddd	%ymm10,%ymm8,%ymm8
	vpaddd	%ymm10,%ymm9,%ymm9
	vpaddd	%ymm11,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm13,%ymm13
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm3
	vpand	206b(%rip),%ymm3,%ymm3
	vmovdqa	%ymm3,0(%rbp)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm8
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm12
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm5

// open_avx2_short
328:
	movq	%r8,%r8
	call	208b

// open_avx2_short_hash_and_xor_loop
329:
	cmpq	$32,%rbx
	jb	330f
	subq	$32,%rbx
	addq	0(%rsi),%r10
	adcq	8(%rsi),%r11
	adcq	$1,%r12
	hap_poly_mul
	addq	16(%rsi),%r10
	adcq	24(%rsi),%r11
	adcq	$1,%r12
	hap_poly_mul
	vpxor	(%rsi),%ymm0,%ymm0
	vmovdqu	%ymm0,(%rdi)
	leaq	32(%rsi),%rsi
	leaq	32(%rdi),%rdi
	vmovdqa	%ymm4,%ymm0
	vmovdqa	%ymm8,%ymm4
	vmovdqa	%ymm12,%ymm8
	vmovdqa	%ymm1,%ymm12
	vmovdqa	%ymm5,%ymm1
	vmovdqa	%ymm9,%ymm5
	vmovdqa	%ymm13,%ymm9
	vmovdqa	%ymm2,%ymm13
	vmovdqa	%ymm6,%ymm2
	jmp	329b

// open_avx2_short_tail_32
330:
	cmpq	$16,%rbx
	vmovdqa	%xmm0,%xmm1
	jb	331f
	subq	$16,%rbx
	addq	0(%rsi),%r10
	adcq	8(%rsi),%r11
	adcq	$1,%r12
	hap_poly_mul
	vpxor	(%rsi),%xmm0,%xmm3
	vmovdqu	%xmm3,(%rdi)
	leaq	16(%rsi),%rsi
	leaq	16(%rdi),%rdi
	vextracti128	$1,%ymm0,%xmm1

// open_avx2_short_tail_32_exit
331:
	vzeroupper
	jmp	334f

// open_avx2_320
332:
	vmovdqa	%ymm0,%ymm1
	vmovdqa	%ymm0,%ymm2
	vmovdqa	%ymm4,%ymm5
	vmovdqa	%ymm4,%ymm6
	vmovdqa	%ymm8,%ymm9
	vmovdqa	%ymm8,%ymm10
	vpaddd	205b(%rip),%ymm12,%ymm13
	vpaddd	205b(%rip),%ymm13,%ymm14
	vmovdqa	%ymm4,%ymm7
	vmovdqa	%ymm8,%ymm11
	vmovdqa	%ymm12,160(%rbp)
	vmovdqa	%ymm13,192(%rbp)
	vmovdqa	%ymm14,224(%rbp)
	movq	$10,%r10

// open_avx2_320_rounds
333:
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	hap_chacha_round %ymm2, %ymm6, %ymm10, %ymm14
	vpalignr	$12,%ymm14,%ymm14,%ymm14
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$4,%ymm6,%ymm6,%ymm6
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	hap_chacha_round %ymm2, %ymm6, %ymm10, %ymm14
	vpalignr	$4,%ymm14,%ymm14,%ymm14
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$12,%ymm6,%ymm6,%ymm6
	decq	%r10
	jne	333b
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	200b(%rip),%ymm1,%ymm1
	vpaddd	200b(%rip),%ymm2,%ymm2
	vpaddd	%ymm7,%ymm4,%ymm4
	vpaddd	%ymm7,%ymm5,%ymm5
	vpaddd	%ymm7,%ymm6,%ymm6
	vpaddd	%ymm11,%ymm8,%ymm8
	vpaddd	%ymm11,%ymm9,%ymm9
	vpaddd	%ymm11,%ymm10,%ymm10
	vpaddd	160(%rbp),%ymm12,%ymm12
	vpaddd	192(%rbp),%ymm13,%ymm13
	vpaddd	224(%rbp),%ymm14,%ymm14
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm3
	vpand	206b(%rip),%ymm3,%ymm3
	vmovdqa	%ymm3,0(%rbp)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm8
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm12
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm5
	vperm2i128	$0x02,%ymm2,%ymm6,%ymm9
	vperm2i128	$0x02,%ymm10,%ymm14,%ymm13
	vperm2i128	$0x13,%ymm2,%ymm6,%ymm2
	vperm2i128	$0x13,%ymm10,%ymm14,%ymm6
	jmp	328b

// open_sse_tail_16
334:
	testq	%rbx,%rbx
	jz	337f
	pxor	%xmm3,%xmm3
	leaq	-1(%rsi,%rbx,1),%rsi
	movq	%rbx,%r8

// open_sse_tail_16_compose
335:
	pslldq	$1,%xmm3
	pinsrb	$0,(%rsi),%xmm3
	subq	$1,%rsi
	subq	$1,%r8
	jnz	335b
	movq	%xmm3,%r13
	pextrq	$1,%xmm3,%r14
	pxor	%xmm1,%xmm3

// open_sse_tail_16_extract
336:
	pextrb	$0,%xmm3,(%rdi)
	psrldq	$1,%xmm3
	addq	$1,%rdi
	subq	$1,%rbx
	jne	336b
	addq	%r13,%r10
	adcq	%r14,%r11
	adcq	$1,%r12
	hap_poly_mul

// open_sse_finalize
337:
	addq	32(%rbp),%r10
	adcq	40(%rbp),%r11
	adcq	$1,%r12
	hap_poly_mul
	movq	%r10,%r13
	movq	%r11,%r14
	movq	%r12,%r15
	subq	$-5,%r10
	sbbq	$-1,%r11
	sbbq	$3,%r12
	cmovcq	%r13,%r10
	cmovcq	%r14,%r11
	cmovcq	%r15,%r12
	addq	16(%rbp),%r10
	adcq	24(%rbp),%r11
	addq	$320,%rsp
	popq	%r9
	movq	%r10,(%r9)
	movq	%r11,8(%r9)
	popq	%r15
	popq	%r14
	popq	%r13
	popq	%r12
	popq	%rbx
	popq	%rbp
	jmp	431f

// Encrypt and authenticate in place.
.balign 64

// seal
400:
	pushq	%rbp
	pushq	%rbx
	pushq	%r12
	pushq	%r13
	pushq	%r14
	pushq	%r15
	pushq	%r9
	subq	$320,%rsp
	leaq	32(%rsp),%rbp
	andq	$-32,%rbp
	movq	%rdx,%rbx
	movq	%r8,32(%rbp)
	movq	%rbx,40(%rbp)
	movq	%rdx,%rbx
	vzeroupper
	vmovdqa	200b(%rip),%ymm0
	vbroadcasti128	0(%r9),%ymm4
	vbroadcasti128	16(%r9),%ymm8
	vbroadcasti128	32(%r9),%ymm12
	vpaddd	203b(%rip),%ymm12,%ymm12
	cmpq	$192,%rbx
	jbe	419f
	cmpq	$320,%rbx
	jbe	417f
	vmovdqa	%ymm0,%ymm1
	vmovdqa	%ymm0,%ymm2
	vmovdqa	%ymm0,%ymm3
	vmovdqa	%ymm4,%ymm5
	vmovdqa	%ymm4,%ymm6
	vmovdqa	%ymm4,%ymm7
	vmovdqa	%ymm4,64(%rbp)
	vmovdqa	%ymm8,%ymm9
	vmovdqa	%ymm8,%ymm10
	vmovdqa	%ymm8,%ymm11
	vmovdqa	%ymm8,96(%rbp)
	vmovdqa	%ymm12,%ymm15
	vpaddd	205b(%rip),%ymm15,%ymm14
	vpaddd	205b(%rip),%ymm14,%ymm13
	vpaddd	205b(%rip),%ymm13,%ymm12
	vmovdqa	%ymm12,160(%rbp)
	vmovdqa	%ymm13,192(%rbp)
	vmovdqa	%ymm14,224(%rbp)
	vmovdqa	%ymm15,256(%rbp)
	movq	$10,%r10

// seal_avx2_init_rounds
401:
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$4,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$12,%ymm15,%ymm15,%ymm15
	vpalignr	$4,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$12,%ymm14,%ymm14,%ymm14
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$12,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$4,%ymm15,%ymm15,%ymm15
	vpalignr	$12,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$4,%ymm14,%ymm14,%ymm14
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	decq	%r10
	jnz	401b
	vpaddd	200b(%rip),%ymm3,%ymm3
	vpaddd	64(%rbp),%ymm7,%ymm7
	vpaddd	96(%rbp),%ymm11,%ymm11
	vpaddd	256(%rbp),%ymm15,%ymm15
	vpaddd	200b(%rip),%ymm2,%ymm2
	vpaddd	64(%rbp),%ymm6,%ymm6
	vpaddd	96(%rbp),%ymm10,%ymm10
	vpaddd	224(%rbp),%ymm14,%ymm14
	vpaddd	200b(%rip),%ymm1,%ymm1
	vpaddd	64(%rbp),%ymm5,%ymm5
	vpaddd	96(%rbp),%ymm9,%ymm9
	vpaddd	192(%rbp),%ymm13,%ymm13
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vperm2i128	$0x13,%ymm11,%ymm15,%ymm11
	vperm2i128	$0x02,%ymm3,%ymm7,%ymm15
	vperm2i128	$0x13,%ymm3,%ymm7,%ymm3
	vpand	206b(%rip),%ymm15,%ymm15
	vmovdqa	%ymm15,0(%rbp)
	movq	%r8,%r8
	call	208b
	vpxor	0(%rsi),%ymm3,%ymm3
	vpxor	32(%rsi),%ymm11,%ymm11
	vmovdqu	%ymm3,0(%rdi)
	vmovdqu	%ymm11,32(%rdi)
	vperm2i128	$0x02,%ymm2,%ymm6,%ymm15
	vperm2i128	$0x13,%ymm2,%ymm6,%ymm6
	vperm2i128	$0x02,%ymm10,%ymm14,%ymm2
	vperm2i128	$0x13,%ymm10,%ymm14,%ymm10
	vpxor	64(%rsi),%ymm15,%ymm15
	vpxor	96(%rsi),%ymm2,%ymm2
	vpxor	128(%rsi),%ymm6,%ymm6
	vpxor	160(%rsi),%ymm10,%ymm10
	vmovdqu	%ymm15,64(%rdi)
	vmovdqu	%ymm2,96(%rdi)
	vmovdqu	%ymm6,128(%rdi)
	vmovdqu	%ymm10,160(%rdi)
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm15
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm5
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm9
	vpxor	192(%rsi),%ymm15,%ymm15
	vpxor	224(%rsi),%ymm1,%ymm1
	vpxor	256(%rsi),%ymm5,%ymm5
	vpxor	288(%rsi),%ymm9,%ymm9
	vmovdqu	%ymm15,192(%rdi)
	vmovdqu	%ymm1,224(%rdi)
	vmovdqu	%ymm5,256(%rdi)
	vmovdqu	%ymm9,288(%rdi)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm15
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x02,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm12
	vmovdqa	%ymm15,%ymm8
	leaq	320(%rsi),%rsi
	subq	$320,%rbx
	movq	$320,%rcx
	cmpq	$128,%rbx
	jbe	422f
	vpxor	0(%rsi),%ymm0,%ymm0
	vpxor	32(%rsi),%ymm4,%ymm4
	vpxor	64(%rsi),%ymm8,%ymm8
	vpxor	96(%rsi),%ymm12,%ymm12
	vmovdqu	%ymm0,320(%rdi)
	vmovdqu	%ymm4,352(%rdi)
	vmovdqu	%ymm8,384(%rdi)
	vmovdqu	%ymm12,416(%rdi)
	leaq	128(%rsi),%rsi
	subq	$128,%rbx
	movq	$8,%rcx
	movq	$2,%r8
	cmpq	$128,%rbx
	jbe	405f
	cmpq	$256,%rbx
	jbe	408f
	cmpq	$384,%rbx
	jbe	411f
	cmpq	$512,%rbx
	jbe	414f
	hap_init_eight
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$4,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$12,%ymm15,%ymm15,%ymm15
	vpalignr	$4,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$12,%ymm14,%ymm14,%ymm14
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$12,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$4,%ymm15,%ymm15,%ymm15
	vpalignr	$12,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$4,%ymm14,%ymm14,%ymm14
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	subq	$16,%rdi
	movq	$9,%rcx
	jmp	404f
.balign 32

// seal_avx2_main_loop
402:
	hap_init_eight
	movq	$10,%rcx
.balign 32

// seal_avx2_main_loop_rounds
403:
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	movq	0(%rbp),%rdx
	movq	%rdx,%r15
	mulxq	%r10,%r13,%r14
	mulxq	%r11,%rax,%rdx
	imulq	%r12,%r15
	addq	%rax,%r14
	adcq	%rdx,%r15
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	movq	8(%rbp),%rdx
	mulxq	%r10,%r10,%rax
	addq	%r10,%r14
	mulxq	%r11,%r11,%r9
	adcq	%r11,%r15
	adcq	$0,%r9
	imulq	%r12,%rdx
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	addq	%rax,%r15
	adcq	%rdx,%r9
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	hap_poly_reduce

// seal_avx2_main_loop_rounds_entry
404:
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	addq	16(%rdi),%r10
	adcq	24(%rdi),%r11
	adcq	$1,%r12
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	movq	0(%rbp),%rdx
	movq	%rdx,%r15
	mulxq	%r10,%r13,%r14
	mulxq	%r11,%rax,%rdx
	imulq	%r12,%r15
	addq	%rax,%r14
	adcq	%rdx,%r15
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$4,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$12,%ymm15,%ymm15,%ymm15
	vpalignr	$4,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$12,%ymm14,%ymm14,%ymm14
	movq	8(%rbp),%rdx
	mulxq	%r10,%r10,%rax
	addq	%r10,%r14
	mulxq	%r11,%r11,%r9
	adcq	%r11,%r15
	adcq	$0,%r9
	imulq	%r12,%rdx
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	addq	%rax,%r15
	adcq	%rdx,%r9
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	hap_poly_reduce
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	addq	32(%rdi),%r10
	adcq	40(%rdi),%r11
	adcq	$1,%r12
	leaq	48(%rdi),%rdi
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	movq	0(%rbp),%rdx
	movq	%rdx,%r15
	mulxq	%r10,%r13,%r14
	mulxq	%r11,%rax,%rdx
	imulq	%r12,%r15
	addq	%rax,%r14
	adcq	%rdx,%r15
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	movq	8(%rbp),%rdx
	mulxq	%r10,%r10,%rax
	addq	%r10,%r14
	mulxq	%r11,%r11,%r9
	adcq	%r11,%r15
	adcq	$0,%r9
	imulq	%r12,%rdx
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	addq	%rax,%r15
	adcq	%rdx,%r9
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$12,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$4,%ymm15,%ymm15,%ymm15
	vpalignr	$12,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$4,%ymm14,%ymm14,%ymm14
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	hap_poly_reduce
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	decq	%rcx
	jne	403b
	vpaddd	200b(%rip),%ymm3,%ymm3
	vpaddd	64(%rbp),%ymm7,%ymm7
	vpaddd	96(%rbp),%ymm11,%ymm11
	vpaddd	256(%rbp),%ymm15,%ymm15
	vpaddd	200b(%rip),%ymm2,%ymm2
	vpaddd	64(%rbp),%ymm6,%ymm6
	vpaddd	96(%rbp),%ymm10,%ymm10
	vpaddd	224(%rbp),%ymm14,%ymm14
	vpaddd	200b(%rip),%ymm1,%ymm1
	vpaddd	64(%rbp),%ymm5,%ymm5
	vpaddd	96(%rbp),%ymm9,%ymm9
	vpaddd	192(%rbp),%ymm13,%ymm13
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vmovdqa	%ymm0,128(%rbp)
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mulx
	addq	16(%rdi),%r10
	adcq	24(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mulx
	leaq	32(%rdi),%rdi
	vperm2i128	$0x02,%ymm3,%ymm7,%ymm0
	vperm2i128	$0x13,%ymm3,%ymm7,%ymm7
	vperm2i128	$0x02,%ymm11,%ymm15,%ymm3
	vperm2i128	$0x13,%ymm11,%ymm15,%ymm11
	vpxor	0(%rsi),%ymm0,%ymm0
	vpxor	32(%rsi),%ymm3,%ymm3
	vpxor	64(%rsi),%ymm7,%ymm7
	vpxor	96(%rsi),%ymm11,%ymm11
	vmovdqu	%ymm0,0(%rdi)
	vmovdqu	%ymm3,32(%rdi)
	vmovdqu	%ymm7,64(%rdi)
	vmovdqu	%ymm11,96(%rdi)
	vmovdqa	128(%rbp),%ymm0
	vperm2i128	$0x02,%ymm2,%ymm6,%ymm3
	vperm2i128	$0x13,%ymm2,%ymm6,%ymm6
	vperm2i128	$0x02,%ymm10,%ymm14,%ymm2
	vperm2i128	$0x13,%ymm10,%ymm14,%ymm10
	vpxor	128(%rsi),%ymm3,%ymm3
	vpxor	160(%rsi),%ymm2,%ymm2
	vpxor	192(%rsi),%ymm6,%ymm6
	vpxor	224(%rsi),%ymm10,%ymm10
	vmovdqu	%ymm3,128(%rdi)
	vmovdqu	%ymm2,160(%rdi)
	vmovdqu	%ymm6,192(%rdi)
	vmovdqu	%ymm10,224(%rdi)
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm3
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm5
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm9
	vpxor	256(%rsi),%ymm3,%ymm3
	vpxor	288(%rsi),%ymm1,%ymm1
	vpxor	320(%rsi),%ymm5,%ymm5
	vpxor	352(%rsi),%ymm9,%ymm9
	vmovdqu	%ymm3,256(%rdi)
	vmovdqu	%ymm1,288(%rdi)
	vmovdqu	%ymm5,320(%rdi)
	vmovdqu	%ymm9,352(%rdi)
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm3
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm4
	vperm2i128	$0x02,%ymm8,%ymm12,%ymm0
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm8
	vpxor	384(%rsi),%ymm3,%ymm3
	vpxor	416(%rsi),%ymm0,%ymm0
	vpxor	448(%rsi),%ymm4,%ymm4
	vpxor	480(%rsi),%ymm8,%ymm8
	vmovdqu	%ymm3,384(%rdi)
	vmovdqu	%ymm0,416(%rdi)
	vmovdqu	%ymm4,448(%rdi)
	vmovdqu	%ymm8,480(%rdi)
	leaq	512(%rsi),%rsi
	subq	$512,%rbx
	cmpq	$512,%rbx
	jg	402b
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mulx
	addq	16(%rdi),%r10
	adcq	24(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mulx
	leaq	32(%rdi),%rdi
	movq	$10,%rcx
	xorq	%r8,%r8
	cmpq	$384,%rbx
	ja	414f
	cmpq	$256,%rbx
	ja	411f
	cmpq	$128,%rbx
	ja	408f

// seal_avx2_tail_128
405:
	vmovdqa	200b(%rip),%ymm0
	vmovdqa	64(%rbp),%ymm4
	vmovdqa	96(%rbp),%ymm8
	vmovdqa	205b(%rip),%ymm12
	vpaddd	160(%rbp),%ymm12,%ymm12
	vmovdqa	%ymm12,160(%rbp)

// seal_avx2_tail_128_rounds_and_3xhash
406:
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mulx
	leaq	16(%rdi),%rdi

// seal_avx2_tail_128_rounds_and_2xhash
407:
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mulx
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	addq	16(%rdi),%r10
	adcq	24(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mulx
	leaq	32(%rdi),%rdi
	decq	%rcx
	jg	406b
	decq	%r8
	jge	407b
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm3
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x02,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm12
	vmovdqa	%ymm3,%ymm8
	jmp	423f

// seal_avx2_tail_256
408:
	vmovdqa	200b(%rip),%ymm0
	vmovdqa	64(%rbp),%ymm4
	vmovdqa	96(%rbp),%ymm8
	vmovdqa	%ymm0,%ymm1
	vmovdqa	%ymm4,%ymm5
	vmovdqa	%ymm8,%ymm9
	vmovdqa	205b(%rip),%ymm12
	vpaddd	160(%rbp),%ymm12,%ymm13
	vpaddd	%ymm13,%ymm12,%ymm12
	vmovdqa	%ymm12,160(%rbp)
	vmovdqa	%ymm13,192(%rbp)

// seal_avx2_tail_256_rounds_and_3xhash
409:
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mul
	leaq	16(%rdi),%rdi

// seal_avx2_tail_256_rounds_and_2xhash
410:
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mul
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	addq	16(%rdi),%r10
	adcq	24(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mul
	leaq	32(%rdi),%rdi
	decq	%rcx
	jg	409b
	decq	%r8
	jge	410b
	vpaddd	200b(%rip),%ymm1,%ymm1
	vpaddd	64(%rbp),%ymm5,%ymm5
	vpaddd	96(%rbp),%ymm9,%ymm9
	vpaddd	192(%rbp),%ymm13,%ymm13
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm3
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm5
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm9
	vpxor	0(%rsi),%ymm3,%ymm3
	vpxor	32(%rsi),%ymm1,%ymm1
	vpxor	64(%rsi),%ymm5,%ymm5
	vpxor	96(%rsi),%ymm9,%ymm9
	vmovdqu	%ymm3,0(%rdi)
	vmovdqu	%ymm1,32(%rdi)
	vmovdqu	%ymm5,64(%rdi)
	vmovdqu	%ymm9,96(%rdi)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm3
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x02,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm12
	vmovdqa	%ymm3,%ymm8
	movq	$128,%rcx
	leaq	128(%rsi),%rsi
	subq	$128,%rbx
	jmp	422f

// seal_avx2_tail_384
411:
	vmovdqa	200b(%rip),%ymm0
	vmovdqa	64(%rbp),%ymm4
	vmovdqa	96(%rbp),%ymm8
	vmovdqa	%ymm0,%ymm1
	vmovdqa	%ymm4,%ymm5
	vmovdqa	%ymm8,%ymm9
	vmovdqa	%ymm0,%ymm2
	vmovdqa	%ymm4,%ymm6
	vmovdqa	%ymm8,%ymm10
	vmovdqa	205b(%rip),%ymm12
	vpaddd	160(%rbp),%ymm12,%ymm14
	vpaddd	%ymm14,%ymm12,%ymm13
	vpaddd	%ymm13,%ymm12,%ymm12
	vmovdqa	%ymm12,160(%rbp)
	vmovdqa	%ymm13,192(%rbp)
	vmovdqa	%ymm14,224(%rbp)

// seal_avx2_tail_384_rounds_and_3xhash
412:
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mul
	leaq	16(%rdi),%rdi

// seal_avx2_tail_384_rounds_and_2xhash
413:
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mul
	hap_chacha_round %ymm2, %ymm6, %ymm10, %ymm14
	vpalignr	$12,%ymm14,%ymm14,%ymm14
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$4,%ymm6,%ymm6,%ymm6
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	addq	16(%rdi),%r10
	adcq	24(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mul
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	hap_chacha_round %ymm2, %ymm6, %ymm10, %ymm14
	vpalignr	$4,%ymm14,%ymm14,%ymm14
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$12,%ymm6,%ymm6,%ymm6
	leaq	32(%rdi),%rdi
	decq	%rcx
	jg	412b
	decq	%r8
	jge	413b
	vpaddd	200b(%rip),%ymm2,%ymm2
	vpaddd	64(%rbp),%ymm6,%ymm6
	vpaddd	96(%rbp),%ymm10,%ymm10
	vpaddd	224(%rbp),%ymm14,%ymm14
	vpaddd	200b(%rip),%ymm1,%ymm1
	vpaddd	64(%rbp),%ymm5,%ymm5
	vpaddd	96(%rbp),%ymm9,%ymm9
	vpaddd	192(%rbp),%ymm13,%ymm13
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vperm2i128	$0x02,%ymm2,%ymm6,%ymm3
	vperm2i128	$0x13,%ymm2,%ymm6,%ymm6
	vperm2i128	$0x02,%ymm10,%ymm14,%ymm2
	vperm2i128	$0x13,%ymm10,%ymm14,%ymm10
	vpxor	0(%rsi),%ymm3,%ymm3
	vpxor	32(%rsi),%ymm2,%ymm2
	vpxor	64(%rsi),%ymm6,%ymm6
	vpxor	96(%rsi),%ymm10,%ymm10
	vmovdqu	%ymm3,0(%rdi)
	vmovdqu	%ymm2,32(%rdi)
	vmovdqu	%ymm6,64(%rdi)
	vmovdqu	%ymm10,96(%rdi)
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm3
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm5
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm9
	vpxor	128(%rsi),%ymm3,%ymm3
	vpxor	160(%rsi),%ymm1,%ymm1
	vpxor	192(%rsi),%ymm5,%ymm5
	vpxor	224(%rsi),%ymm9,%ymm9
	vmovdqu	%ymm3,128(%rdi)
	vmovdqu	%ymm1,160(%rdi)
	vmovdqu	%ymm5,192(%rdi)
	vmovdqu	%ymm9,224(%rdi)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm3
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x02,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm12
	vmovdqa	%ymm3,%ymm8
	movq	$256,%rcx
	leaq	256(%rsi),%rsi
	subq	$256,%rbx
	jmp	422f

// seal_avx2_tail_512
414:
	hap_init_eight

// seal_avx2_tail_512_rounds_and_3xhash
415:
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mulx
	leaq	16(%rdi),%rdi

// seal_avx2_tail_512_rounds_and_2xhash
416:
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	movq	0(%rbp),%rdx
	movq	%rdx,%r15
	mulxq	%r10,%r13,%r14
	mulxq	%r11,%rax,%rdx
	imulq	%r12,%r15
	addq	%rax,%r14
	adcq	%rdx,%r15
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	movq	8(%rbp),%rdx
	mulxq	%r10,%r10,%rax
	addq	%r10,%r14
	mulxq	%r11,%r11,%r9
	adcq	%r11,%r15
	adcq	$0,%r9
	imulq	%r12,%rdx
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$4,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$12,%ymm15,%ymm15,%ymm15
	vpalignr	$4,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$12,%ymm14,%ymm14,%ymm14
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	addq	%rax,%r15
	adcq	%rdx,%r9
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vmovdqa	%ymm8,128(%rbp)
	vmovdqa	202b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	hap_poly_reduce
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$20,%ymm7,%ymm8
	vpslld	$32-20,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$20,%ymm6,%ymm8
	vpslld	$32-20,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$20,%ymm5,%ymm8
	vpslld	$32-20,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$20,%ymm4,%ymm8
	vpslld	$32-20,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	201b(%rip),%ymm8
	vpaddd	%ymm7,%ymm3,%ymm3
	vpaddd	%ymm6,%ymm2,%ymm2
	addq	16(%rdi),%r10
	adcq	24(%rdi),%r11
	adcq	$1,%r12
	vpaddd	%ymm5,%ymm1,%ymm1
	vpaddd	%ymm4,%ymm0,%ymm0
	vpxor	%ymm3,%ymm15,%ymm15
	vpxor	%ymm2,%ymm14,%ymm14
	vpxor	%ymm1,%ymm13,%ymm13
	vpxor	%ymm0,%ymm12,%ymm12
	vpshufb	%ymm8,%ymm15,%ymm15
	vpshufb	%ymm8,%ymm14,%ymm14
	vpshufb	%ymm8,%ymm13,%ymm13
	vpshufb	%ymm8,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm11,%ymm11
	vpaddd	%ymm14,%ymm10,%ymm10
	vpaddd	%ymm13,%ymm9,%ymm9
	vpaddd	128(%rbp),%ymm12,%ymm8
	vpxor	%ymm11,%ymm7,%ymm7
	vpxor	%ymm10,%ymm6,%ymm6
	vpxor	%ymm9,%ymm5,%ymm5
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	%ymm8,128(%rbp)
	vpsrld	$25,%ymm7,%ymm8
	movq	0(%rbp),%rdx
	movq	%rdx,%r15
	mulxq	%r10,%r13,%r14
	mulxq	%r11,%rax,%rdx
	imulq	%r12,%r15
	addq	%rax,%r14
	adcq	%rdx,%r15
	vpslld	$32-25,%ymm7,%ymm7
	vpxor	%ymm8,%ymm7,%ymm7
	vpsrld	$25,%ymm6,%ymm8
	vpslld	$32-25,%ymm6,%ymm6
	vpxor	%ymm8,%ymm6,%ymm6
	vpsrld	$25,%ymm5,%ymm8
	vpslld	$32-25,%ymm5,%ymm5
	vpxor	%ymm8,%ymm5,%ymm5
	vpsrld	$25,%ymm4,%ymm8
	vpslld	$32-25,%ymm4,%ymm4
	vpxor	%ymm8,%ymm4,%ymm4
	vmovdqa	128(%rbp),%ymm8
	vpalignr	$12,%ymm7,%ymm7,%ymm7
	vpalignr	$8,%ymm11,%ymm11,%ymm11
	vpalignr	$4,%ymm15,%ymm15,%ymm15
	vpalignr	$12,%ymm6,%ymm6,%ymm6
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$4,%ymm14,%ymm14,%ymm14
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	movq	8(%rbp),%rdx
	mulxq	%r10,%r10,%rax
	addq	%r10,%r14
	mulxq	%r11,%r11,%r9
	adcq	%r11,%r15
	adcq	$0,%r9
	imulq	%r12,%rdx
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	addq	%rax,%r15
	adcq	%rdx,%r9
	hap_poly_reduce
	leaq	32(%rdi),%rdi
	decq	%rcx
	jg	415b
	decq	%r8
	jge	416b
	vpaddd	200b(%rip),%ymm3,%ymm3
	vpaddd	64(%rbp),%ymm7,%ymm7
	vpaddd	96(%rbp),%ymm11,%ymm11
	vpaddd	256(%rbp),%ymm15,%ymm15
	vpaddd	200b(%rip),%ymm2,%ymm2
	vpaddd	64(%rbp),%ymm6,%ymm6
	vpaddd	96(%rbp),%ymm10,%ymm10
	vpaddd	224(%rbp),%ymm14,%ymm14
	vpaddd	200b(%rip),%ymm1,%ymm1
	vpaddd	64(%rbp),%ymm5,%ymm5
	vpaddd	96(%rbp),%ymm9,%ymm9
	vpaddd	192(%rbp),%ymm13,%ymm13
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	64(%rbp),%ymm4,%ymm4
	vpaddd	96(%rbp),%ymm8,%ymm8
	vpaddd	160(%rbp),%ymm12,%ymm12
	vmovdqa	%ymm0,128(%rbp)
	vperm2i128	$0x02,%ymm3,%ymm7,%ymm0
	vperm2i128	$0x13,%ymm3,%ymm7,%ymm7
	vperm2i128	$0x02,%ymm11,%ymm15,%ymm3
	vperm2i128	$0x13,%ymm11,%ymm15,%ymm11
	vpxor	0(%rsi),%ymm0,%ymm0
	vpxor	32(%rsi),%ymm3,%ymm3
	vpxor	64(%rsi),%ymm7,%ymm7
	vpxor	96(%rsi),%ymm11,%ymm11
	vmovdqu	%ymm0,0(%rdi)
	vmovdqu	%ymm3,32(%rdi)
	vmovdqu	%ymm7,64(%rdi)
	vmovdqu	%ymm11,96(%rdi)
	vmovdqa	128(%rbp),%ymm0
	vperm2i128	$0x02,%ymm2,%ymm6,%ymm3
	vperm2i128	$0x13,%ymm2,%ymm6,%ymm6
	vperm2i128	$0x02,%ymm10,%ymm14,%ymm2
	vperm2i128	$0x13,%ymm10,%ymm14,%ymm10
	vpxor	128(%rsi),%ymm3,%ymm3
	vpxor	160(%rsi),%ymm2,%ymm2
	vpxor	192(%rsi),%ymm6,%ymm6
	vpxor	224(%rsi),%ymm10,%ymm10
	vmovdqu	%ymm3,128(%rdi)
	vmovdqu	%ymm2,160(%rdi)
	vmovdqu	%ymm6,192(%rdi)
	vmovdqu	%ymm10,224(%rdi)
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm3
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm5
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm9
	vpxor	256(%rsi),%ymm3,%ymm3
	vpxor	288(%rsi),%ymm1,%ymm1
	vpxor	320(%rsi),%ymm5,%ymm5
	vpxor	352(%rsi),%ymm9,%ymm9
	vmovdqu	%ymm3,256(%rdi)
	vmovdqu	%ymm1,288(%rdi)
	vmovdqu	%ymm5,320(%rdi)
	vmovdqu	%ymm9,352(%rdi)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm3
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x02,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm12
	vmovdqa	%ymm3,%ymm8
	movq	$384,%rcx
	leaq	384(%rsi),%rsi
	subq	$384,%rbx
	jmp	422f

// seal_avx2_320
417:
	vmovdqa	%ymm0,%ymm1
	vmovdqa	%ymm0,%ymm2
	vmovdqa	%ymm4,%ymm5
	vmovdqa	%ymm4,%ymm6
	vmovdqa	%ymm8,%ymm9
	vmovdqa	%ymm8,%ymm10
	vpaddd	205b(%rip),%ymm12,%ymm13
	vpaddd	205b(%rip),%ymm13,%ymm14
	vmovdqa	%ymm4,%ymm7
	vmovdqa	%ymm8,%ymm11
	vmovdqa	%ymm12,160(%rbp)
	vmovdqa	%ymm13,192(%rbp)
	vmovdqa	%ymm14,224(%rbp)
	movq	$10,%r10

// seal_avx2_320_rounds
418:
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	hap_chacha_round %ymm2, %ymm6, %ymm10, %ymm14
	vpalignr	$12,%ymm14,%ymm14,%ymm14
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$4,%ymm6,%ymm6,%ymm6
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	hap_chacha_round %ymm2, %ymm6, %ymm10, %ymm14
	vpalignr	$4,%ymm14,%ymm14,%ymm14
	vpalignr	$8,%ymm10,%ymm10,%ymm10
	vpalignr	$12,%ymm6,%ymm6,%ymm6
	decq	%r10
	jne	418b
	vpaddd	200b(%rip),%ymm0,%ymm0
	vpaddd	200b(%rip),%ymm1,%ymm1
	vpaddd	200b(%rip),%ymm2,%ymm2
	vpaddd	%ymm7,%ymm4,%ymm4
	vpaddd	%ymm7,%ymm5,%ymm5
	vpaddd	%ymm7,%ymm6,%ymm6
	vpaddd	%ymm11,%ymm8,%ymm8
	vpaddd	%ymm11,%ymm9,%ymm9
	vpaddd	%ymm11,%ymm10,%ymm10
	vpaddd	160(%rbp),%ymm12,%ymm12
	vpaddd	192(%rbp),%ymm13,%ymm13
	vpaddd	224(%rbp),%ymm14,%ymm14
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm3
	vpand	206b(%rip),%ymm3,%ymm3
	vmovdqa	%ymm3,0(%rbp)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm8
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm12
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm5
	vperm2i128	$0x02,%ymm2,%ymm6,%ymm9
	vperm2i128	$0x02,%ymm10,%ymm14,%ymm13
	vperm2i128	$0x13,%ymm2,%ymm6,%ymm2
	vperm2i128	$0x13,%ymm10,%ymm14,%ymm6
	jmp	421f

// seal_avx2_192
419:
	vmovdqa	%ymm0,%ymm1
	vmovdqa	%ymm0,%ymm2
	vmovdqa	%ymm4,%ymm5
	vmovdqa	%ymm4,%ymm6
	vmovdqa	%ymm8,%ymm9
	vmovdqa	%ymm8,%ymm10
	vpaddd	205b(%rip),%ymm12,%ymm13
	vmovdqa	%ymm12,%ymm11
	vmovdqa	%ymm13,%ymm15
	movq	$10,%r10

// seal_avx2_192_rounds
420:
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$12,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$4,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$12,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$4,%ymm5,%ymm5,%ymm5
	hap_chacha_round %ymm0, %ymm4, %ymm8, %ymm12
	vpalignr	$4,%ymm12,%ymm12,%ymm12
	vpalignr	$8,%ymm8,%ymm8,%ymm8
	vpalignr	$12,%ymm4,%ymm4,%ymm4
	hap_chacha_round %ymm1, %ymm5, %ymm9, %ymm13
	vpalignr	$4,%ymm13,%ymm13,%ymm13
	vpalignr	$8,%ymm9,%ymm9,%ymm9
	vpalignr	$12,%ymm5,%ymm5,%ymm5
	decq	%r10
	jne	420b
	vpaddd	%ymm2,%ymm0,%ymm0
	vpaddd	%ymm2,%ymm1,%ymm1
	vpaddd	%ymm6,%ymm4,%ymm4
	vpaddd	%ymm6,%ymm5,%ymm5
	vpaddd	%ymm10,%ymm8,%ymm8
	vpaddd	%ymm10,%ymm9,%ymm9
	vpaddd	%ymm11,%ymm12,%ymm12
	vpaddd	%ymm15,%ymm13,%ymm13
	vperm2i128	$0x02,%ymm0,%ymm4,%ymm3
	vpand	206b(%rip),%ymm3,%ymm3
	vmovdqa	%ymm3,0(%rbp)
	vperm2i128	$0x13,%ymm0,%ymm4,%ymm0
	vperm2i128	$0x13,%ymm8,%ymm12,%ymm4
	vperm2i128	$0x02,%ymm1,%ymm5,%ymm8
	vperm2i128	$0x02,%ymm9,%ymm13,%ymm12
	vperm2i128	$0x13,%ymm1,%ymm5,%ymm1
	vperm2i128	$0x13,%ymm9,%ymm13,%ymm5

// seal_avx2_short
421:
	movq	%r8,%r8
	call	208b
	xorq	%rcx,%rcx

// seal_avx2_short_hash_remainder
422:
	cmpq	$16,%rcx
	jb	423f
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mul
	subq	$16,%rcx
	addq	$16,%rdi
	jmp	422b

// seal_avx2_short_loop
423:
	cmpq	$32,%rbx
	jb	424f
	subq	$32,%rbx
	vpxor	(%rsi),%ymm0,%ymm0
	vmovdqu	%ymm0,(%rdi)
	leaq	32(%rsi),%rsi
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mul
	addq	16(%rdi),%r10
	adcq	24(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mul
	leaq	32(%rdi),%rdi
	vmovdqa	%ymm4,%ymm0
	vmovdqa	%ymm8,%ymm4
	vmovdqa	%ymm12,%ymm8
	vmovdqa	%ymm1,%ymm12
	vmovdqa	%ymm5,%ymm1
	vmovdqa	%ymm9,%ymm5
	vmovdqa	%ymm13,%ymm9
	vmovdqa	%ymm2,%ymm13
	vmovdqa	%ymm6,%ymm2
	jmp	423b

// seal_avx2_short_tail
424:
	cmpq	$16,%rbx
	jb	425f
	subq	$16,%rbx
	vpxor	(%rsi),%xmm0,%xmm3
	vmovdqu	%xmm3,(%rdi)
	leaq	16(%rsi),%rsi
	addq	0(%rdi),%r10
	adcq	8(%rdi),%r11
	adcq	$1,%r12
	hap_poly_mul
	leaq	16(%rdi),%rdi
	vextracti128	$1,%ymm0,%xmm0

// seal_avx2_exit
425:
	vzeroupper
	jmp	426f

// seal_sse_tail_16
426:
	testq	%rbx,%rbx
	jz	430f
	movq	%rbx,%r8
	movq	%rbx,%rcx
	leaq	-1(%rsi,%rbx,1),%rsi
	pxor	%xmm15,%xmm15

// seal_sse_tail_16_compose
427:
	pslldq	$1,%xmm15
	pinsrb	$0,(%rsi),%xmm15
	leaq	-1(%rsi),%rsi
	decq	%rcx
	jne	427b
	pxor	%xmm0,%xmm15
	movq	%rbx,%rcx
	movdqu	%xmm15,%xmm0

// seal_sse_tail_16_extract
428:
	pextrb	$0,%xmm0,(%rdi)
	psrldq	$1,%xmm0
	addq	$1,%rdi
	subq	$1,%rcx
	jnz	428b

// process_partial_block
429:
	leaq	207b(%rip),%r15
	shlq	$4,%rbx
	pand	-16(%r15,%rbx,1),%xmm15
	movq	%xmm15,%r13
	pextrq	$1,%xmm15,%r14
	addq	%r13,%r10
	adcq	%r14,%r11
	adcq	$1,%r12
	hap_poly_mul

// do_length_block
430:
	addq	32(%rbp),%r10
	adcq	40(%rbp),%r11
	adcq	$1,%r12
	hap_poly_mul
	movq	%r10,%r13
	movq	%r11,%r14
	movq	%r12,%r15
	subq	$-5,%r10
	sbbq	$-1,%r11
	sbbq	$3,%r12
	cmovcq	%r13,%r10
	cmovcq	%r14,%r11
	cmovcq	%r15,%r12
	addq	16(%rbp),%r10
	adcq	24(%rbp),%r11
	addq	$320,%rsp
	popq	%r9
	movq	%r10,(%r9)
	movq	%r11,8(%r9)
	popq	%r15
	popq	%r14
	popq	%r13
	popq	%r12
	popq	%rbx
	popq	%rbp
// done
431:

.purgem hap_poly_reduce
.purgem hap_poly_mul
.purgem hap_poly_mulx
.purgem hap_chacha_round
.purgem hap_init_eight
"#,
            inlateout("rdi") data => _,
            inlateout("rsi") decrypt => _,
            inlateout("rdx") len => _,
            inlateout("rcx") aad => _,
            inlateout("r8") aad_len => _,
            in("r9") ctx,
            lateout("rax") _,
            lateout("r10") _,
            lateout("r11") _,
            lateout("ymm0") _,
            lateout("ymm1") _,
            lateout("ymm2") _,
            lateout("ymm3") _,
            lateout("ymm4") _,
            lateout("ymm5") _,
            lateout("ymm6") _,
            lateout("ymm7") _,
            lateout("ymm8") _,
            lateout("ymm9") _,
            lateout("ymm10") _,
            lateout("ymm11") _,
            lateout("ymm12") _,
            lateout("ymm13") _,
            lateout("ymm14") _,
            lateout("ymm15") _,
            options(att_syntax, raw),
        );
    }
}
