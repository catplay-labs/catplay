# V851S NOR firmware (LY2872 / LY8952)

[简体中文](README.zh-CN.md) · [CarLife application](../README.md) · [Source pins](yocto/p2l-sources.lock.json) · [SPL NOR boot](boot/spl-nor/README.md) · [p2l-device](tools/p2l-device/README.md)

This external Yocto layer (`meta-p2l`) targets two Allwinner V851S boards with 64 MiB DDR2 RAM and 16 MiB SPI NOR, selected with `P2L_MACHINE` (`ly2872` by default, or `ly8952`). The upstream V851S3 128 MiB NAND profile uses a different memory map and is not inherited.

* **LY2872** (`P2L_MACHINE=ly2872`): RTL8733BS combo radio (`8733bs` on SDIO1, native H5 serdev on UART2 with PE7 active-high enable) and MFi v2 on I2C bus 3 address `0x10`.
* **LY8952** (`P2L_MACHINE=ly8952`): AIC8800D80 combo radio (`aic8800_bsp`/`aic8800_fdrv` on SDIO1, native AIC H4 serdev at 500000 baud with RTS/CTS on UART2, PE6 active-low power rail and PE7 active-low reset) and MFi v3 on I2C bus 3 address `0x10`. ([kernel/LY8952-OFFLINE.md](kernel/LY8952-OFFLINE.md) retains the earlier standalone Linux 7.2.7 offline kernel inspection notes and factory evidence.)

Choose `p2l-carlife-image` (EROFS Zstd) for the CarLife bridge with automatic startup, or `p2l-base-image` (EROFS LZ4HC) for a base system without the bridge or a mounted `/persist`. Both images use this fork's `p2l-system-web` console. The system manages D-Bus, BlueZ, `hostapd`, `udhcpd`, Dropbear SSH (per-device Ed25519 host key), USB gadget switching (`adbd`/ACM/AOA), and [p2l-device](tools/p2l-device/README.md) for SID-based identity, next-boot name and Wi-Fi password updates, and scoped resets. On LY8952, when the AIC driver reports the random fallback prefix `88:00:33:77:xx:xx`, `p2l-device` keeps that address in `factory_mac` for diagnostics and applies a deterministic SID-derived local unicast MAC (`02:<last 5 SID bytes>`) and `LynxAir-<last 4 SID hex>` default name. On `p2l-carlife-image`, BlueZ sets `AutoEnable = false` so the application registers iAP2 and configures the adapter alias before powering Bluetooth on; the application reads the generated `/etc/catplay/catplay.conf` snapshot, uses I2C bus 3 address `0x10` for MFi, and stores state in `/persist/p2l`.

[SPL](boot/spl-nor/README.md) uses CatPlay V851S DDR2 initialization, ARMv7 SPL D-cache, 60 MHz SPI0 NOR bursts (quad output `0x6B` when Flash QE is set, `0x0B` fallback), and FEL recovery to load a CRC32-checked external-data FIT from NOR `0x80000`. The 16-second boot watchdog stays armed until the USB debug gadget binds (`p2l-boot-ready`); `p2l-reboot-fel` triggers FEL via `RESTART2 "usb"`. On both boards, the built-in SPI3 status LED driver (`/dev/p2l-led`, with sun6i SPI DMA enabled so waveforms stay smooth during busy boot) fades in to steady violet on probe and base readiness (waiting for the head unit), breathes cyan-blue once the head unit is ready (waiting for a phone), fades off during active projection, and shows dim yellow on orderly reboot.

Both boards load Wi-Fi before Bluetooth via `/usr/libexec/p2l/radio-start` and wait up to 10 seconds for `/sys/class/net/wlan0/address` before starting `hci_uart async_probe=1`, without waiting for AP clients or rebinding the serial port on failure. If Wi-Fi fails or times out, it exits nonzero and still starts Bluetooth. LY2872 loads `8733bs`, then `crc-ccitt`, `btrtl`, and `hci_uart`; LY8952 loads `aic8800_fdrv` (which downloads BT patches over SDIO1 via `aic8800_bsp`), then `hci_uart`.

## Prepare a build

Use a Linux host or Linux containers, Python 3.11+, Docker, GitHub CLI (`gh`), Node.js, esbuild 0.28.1 and OpenSSL. Run the commands from `Carlife/platform` in a full Git clone. The [source bundle](scripts/p2l-source-bundle.py) includes working changes. Use a clean checkout for a release.

Supply your own verified 16 MiB full NOR backup for the target board and an offline Cargo cache with `registry/` and `git/` populated for all locked dependencies in `Cargo.lock` (including `openlife-rs` and the pure-Rust `catplay_opus` crates; `catplay-p2l` keeps the upstream native library recipe dependencies). Set `PUBLIC_CARGO_CACHE` to its absolute path. Keep credentials out of that cache. Keep backups, build caches and images local. The image embeds the generated AP passphrase from `build/wifi.inc`; protect `build/` and generate a separate key for each device (or change it later from the system Web console).

