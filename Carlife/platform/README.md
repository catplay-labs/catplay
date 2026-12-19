# LY2872 firmware

[简体中文](README.zh-CN.md) · [CarLife application](../README.md) · [Source pins](yocto/p2l-sources.lock.json)

This external Yocto layer targets the **LY2872** with an Allwinner V851S, 64 MiB RAM, 16 MiB SPI NOR and RTL8733BS. The V851S3 NAND profile has a different memory map. [LY8952](kernel/LY8952-OFFLINE.md) has separate offline tooling and needs its own radio firmware and hardware validation.

Choose `p2l-carlife-image` for the bridge with automatic startup, or `p2l-base-image` for recovery without the bridge. Both use this fork's system Web service. The system manages Bluetooth, Wi-Fi, DHCP and the USB gadget. The application uses the generated network snapshot, bus 3 and address 0x10 for MFi, and `/persist/p2l` for state. SPL uses CatPlay DRAM initialization and FEL recovery to load a FIT at NOR `0x80000`, Linux lights green on probe, system readiness turns blue, and projection turns the LEDs off.

LY2872 follows CatPlay’s RTL8733BS startup order. The system loads Wi-Fi first and starts H5 asynchronously once `wlan0/address` appears. If the interface is missing after 10 seconds, it reports the Wi-Fi error and still starts Bluetooth. This version does not rebind the serial port on failure.

## Prepare a build

Use a Linux host or Linux containers, Python 3.11+, Docker, GitHub CLI, Node.js, esbuild 0.28.1 and OpenSSL. Run the commands from `Carlife/platform` in a full Git clone. The [source bundle](scripts/p2l-source-bundle.py) includes working changes. Use a clean checkout for a release.

Supply your own verified LY2872 full NOR backup and an offline Cargo cache with `registry/` and `git/` populated for the locked dependencies including OpenLife. Set `PUBLIC_CARGO_CACHE` to its absolute path. Keep credentials out of that cache. Keep radio firmware, backups, build caches and images local. The image includes the generated AP passphrase. Protect the build directory and change the key for each device.

```sh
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
  -e P2L_IMAGE=p2l-carlife-image p2l-platform:bookworm sleep infinity
docker exec p2l-platform-builder git config --global --add safe.directory /catplay
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh source-plan
python3 scripts/p2l-yocto-github.py
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh build
```

The container runs as UID 1000 and needs write access to build/ and out/. The build selects build/src/catplay-firmware-<sha> from the lock file. Yocto builds linux-sunxi, the board DTB and rtl8733bs together. The firmware-rtl8733bs recipe installs the Bluetooth files. Use gh on the host for GitHub prefetch. The image checks verify both firmware and configuration hashes. For custom mounts, set P2L_CATPLAY_SOURCE to the Git root containing Carlife/system-web.

## Verify before using hardware

Inspect `/yocto/ly2872-spl/tmp/deploy/images/ly2872/`. Extract the complete EROFS image with the matching Yocto `fsck.erofs`. Pass the extracted `/usr/share/p2l/application-source.json` to [the exporter](scripts/p2l-yocto-export.py) with `--application-manifest`, the matching rootfs, package manifest, and full path `--recovery p2l-recovery-image-ly2872.rootfs.erofs-lz4hc` from the same deploy directory. Keep the adjacent p2l-kernel/ directory. The exporter updates the kernel-built DTB using the measured rootfs size. Run [the offline checks](tests/test_p2l_yocto_image.py) with `--artifacts`, `--erofs-tool` and `--dtc`. The unified `fitImage` shares the 14.5 MiB (`0xe80000`-byte) NOR partition at `0x80000..0xf00000` (with EROFS bounded by `0xb80000` bytes inside DRAM `0x43400000..0x43f80000`), leaving `0xf00000` onward for persistent storage.

Run `python3 scripts/p2l-recover.py out/yocto-ly2872-spl` to inspect a trusted local export without hardware. With one box in FEL, add `--execute --expected-sid <32-hex-digit-SID>` to boot RAM recovery using Python 3.12, pyusb, pylibfdt and xfel. Upstream recov.py loads the rescue system with USB NCM 0525:a4a1 at 192.168.51.2. Use a trusted host only. SPI0 is disabled in the rescue DT. Keep a full verified NOR backup and confirm hardware recovery before flashing with `python3 scripts/p2l-spl-install.py install --help`. Do not use the upstream NAND installer on NOR.
