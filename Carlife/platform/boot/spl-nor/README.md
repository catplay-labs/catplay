# LY2872 SPL boot from SPI NOR

Apply `0002-ly2872-spl-nor.patch` after the pinned CatPlay V851S patches.
It extends the existing sunxi SPI NOR reader on U-Boot
`3cb2cbbc75aa7fe2391f662607d6b2f46c1292a7`. The NCAT2 controller is SPI0 at
`0x04025000`. CatPlay patch 0017 already selects PC0–PC5 function 4.
The reset sequence and byte-wide RXD accesses follow V851S xfel register settings.
Each 24-bit READ carries up to 60 data bytes plus four command bytes in the 64-byte FIFO.

Merge `board/board.config` and `board/nor.config` over `v851s_defconfig`.
Keep `SPL_SPI_SUNXI`, `SPL_SUNXI_LY2872_NOR`, `SPL_LOAD_FIT`, `SPL_OS_BOOT`,
`SPL_FIT_HASH_VERIFY`, `SPL_CRC32` and `SUNXI_FEL_RECOVERY` enabled.
Set `SPL_OF_LIBFDT_ASSUME_MASK=0` for full libfdt checks. Leave
`SPL_OS_BOOT_ARGS`, SPL decompression and both NAND loaders disabled.
The production SPL follows BootROM media 3 (`BOOT_DEVICE_SPI`).
The separate FEL build uses CatPlay's forced BOARD return.

Reserve NOR `[0, 0x80000)` for eGON SPL. Put one FIT at
`SYS_SPI_U_BOOT_OFFS=0x80000`, ending no later than `0xf00000` exclusive.
Use `mkimage -E -B 0x200` for external data with relative offsets. The FIT
metadata is limited to 64 KiB. Give the default configuration a description,
one reference per row below and no firmware property. Use one-cell loads,
`arch = "arm"`, `compression = "none"` and `hash-1 { algo = "crc32"; };` on
all three images.

| Reference | Type | Load address | Requirements |
| --- | --- | --- | --- |
| kernel | kernel | 0x41000000 | Linux zImage, os = "linux", entry = 0x41000000 |
| fdt | flat_dt | 0x43000000 | At most 64 KiB, with bootargs and the EROFS initrd range in /chosen |
| loadables | ramdisk | 0x43400000 | One EROFS image up to 0xb80000 bytes (below ramoops at 0x43f80000), omit os; combined FIT <= 0xe80000 |

The simple FIT loader appends a device tree for each Linux payload. Omitting
`os` on the EROFS loadable keeps the kernel's DTB in `spl_image.fdt_addr`.
With `SPL_OS_BOOT_ARGS` disabled, common SPL passes that pointer to ARM in r2.
CRC32 detects corruption and provides no authentication. The board checks
the fixed load windows before SPL reads payloads. Rejected images return
through SPL's failed-device path. Controller timeouts panic. Both use the
existing CatPlay FEL hooks.
