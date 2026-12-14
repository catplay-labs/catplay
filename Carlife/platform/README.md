# LY2872 firmware

[简体中文](README.zh-CN.md) · [CarLife application](../README.md) · [Source pins](yocto/p2l-sources.lock.json)

This external Yocto layer targets the **LY2872** with an Allwinner V851S, 64 MiB RAM, 16 MiB SPI NOR and RTL8733BS. The V851S3 NAND profile has a different memory map. [LY8952](kernel/LY8952-OFFLINE.md) has separate offline tooling and needs its own radio firmware and hardware validation.

Choose `p2l-carlife-image` for the bridge with automatic startup, or `p2l-base-image` for recovery without the bridge. Both use this fork's system Web service. The system manages Bluetooth, Wi-Fi, DHCP and the USB gadget. The application uses the generated network snapshot, bus 3 and address 0x10 for MFi, and `/persist/p2l` for state. The loader signals red, Linux green and system readiness blue. Projection turns the LEDs off.

## Prepare a build

Use a Linux host or Linux containers, Python 3.11+, Docker, GitHub CLI, Node.js, esbuild 0.28.1, OpenSSL and unsquashfs. Run the commands from `Carlife/platform` in a full Git clone. The [source bundle](scripts/p2l-source-bundle.py) includes working changes. Use a clean checkout for a release.

Supply your own verified LY2872 customer partition, full NOR backup and an offline Cargo cache with `registry/` and `git/` populated for the locked dependencies including OpenLife. Set `PUBLIC_CARGO_CACHE` to its absolute path. Keep credentials out of that cache. Keep radio firmware, backups, build caches and images local. The image includes the generated AP passphrase. Protect the build directory and change the key for each device.

```sh
python3 scripts/p2l-yocto-fetch.py
python3 scripts/p2l-yocto-firmware.py --factory-customer "$CUSTOMER_BIN" --sha256 "$CUSTOMER_SHA256"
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
docker exec p2l-platform-builder python3 scripts/p2l-yocto-kernel.py
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh source-plan
python3 scripts/p2l-yocto-github.py
docker exec p2l-platform-builder bash scripts/p2l-yocto-build.sh build
```

The container runs as UID 1000. Give it write access to the ignored `build/` and `out/` directories. Set `CUSTOMER_BIN` and `CUSTOMER_SHA256` before staging the radio firmware. For a different mount layout, set `P2L_CATPLAY_SOURCE` to the Git root containing `Carlife/system-web`. Keep the firmware layers at their pinned revisions. The historical CatPlay archive used during bootstrap cannot provide the Web service.

## Verify before using hardware

Inspect `/yocto/ly2872/tmp/deploy/images/ly2872/`. Extract the complete EROFS image with the matching Yocto `fsck.erofs`. Pass the extracted `/usr/share/p2l/application-source.json` to [the exporter](scripts/p2l-yocto-export.py) with `--application-manifest`, the matching rootfs and package manifest. The exporter sizes the device tree from the measured rootfs. Run [the offline checks](tests/test_p2l_yocto_image.py) with `--artifacts`, `--erofs-tool` and `--dtc`. The rootfs slot is 0xa80000 bytes.

Use an ARM bare-metal toolchain to build the loader from your own verified backup. The NOR tool checks its input hash and partition boundaries. Review the plan and protect Boot0 and the live JFFS2 partition. Never flash another device's full dump. The commands below do not write to hardware.

```sh
make -C loader FACTORY="${NOR_BACKUP:?}" u5a-loader-boot.img
python3 scripts/p2l-nor-image.py build --base-backup "$NOR_BACKUP" --base-sha256 "${NOR_SHA256:?}" \
  --loader loader/u5a-loader-boot.img --artifacts out/yocto-ly2872 --output out/nor-ly2872
python3 loader/emu_boot.py out/nor-ly2872/u5a-nor.bin out/yocto-ly2872
python3 scripts/p2l-nor-image.py install --help
```
