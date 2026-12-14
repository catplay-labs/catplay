#!/usr/bin/env python3
"""Export a built LY2872 Yocto base or CarLife image into the checked RAM/NOR slots."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import struct
import subprocess

ROOT = Path(__file__).resolve().parents[1]
CAPACITIES = {"zImage": 0x3E0000, "board.dtb": 0x10000, "rootfs.erofs": 0xA80000}
INITRD_START = 0x43400000


def check_compression_support(rootfs, kernel_config):
    # EROFS compression-config records describe algorithms used by this image.
    with rootfs.open("rb") as image:
        image.seek(1024 + 80)
        features, algorithms = struct.unpack("<IH", image.read(6))
    options = kernel_config.read_text().splitlines()
    required = []
    if features & 2:
        if algorithms & ~0xF:
            raise ValueError(f"Unsupported EROFS compression algorithm bitmap: {algorithms:#x}")
        for bit, name in ((1, "LZMA"), (2, "DEFLATE"), (3, "ZSTD")):
            if algorithms & (1 << bit):
                required.append("CONFIG_EROFS_FS_ZIP_" + name)
    for option in required:
        if option + "=y" not in options:
            raise ValueError(f"Rootfs needs built-in {option}=y in {kernel_config}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rootfs", type=Path, required=True)
    parser.add_argument("--package-manifest", type=Path, required=True)
    parser.add_argument("--kernel", type=Path, default=Path("/yocto/kernel-ly2872/linux"))
    parser.add_argument("--output", type=Path, default=ROOT / "out/yocto-ly2872")
    parser.add_argument("--application-manifest", type=Path, help="Actual /usr/share/p2l/application-source.json extracted from this business rootfs")
    args = parser.parse_args()
    packages = {line.split()[0] for line in args.package_manifest.read_text().splitlines() if line.strip()}
    required = {"dbus-1", "bluez5", "hostapd", "iw", "wireless-regdb-static", "busybox-udhcpd", "dropbear", "android-tools-adbd", "p2l-runtime", "p2l-board-stage", "p2l-usb-manager", "p2l-app", "p2l-device", "p2l-log-run", "p2l-system-web"}
    missing = required - packages
    if missing:
        raise ValueError(f"Yocto image is missing required system packages: {sorted(missing)}")
    if "catplay" in packages or "lycarplay" in packages:
        raise ValueError("The foundation stage must not include a business application")
    business = None
    if "catplay-p2l" in packages:
        if args.application_manifest is None:
            raise ValueError("Business export requires --application-manifest from the actual built rootfs")
        snapshot = json.loads(args.application_manifest.read_text())
        if snapshot["snapshot_kind"] != "git-working-tree" or not snapshot["git_head"]:
            raise ValueError("Business image requires a recorded Git working-tree snapshot")
        for field in ("source_fingerprint_sha256", "archive_sha256"):
            if not re.fullmatch(r"[0-9a-f]{64}", snapshot[field]):
                raise ValueError(f"Invalid application snapshot {field}")
        business = {"package": "catplay-p2l", "source_snapshot": snapshot}
    elif args.application_manifest is not None:
        raise ValueError("Application manifest supplied for an image without catplay-p2l")
    if not 0 < args.rootfs.stat().st_size <= CAPACITIES["rootfs.erofs"]:
        raise ValueError(f"Rootfs exceeds the upstream NOR slot: {args.rootfs}")
    with args.rootfs.open("rb") as image:
        image.seek(1024)
        if image.read(4) != struct.pack("<I", 0xE0F5E1E2):
            raise ValueError(f"Not an EROFS image: {args.rootfs}")
    if args.rootfs.stat().st_size % 4096:
        raise ValueError("The in-place initrd EROFS image must be 4096-byte aligned")
    check_compression_support(args.rootfs, args.kernel / ".config")
    subprocess.run(["python3", str(ROOT / "scripts/p2l-check.py"), "--kernel-config", str(args.kernel / ".config")], check=True)
    args.output.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(args.kernel / "arch/arm/boot/zImage", args.output / "zImage")
    shutil.copyfile(args.kernel / ".config", args.output / "kernel.config")
    shutil.copyfile(args.rootfs, args.output / "rootfs.erofs")
    shutil.copyfile(args.package_manifest, args.output / "packages.manifest")
    dtc = args.kernel / "scripts/dtc/dtc"
    flat = subprocess.check_output([str(dtc), "-q", "-I", "dts", "-O", "dts", str(ROOT / "kernel/dts/board-ly2872-p2l.dts")], text=True)
    flat, count = re.subn(r"linux,initrd-end\s*=\s*<0x[0-9a-fA-F]+>;", f"linux,initrd-end = <0x{INITRD_START + args.rootfs.stat().st_size:x}>;", flat)
    if count != 1:
        raise ValueError(f"Expected one initrd-end in the board DT, found {count}")
    (args.output / "board.dts").write_text(flat)
    subprocess.run([str(dtc), "-q", "-I", "dts", "-O", "dtb", "-o", str(args.output / "board.dtb"), str(args.output / "board.dts")], check=True)
    manifest = {
        "board": "LY2872 / V851S / 64 MiB / RTL8733BS",
        "build_system": "upstream CatPlay Yocto / c2a-musl",
        "business_application": business,
        "sources": json.loads((ROOT / "yocto/p2l-sources.lock.json").read_text()),
        "kernel_source_inputs": json.loads((args.kernel / ".p2l-patched-source.json").read_text()),
        "kernel_release": (args.kernel / "include/config/kernel.release").read_text().strip(),
        "kernel_config_sha256": hashlib.sha256((args.output / "kernel.config").read_bytes()).hexdigest(),
        "package_manifest": {
            "file": "packages.manifest",
            "bytes": (args.output / "packages.manifest").stat().st_size,
            "sha256": hashlib.sha256((args.output / "packages.manifest").read_bytes()).hexdigest(),
        },
        "initrd_start": hex(INITRD_START),
        "initrd_end": hex(INITRD_START + args.rootfs.stat().st_size),
        "images": {},
        "whole_nor_image": False,
        "device_written": False,
    }
    for name, capacity in CAPACITIES.items():
        path = args.output / name
        if not 0 < path.stat().st_size <= capacity:
            raise ValueError(f"{path} exceeds its RAM/NOR slot ({capacity} bytes)")
        manifest["images"][name] = {"bytes": path.stat().st_size, "capacity": capacity, "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
    (args.output / "p2l-base-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(json.dumps(manifest["images"], indent=2))


if __name__ == "__main__":
    main()
