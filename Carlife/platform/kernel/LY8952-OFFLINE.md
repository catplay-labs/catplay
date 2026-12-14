# LY8952 offline kernel and SDIO build

This path builds Linux 7.2.7 and AIC8800D80 SDIO modules for the V851S LY8952
with 64 MiB RAM and 16 MiB NOR. It produces an isolated inspection stage.
It has no boot, AP, Bluetooth, MFi or flash acceptance. The DT deliberately
disables SDIO, UART2, MFi I2C and NOR until board sequencing is implemented
from the validated factory evidence. It must not be packed as a runnable image.

The existing LY2872 kernel, RTL scripts, stages and radio startup are unchanged.
The official firmware baseline remains
`catplay-labs/catplay-firmware@bd33f3286a7bac6b2569d331441332ccf3201f54`.

## Inputs and command

`yocto/ly8952-sources.lock.json` pins the Linux archive and
`radxa-pkg/aic8800@6e076049b719ac2ff7ce5c92786a680407b11cdb` archive.
The AIC archive was obtained through the GitHub API tarball endpoint. For
GitHub access use local `gh`, for example:

```sh
gh api repos/radxa-pkg/aic8800/tarball/6e076049b719ac2ff7ce5c92786a680407b11cdb > aic8800-6e076049b719ac2ff7ce5c92786a680407b11cdb.tar.gz
```

Run in a Linux environment with GCC 12.2 `arm-linux-gnueabihf-`, kernel host
build dependencies, `patch`, `tar`, `modinfo` and `depmod`. Use a fresh,
independent output directory. No network access is needed during the build.

```sh
python3 Carlife/platform/scripts/p2l-ly8952-kernel.py \
  --linux-archive /cache/linux-7.2.7.tar.xz \
  --aic-archive /cache/aic8800-6e076049b719ac2ff7ce5c92786a680407b11cdb.tar.gz \
  --output /output/ly8952-offline --jobs 2
```

The script verifies archive and upstream patch hashes before applying patches.
It applies the existing V851S/USB/accessory/diagnostic kernel patches, excluding
the RTL8733BS Bluetooth patch. It merges the shared Thumb2/Os/GZIP/EROFS-Zstd
configuration with `ly8952.fragment`. EROFS compression level 22 and 64 KiB
clusters belong to image packing; this command does not build a filesystem.

For AIC it first applies the local pre-patches, then extracts complete
`diff --git a/src/SDIO/` sections from the locked Debian patch series, preserving
exact text and order, and applies local post-patches. All applications use
`--fuzz=0`. Non-SDIO patches are excluded explicitly. In the pinned archive,
the USB firmware patch has incompatible line endings and the packaging series
contains newer API fixes missing from SDIO. Applying unrelated USB changes
would not establish UART Bluetooth support.

The driver uses upstream Linux SDIO/cfg80211 and `request_firmware`, with
private Allwinner/Rockchip platform hooks, out-of-band GPIO and SDIO HCI
disabled. Only `aic8800_bsp.ko` and `aic8800_fdrv.ko` are intended for staging.
`aic8800_btlpm` provides power management/rfkill, not UART HCI initialization.
The separate official GPL-2.0-or-later AIC H4 serdev patch is copied unchanged
from the fixed firmware baseline; `patches-linux-ly8952/source.json` records
its original path and hash. A follow-up patch logs registration errors.
The resulting `hci_uart.ko` includes native AIC H4 transport, with RTL and H5
disabled. USB `aic_btusb` cannot drive this board's UART2.

## Evidence and remaining board work

Two independently read factory backups of `26020411.8952.1` are each
16,777,216 bytes and have SHA256
`97a4d2a92737d7aeea0f0c47cdd45250a30354122d5d791525b7ab12fe63a9d0`.
The embedded DTB at full-image offset `0x4c400`, length 108,243, has SHA256
`2ec6e9a49721f5ef92c05069bfc549faa81c1739880c43c968b3fa49b139389e`.
It is identical to the historical `ly8952-embedded.dtb` used for inspection.
No factory binary is stored in this repository.

That DT identifies SDIO1 on PE0–PE5, UART2 on PE10–PE13, the board's private
power control PE6, BT reset PE7, and WLAN chip enable PE8. The disabled vendor
BT/btlpm node is not proof of active wake wiring. These names alone do not
establish reset polarity or a safe power/reset sequence.

