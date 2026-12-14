#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#define __iomem
typedef uint16_t u16;
enum { MUSB_RXCSR, MUSB_RXCSR_FLUSHFIFO = 0x10, MUSB_RXCSR_P_WZC_BITS = 0x45 };
struct musb { void *mregs; };
struct musb_hw_ep { void *regs; };
struct musb_ep { struct musb_hw_ep *hw_ep; };
struct musb_request { struct musb_ep *ep; int epnum, tx; };
static unsigned char fifo[] = { 0x42, 0x13, 0x00, 0xff };
static unsigned char received[sizeof(fifo)];
static int pending = 1, completed, flushed, transmitted;
static void trace_musb_req_start(struct musb_request *req) { (void)req; }
static void musb_ep_select(void *regs, int ep) { (void)regs; assert(ep == 1); }
static void txstate(struct musb *musb, struct musb_request *req)
{ (void)musb; (void)req; transmitted++; }
static void rxstate(struct musb *musb, struct musb_request *req)
{
    (void)musb; (void)req;
    if (pending) {
        memcpy(received, fifo, sizeof(fifo));
        pending = 0;
        completed++;
    }
}
/* Retained in the harness so the original implementation compiles and fails. */
static u16 __attribute__((unused)) musb_readw(void *regs, int offset)
{ (void)regs; (void)offset; return pending; }
static void __attribute__((unused)) musb_writew(void *regs, int offset, u16 value)
{
    (void)regs; (void)offset;
    if (value & MUSB_RXCSR_FLUSHFIFO) { pending = 0; flushed++; }
}

/* PRODUCTION_FUNCTION */

int main(void)
{
    struct musb musb = {0};
    struct musb_hw_ep hw = {0};
    struct musb_ep ep = {&hw};
    struct musb_request req = {&ep, 1, 0};
    musb_ep_restart(&musb, &req);
    assert(completed == 1 && !pending && !flushed);
    assert(memcmp(received, fifo, sizeof(fifo)) == 0);
    musb_ep_restart(&musb, &req);
    assert(completed == 1 && !flushed);
    req.tx = 1;
    musb_ep_restart(&musb, &req);
    assert(transmitted == 1 && completed == 1 && !flushed);
    puts("PASS buffered OUT packet survives request queueing");
}
