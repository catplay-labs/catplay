# V851S SPL boot from SPI NOR (LY2872 / LY8952)

Both 64 MiB DDR2 / 16 MiB SPI NOR V851S boards (LY2872 and LY8952) share
`0002-ly2872-spl-nor.patch`, `../board/board.config`, `../board/nor.config`,
and `../ly2872.its` (keeping the `SPL_SUNXI_LY2872_NOR` Kconfig option and
`ly2872` FIT configuration name).

Apply `0002-ly2872-spl-nor.patch` after the pinned CatPlay V851S patches
(including 0017 pinmux, 0028 DRAM parameters, 0036 FEL recovery, 0039/0075
SPI-NAND/SPIF SPL, 0042 ARMv7 SPL D-cache, and 0043 FIT hash verify). It
extends the existing sunxi SPI NOR reader on U-Boot
`3cb2cbbc75aa7fe2391f662607d6b2f46c1292a7`. The NCAT2 controller is SPI0 at
`0x04025000`, with PC0–PC5 configured to function 4 (`SUN50I_GPC_SPI0`).
`spi0_init()` resets the BootROM's DMA and clock state, drives SPI0 at 60 MHz
(`PERIPH0(300M) / 5`, `CCTL=0`), resets the controller and FIFOs, and uses
manual active-low CS. After `spi0_init()`, SPL enables ARMv7 MMU/D-cache
(`SPL_SUNXI_DCACHE`), probes JEDEC ID (`0x9f`) and the Flash QE status bit
(`0x05` bit 6 for Macronix `0xc2`, `0x35` bit 1 otherwise) to select `0x6B`
quad-output reads (1 dummy byte, `SUN6I_SPI0_BCC_QUAD_EN`) with `0x0B`
fast-read fallback, and drains the RX FIFO in up to 64 KiB bursts using 32-bit
word reads (with byte-wide tail reads).

Merge `../board/board.config` and `../board/nor.config` over `v851s_defconfig`
(plus `v851s_defconfig_fel` for FEL mode). Keep `SPL_SPI_SUNXI`,
`SPL_SUNXI_LY2872_NOR`, `SPL_SUNXI_DCACHE`, `SPL_LOAD_FIT`, `SPL_OS_BOOT`,
`SPL_FIT_HASH_VERIFY`, `SPL_FIT_IMAGE_TINY`, `SPL_CRC32`, `SUNXI_FEL_RECOVERY`,
and `SUNXI_DRAM_MAX_SIZE=0x04000000` enabled. Set `SPL_OF_LIBFDT_ASSUME_MASK=0`
for full libfdt checks. Leave `SPL_OS_BOOT_ARGS`, `SPL_SPI_LOAD`, SPL
decompression (`SPL_GZIP`, `SPL_LZMA`), and NAND/SPIF loaders disabled. The
patch also reads the FEL eGON header at `0x28000` when
`CONFIG_SPL_TEXT_BASE == 0x28060` so FEL U-Boot proper respects the 64 MiB
DRAM cap. Yocto builds `spl/sunxi-spl.bin` with `KCFLAGS=-O3` and FEL
`u-boot.bin` with `KCFLAGS=-Oz`. The production SPL follows BootROM media 3
(`BOOT_DEVICE_SPI`). The separate FEL build uses CatPlay's forced BOARD return.

Reserve NOR `[0, 0x80000)` for eGON SPL. Put one FIT at
`SYS_SPI_U_BOOT_OFFS=0x80000`, ending no later than `0xf00000` exclusive.
Use `mkimage -E -B 0x200` for external data with relative offsets. The FIT
metadata is limited to 64 KiB. Give the default configuration a description,
one reference per row below and no firmware property. Use one-cell loads,
`arch = "arm"`, `compression = "none"` and `hash-1 { algo = "crc32"; };` on
all three images.

| Reference | Type | Load address | Requirements |
| --- | --- | --- | --- |
| kernel | kernel | 0x41000000 | Linux zImage, os = "linux", entry = 0x41000000, max 0x1000000 |
| fdt | flat_dt | 0x43000000 | At most 64 KiB, with bootargs and the EROFS initrd range in /chosen |
| loadables | ramdisk | 0x43400000 | One EROFS image up to 0xb80000 bytes (below ramoops at 0x43f80000), omit os; combined FIT <= 0xe80000 |

The simple FIT loader appends a device tree for each Linux payload. Omitting
`os` on the EROFS loadable keeps the kernel's DTB in `spl_image.fdt_addr`.
With `SPL_OS_BOOT_ARGS` disabled, common SPL passes that pointer to ARM in r2.
CRC32 detects corruption and provides no authentication. The board checks
the fixed load windows before SPL reads payloads. Rejected images disable
D-cache and return through SPL's failed-device path. Controller timeouts and
RX FIFO overflows panic. Both use the existing CatPlay FEL hooks.