The factory log identifies AIC8800D80 rev7/subrev82/H. The BSP loads u02 BT
patch table, ADID, patch and ext0 over SDIO, then `fmacfw_8800d80_h_u02.bin`.
Its BT patch table configures 500000 baud, flow control enabled, LPM disabled
and mode 5; the log records UART2 at 500000 baud. The modern BSP otherwise
overwrites the table with its generic 1500000 default. The local D80 patch adds
`AICBT_UART_BAUD_500K = 500000` and selects it in the D80 controller record.
The build decodes `aicbt_info` directly from the compiled ARM module and refuses
staging unless baud=500000, flow control=1, LPM=0, mode=5, UART port=2 and
TX power=0x6f2f. This check catches a return to the generic 1.5M setting. Historical warm-state N_HCI attach supports H4 framing. Native H4 serdev is
compiled with an explicit 500000 DT speed; the UART and Bluetooth node remain
disabled. Cold-start power sequencing and firmware-ready dependencies still
require implementation and hardware validation. No Tina
H4 attach, private reset service or vendor application takeover is introduced.

Firmware names and a board match are insufficient to stage a modern driver
bundle. Firmware ABI, RF calibration, power settings and redistribution notices
must be checked against this exact chip/board before copying anything. This
build stages no firmware. The historical MFi bus 3/address 0x10 is recorded in the machine profile; it
has not been revalidated under Linux 7.2. NOR partition policy, power and reset
timing, radio coexistence and real hardware behavior remain open.

`yocto/boards/ly8952/factory-evidence.json` records backup/DT hashes, chip and
bus evidence, firmware extraction offsets and hashes. All seven extracted
files were rehashed against the extraction receipt. With `CONFIG_USE_FW_REQUEST=y`,
the modern driver requests their basenames directly under `/lib/firmware`,
including `aic_userconfig_8800d80.txt`; its legacy `CONFIG_AIC_FW_PATH` is not
used for this loading path. The H variant selects the same h_u02 WiFi and u02
BT filenames. Filename/branch agreement establishes a static mapping, while
modern firmware message ABI compatibility remains unvalidated. The factory
RF user configuration is retained with its evidence and is not replaced by
the archive's generic calibration. No extracted file is copied into `stage/`.

## Outputs

The output contains command argv/cwd records, full per-command logs, effective
`.config`, `System.map`, kernel and driver symbol maps, module vermagic and
import-resolution checks, ARM ELF attributes, `size -A`, DT compilation and
decompilation, artifact SHA256/size and a machine-readable manifest.

`stage/` contains zImage, the inspection DTB, effective configuration and
installed/stripped modules. It intentionally lacks `firmware/` and `radio-start`,
so the existing Yocto native-stage validator refuses it as a complete board
payload. Do not copy LY2872's RTL stage to fill those gaps.

The pinned upstream tree retains its licenses and notices. Debian identifies
`src/*` as GPL-2, packaging as GPL-3+, and its patches as the same license as
`src/`; inspect the original per-file notices before distributing source or
firmware. Local kernel compatibility patches use GPL-2.0. Generated objects,
firmware, calibration, captures and backups must stay outside Git.

## Runtime defects and acceptance limits

Factory #83 kernel disassembly establishes logical/physical GPIO mapping:
private `bt_wifi_pwr=1` drives PE6 low (on), while `=0` drives PE6 high (off).
Private `bt_rst=1` drives PE7 high and `=0` drives PE7 low. The historical warm
reset pulses PE7 high before returning low. This differs from LY2872; the
vendor six-cell GPIO data must not be copied as a modern active-low flag.
PE8 is a separate WLAN chip enable with vendor invert=0. The full cold-start
sequence and waveforms remain unvalidated, so this change does not add a
power/reset sequence or enable the inspection DT's radio nodes.

The pinned driver's `aicwf_sdio_probe` ignores
`aicwf_rwnx_sdio_platform_init` failure and calls `aicwf_hostif_ready` anyway.
This defect is **not fixed** here. Proper repair must establish ownership of
`g_rwnx_plat`, wiphy, bus threads and IRQs across failed probe cleanup. A
`modprobe` return or the current hostif completion is insufficient evidence of
firmware/platform success. Future UART startup must require the first real
netdev and a trustworthy firmware-ready signal; native automatic probing still
needs an explicit dependency on shared power and firmware completion.

The firmware MAC path already populates `wiphy->perm_addr` and the first
netdev, and Linux copies a `NET_ADDR_PERM` address to `ndev->perm_addr`.
However, when firmware MAC data has zero leading bytes this vendor driver can
create an `88:00:33:77:xx:xx` address with random tail bytes. Format checks and
`ethtool -P` therefore cannot prove factory identity. Compare the first netdev
against factory evidence across multiple cold starts. Additional virtual
interfaces use derived addresses and are unsuitable for that check. No
identity fallback or change to `p2l-device` is added.