```sh
export P2L_MACHINE=ly2872  # Set this to ly8952 for the AIC8800D80 board.
python3 scripts/p2l-yocto-fetch.py
mkdir -p build
(umask 077; test -e build/wifi.inc || printf 'P2L_WIFI_PASSPHRASE = "%s"\n' "$(openssl rand -hex 16)" > build/wifi.inc)
npm install --prefix build/frontend esbuild@0.28.1
node ../system-web/tests/frontend/pack-assets.cjs "$PWD/build/frontend/node_modules/esbuild" \
  "$PWD/../system-web/assets" "$PWD/build/web-assets"

docker build -t p2l-platform:bookworm tools/p2l-yocto-container
docker volume create p2l-platform-output
docker run --rm --user 0 -v p2l-platform-output:/yocto p2l-platform:bookworm chown 1000:1000 /yocto
docker run -d --name p2l-platform-builder --security-opt seccomp=unconfined \
  -v "$(cd ../.. && pwd):/catplay:ro" -v "$PWD:/catplay/Carlife/platform" \
  -v p2l-platform-output:/yocto -v "${PUBLIC_CARGO_CACHE:?}:/cache:ro" \
  -w /catplay/Carlife/platform -e P2L_CARGO_CACHE_DIR=/cache \
  -e P2L_MACHINE="$P2L_MACHINE" \
  -e P2L_IMAGE="${P2L_IMAGE:-p2l-carlife-image}" p2l-platform:bookworm sleep infinity
docker exec p2l-platform-builder git config --global --add safe.directory /catplay
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh source-plan
python3 scripts/p2l-yocto-github.py
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh build
```

The container runs as UID 1000 and needs write access to `build/` and `out/`. The build selects `build/src/catplay-firmware-<sha>` from the lock file and always builds `p2l-recovery-image` alongside `P2L_IMAGE`. Yocto builds `linux-sunxi` (Linux 7.3.6), U-Boot SPL/proper, the board DTB, and the board radio stack together (`rtl8733bs` and `firmware-rtl8733bs` for `ly2872`; `aic8800`, `aic8800-fw-aic8800d80` and `aic8800-nvram` for `ly8952`). Use `gh` on the host for GitHub prefetch. The offline image checks verify radio firmware files and SHA-256 hashes. For custom mounts, set `P2L_CATPLAY_SOURCE` to the Git root containing `Carlife/system-web`.

## Verify before using hardware

Inspect `/yocto/ly2872-spl/tmp/deploy/images/ly2872/` (for `ly2872`) or `/yocto/ly8952/tmp/deploy/images/ly8952/` (for `ly8952`). Extract the complete EROFS image with the matching Yocto `fsck.erofs`. For `p2l-carlife-image`, pass the extracted `/usr/share/p2l/application-source.json` to [the exporter](scripts/p2l-yocto-export.py) via `--application-manifest` (omit it for `p2l-base-image`), together with `--machine <ly2872|ly8952>`, `--rootfs`, `--package-manifest`, and the full path `--recovery <deploy>/p2l-recovery-image-<machine>.rootfs.erofs-lz4hc` from the same deploy directory. Keep the adjacent `p2l-kernel/` directory; the exporter updates `linux,initrd-end` in the kernel-built DTB using the measured rootfs size and defaults to `out/yocto-<machine>-spl`. Run [the offline checks](tests/test_p2l_yocto_image.py) with `--artifacts`, `--erofs-tool`, `--dtc` and `--report`. The unified `fitImage` shares the 14.5 MiB (`0xe80000`-byte) NOR partition at `0x80000..0xf00000` (with EROFS bounded by `0xb80000` bytes inside DRAM `0x43400000..0x43f80000`, below `ramoops` at `0x43f80000`), leaving `0xf00000` onward for JFFS2 persistent storage.

## RAM recovery and installation

Run these commands from `Carlife/platform` with `P2L_MACHINE` set for the target board. They inspect the local export and show the plan without accessing hardware.

```sh
python3 scripts/p2l-recover.py "out/yocto-$P2L_MACHINE-spl"
python3 scripts/p2l-spl-install.py install "out/yocto-$P2L_MACHINE-spl"
python3 scripts/p2l-spl-install.py rollback --help
```

- **RAM recovery**. Connect one board in FEL and add `--execute --expected-sid <32-hex-digit-SID>` to the first command. The host needs Python 3.12+, `pyusb`, `pylibfdt` and `xfel`. Upstream `recov.py` boots the rescue system over USB NCM (`0525:a4a1`, `192.168.51.2`). Use a trusted host. The rescue device tree disables SPI0, so this system cannot write NOR.
- **Installation and rollback**. Confirm independent hardware FEL access and keep a verified 16 MiB NOR backup from this board. Both operations require `--execute`, `--confirm-hardware-fel`, `--expected-sid` and `--backup-directory` to write. The installer writes and verifies the system region first. It updates the first 512 KiB only if the boot code differs. Full-chip readback verifies that the live data from `0xf00000` onward is unchanged, including during rollback. Do not use the upstream NAND installer on NOR.
