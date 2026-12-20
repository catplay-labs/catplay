#!/usr/bin/env python3
"""Export a built LY2872 Yocto base or CarLife SPL image into checked FIT/DRAM slots."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import struct
import subprocess

from p2l_fit import FIT_OFFSET, PERSIST, export_fit

ROOT = Path(__file__).resolve().parents[1]
INITRD_START = 0x43400000
RAMOOPS_BASE = 0x43F80000
DRAM_CAPACITIES = {
    "zImage": 0x1000000,
    "board.dtb": 0x10000,
    "rootfs.erofs": RAMOOPS_BASE - INITRD_START,
}
FIT_CAPACITY = PERSIST - FIT_OFFSET
RECOVERY_CAPACITY = 0xF80000  # 0x41000000 (KERNEL) - 0x40080000 (RAM_FIT)


def check_erofs(path, kernel_config, capacity, label="rootfs"):
    size = path.stat().st_size
    if not 0 < size <= capacity:
        raise ValueError(f"{label} exceeds its slot ({capacity:#x} bytes): {path}")
    with path.open("rb") as image:
        image.seek(1024)
        if image.read(4) != struct.pack("<I", 0xE0F5E1E2):
            raise ValueError(f"Not an EROFS image ({label}): {path}")
    if size % 4096:
        raise ValueError(f"EROFS image ({label}) must be 4096-byte aligned: {path}")
    check_compression_support(path, kernel_config)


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
    parser.add_argument("--machine", choices=("ly2872", "ly8952"), default="ly2872")
    parser.add_argument("--rootfs", type=Path, required=True)
    parser.add_argument("--package-manifest", type=Path, required=True)
    parser.add_argument("--kernel", type=Path, help="Yocto p2l-kernel deploy directory next to the image")
    parser.add_argument("--output", type=Path)
    parser.add_argument("--recovery", type=Path, required=True, help="Matching p2l-recovery-image EROFS for SPL exports")
    parser.add_argument("--application-manifest", type=Path, help="Actual /usr/share/p2l/application-source.json extracted from this business rootfs")
    args = parser.parse_args()
    if args.kernel is None:
        args.kernel = args.rootfs.parent / "p2l-kernel"
    chain = (args.kernel / "boot-chain").read_text().strip()
    if chain != "spl":
        parser.error(f"{args.machine} export requires boot-chain=spl")
    deploy = args.kernel.parent.resolve()
    recovery_prefix = f"p2l-recovery-image-{args.machine}"
    if (args.recovery.resolve().parent != deploy or args.rootfs.resolve().parent != deploy
            or not args.recovery.name.startswith(recovery_prefix)):
        parser.error(f"Use production and {recovery_prefix} EROFS from the same SPL deploy directory")
    if args.recovery.resolve() == args.rootfs.resolve():
        parser.error("Recovery and production rootfs paths must be distinct")
    check_erofs(args.recovery, args.kernel / "kernel.config", RECOVERY_CAPACITY, "recovery")
    if args.output is None:
        args.output = ROOT / "out" / f"yocto-{args.machine}-spl"
    packages = {line.split()[0] for line in args.package_manifest.read_text().splitlines() if line.strip()}
    radio_packages = {"firmware-rtl8733bs"} if args.machine == "ly2872" else {"aic8800", "aic8800-fw-aic8800d80", "aic8800-nvram"}
    required = {"dbus-1", "bluez5", "hostapd", "iw", "wireless-regdb-static", "busybox-udhcpd", "dropbear", "android-tools-adbd", "p2l-runtime", "p2l-usb-manager", "p2l-app", "p2l-device", "p2l-log-run", "p2l-system-web", *radio_packages}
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
    check_erofs(args.rootfs, args.kernel / "kernel.config", DRAM_CAPACITIES["rootfs.erofs"], "rootfs")
    subprocess.run(["python3", str(ROOT / "scripts/p2l-check.py"), "--machine", args.machine, "--kernel-config", str(args.kernel / "kernel.config")], check=True)
    args.output.mkdir(parents=True, exist_ok=True)
    prior = args.output / "p2l-base-manifest.json"
    if prior.exists() and json.loads(prior.read_text()).get("boot_chain") != "spl":
        raise ValueError("Refusing to overwrite non-SPL artifacts in export directory")
    shutil.copyfile(args.kernel / "zImage", args.output / "zImage")
    shutil.copyfile(args.kernel / "kernel.config", args.output / "kernel.config")
    shutil.copyfile(args.rootfs, args.output / "rootfs.erofs")
    shutil.copyfile(args.package_manifest, args.output / "packages.manifest")
    dtc = "dtc"
    flat = subprocess.check_output([str(dtc), "-q", "-I", "dtb", "-O", "dts", str(args.kernel / "board.dtb")], text=True)
    flat, count = re.subn(r"linux,initrd-end\s*=\s*<0x[0-9a-fA-F]+>;", f"linux,initrd-end = <0x{INITRD_START + args.rootfs.stat().st_size:x}>;", flat)
    if count != 1:
        raise ValueError(f"Expected one initrd-end in the board DT, found {count}")
    (args.output / "board.dts").write_text(flat)
    subprocess.run([str(dtc), "-q", "-I", "dts", "-O", "dtb", "-o", str(args.output / "board.dtb"), str(args.output / "board.dts")], check=True)
    radio_name = "RTL8733BS" if args.machine == "ly2872" else "AIC8800D80"
    manifest = {
        "boot_chain": chain,
        "machine": args.machine,
        "board": f"{args.machine.upper()} / V851S / 64 MiB / {radio_name}",
        "build_system": "upstream CatPlay Yocto / c2a-musl",
        "business_application": business,
        "sources": json.loads((ROOT / "yocto/p2l-sources.lock.json").read_text()),
        "kernel_source_inputs": {
            "recipe": "linux-sunxi",
            "revision": (args.kernel / "linux-revision").read_text().strip(),
            "dtb_sha256": hashlib.sha256((args.kernel / "board.dtb").read_bytes()).hexdigest(),
        },
        "kernel_release": (args.kernel / "kernel.release").read_text().strip(),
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
    for name, capacity in DRAM_CAPACITIES.items():
        path = args.output / name
        if not 0 < path.stat().st_size <= capacity:
            raise ValueError(f"{path} exceeds its DRAM window ({capacity:#x} bytes)")
        manifest["images"][name] = {"bytes": path.stat().st_size, "capacity": capacity, "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
    boot = export_fit(args.kernel.parent, args.output, args.recovery, machine=args.machine)
    if boot["fit_bytes"] > FIT_CAPACITY:
        raise ValueError(f"fitImage ({boot['fit_bytes']} bytes) exceeds the {FIT_CAPACITY:#x}-byte unified NOR budget")
    manifest["boot"] = boot
    (args.output / "p2l-base-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(json.dumps(manifest["images"], indent=2))


if __name__ == "__main__":
    main()
