// SPDX-License-Identifier: GPL-2.0
/* LY2872 NOR boot only. The FEL probes do not touch SPI3 or the PH pins. */
#include "loader.h"
#include "../kernel/ly2872-led/ly2872-led-frame.h"

#define PH_CFG1       0x02000154u
#define PH_LED_MASK   (0xffu << 12)     /* PH11, PH12 only */
#define SPI3_CLK      0x0200194cu
#define SPI_BGR       0x0200196cu
#define SPI3_BUS      ((1u << 19) | (1u << 3))  /* reset release and bus gate */

#define SPI3          0x04028000u
#define GCR           (SPI3 + 0x04)
#define TCR           (SPI3 + 0x08)
#define FCR           (SPI3 + 0x18)
#define FSR           (SPI3 + 0x1c)
#define MBC           (SPI3 + 0x30)
#define MTC           (SPI3 + 0x34)
#define BCC           (SPI3 + 0x38)
#define TXD           (SPI3 + 0x200)
#define FIFO_DEPTH    64u
#define SOFT_RESET    (1u << 31)
#define START         (1u << 31)

static u32 send_red(u64 deadline)
{
    u8 frame[LY2872_LED_FRAME_SIZE];
    ly2872_led_encode(frame, LY2872_LED_LEVEL, 0, 0);

    W32(GCR, SOFT_RESET);
    while (R32(GCR) & SOFT_RESET)
        if (ticks() >= deadline)
            return 1;

    /* Mode 0, normal sampling, discard RX, manual CS. No CS pin is muxed. */
    const u32 mode = (1u << 13) | (1u << 8) | (1u << 6) | (1u << 2);
    W32(TCR, mode);
    W32(GCR, (1u << 7) | (1u << 1) | 1u);  /* pause on empty, master, enable */
    W32(FCR, (1u << 31) | (1u << 15));
    W32(BCC, sizeof(frame));
    W32(MBC, sizeof(frame));
    W32(MTC, sizeof(frame));

    /* One continuous exchange, including the low intervals at both ends. */
    u32 pos = 0;
    while (pos < FIFO_DEPTH)
        W8(TXD, frame[pos++]);
    W32(TCR, mode | START);
    while (pos < sizeof(frame)) {
        u32 used = (R32(FSR) >> 16) & 0xffu;
        if (ticks() >= deadline)
            return 2;
        while (used < FIFO_DEPTH && pos < sizeof(frame)) {
            W8(TXD, frame[pos++]);
            used++;
        }
    }
    while (R32(TCR) & START)
        if (ticks() >= deadline)
            return 3;
    return 0;
}

u32 ly2872_boot_red(void)
{
    const u32 pins = R32(PH_CFG1);
    const u32 bus = R32(SPI_BGR);
    const u32 clk = R32(SPI3_CLK);

    /* V853 CCU: pll-periph-300M / 2^3 / 12 = 3.125 MHz. Like Linux's
     * sun50i-r329-spi path, use the module clock directly, without a CCR. */
    W32(SPI_BGR, bus & ~SPI3_BUS);
    W32(SPI3_CLK, (1u << 31) | (1u << 24) | (3u << 8) | 11u);
    W32(SPI_BGR, bus | SPI3_BUS);
    W32(PH_CFG1, (pins & ~PH_LED_MASK) | (0x66u << 12));

    /* 3072 bytes take 7.86 ms. Bound all polling with one 20 ms budget. */
    u32 status = send_red(ticks() + 20u * 24000u);
    W32(PH_CFG1, pins);
    W32(SPI_BGR, bus & ~SPI3_BUS);
    W32(SPI3_CLK, clk);
    W32(SPI_BGR, bus);
    return status;
}
