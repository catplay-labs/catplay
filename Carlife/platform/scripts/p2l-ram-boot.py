#!/usr/bin/env python3
"""Stage a checked Linux image through FEL without writing Flash.

The default only prepares a plan and a RAM-test DTB with SPI disabled.
--execute requires a previously identified SID. The uploaded probe loader reads
NOR for diagnostics, then jumps to the kernel already staged in DRAM.
"""

import argparse
import hashlib
import json
import logging
from pathlib import Path
import re
import shutil
import struct
import subprocess


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def prepare(images, loader, loader_sha256, ddr, factory_sha256, output, fdtput, sram_console=False):
    manifest = json.loads((images / "p2l-base-manifest.json").read_text())
    for name in ("zImage", "board.dtb", "rootfs.erofs"):
        item = manifest["images"][name]
        path = images / name
        if path.stat().st_size != item["bytes"] or digest(path) != item["sha256"]:
            raise ValueError(f"{path}: does not match the built artifact manifest")
    metadata = json.loads(ddr.with_suffix(".json").read_text())
    if metadata["factory_sha256"] != factory_sha256 or digest(ddr) != metadata["ddr_payload_sha256"]:
        raise ValueError("DDR initializer does not match the supplied board backup or payload digest")
    if digest(loader) != loader_sha256:
        raise ValueError(f"{loader}: probe loader SHA256 does not match")
    header = loader.read_bytes()
    if len(header) != 0x4000 or header[4:12] != b"uboot\0\0\0" or struct.unpack_from("<I", header)[0] != 0xEA00018E:
        raise ValueError(f"{loader}: expected a 16 KiB u5a-loader-probe image")
    output.mkdir(parents=True, exist_ok=True)
    ram_dtb = output / "board-ram.dtb"
    shutil.copyfile(images / "board.dtb", ram_dtb)
    subprocess.run([fdtput, "-t", "s", str(ram_dtb), "/soc/spi@4025000", "status", "disabled"], check=True)
    if sram_console:
        fdtget = str(Path(fdtput).with_name("fdtget"))
        bootargs = subprocess.check_output([fdtget, "-t", "s", str(ram_dtb), "/chosen", "bootargs"], text=True).strip()
        bootargs, count = re.subn(r"\bearlycon=\S+", "earlycon=p2lsram,mmio,0x3c000", bootargs)
        if count != 1:
            raise ValueError("Expected one earlycon argument in the built board DT")
        bootargs = re.sub(r"\bloglevel=\d+", "loglevel=8", bootargs)
        bootargs += " keep_bootcon ignore_loglevel"
        subprocess.run([fdtput, "-t", "s", str(ram_dtb), "/chosen", "bootargs", bootargs], check=True)
    entries = [
        {"name": "ddr-init", "address": 0x28000, "path": str(ddr.resolve()), "sha256": digest(ddr)},
        {"name": "zImage", "address": 0x41800000, "path": str((images / "zImage").resolve()), "sha256": digest(images / "zImage")},
        {"name": "probe-loader", "address": 0x42000000, "path": str(loader.resolve()), "sha256": digest(loader)},
        {"name": "board.dtb", "address": 0x43000000, "path": str(ram_dtb.resolve()), "sha256": digest(ram_dtb)},
        {"name": "rootfs.erofs", "address": 0x43400000, "path": str((images / "rootfs.erofs").resolve()), "sha256": digest(images / "rootfs.erofs")},
    ]
    limits = {"ddr-init": 0x18000, "zImage": 0x3E0000, "probe-loader": 0x4000, "board.dtb": 0x10000, "rootfs.erofs": 0xA80000}
    for item in entries:
        item["bytes"] = Path(item["path"]).stat().st_size
        if not 0 < item["bytes"] <= limits[item["name"]]:
            raise ValueError(f"RAM staging slot overflow: {item}")
    plan = {"factory_sha256": factory_sha256, "uploads": entries, "flash_written": False, "kernel_spi_enabled": False, "sram_console": sram_console}
    (output / "ram-boot-plan.json").write_text(json.dumps(plan, indent=2) + "\n")
    return plan


def run(xfel, *args, timeout=15):
    logging.info("xfel %s", " ".join(str(arg) for arg in args))
    return subprocess.run([xfel, *map(str, args)], check=True, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout).stdout


def upload(xfel, entry, readbacks):
    source = Path(entry["path"])
    if digest(source) != entry["sha256"]:
        raise ValueError(f"{source}: changed after the RAM boot plan was prepared")
    address = hex(entry["address"])
    run(xfel, "write", address, source, timeout=60)
    readback = readbacks / (entry["name"] + ".bin")
    run(xfel, "read", address, hex(entry["bytes"]), readback, timeout=60)
    if readback.stat().st_size != entry["bytes"] or digest(readback) != entry["sha256"]:
        raise ValueError(f"RAM readback mismatch for {entry['name']} at {address}; kernel will not be launched")
    logging.info("Verified %s: %s bytes at %s", entry["name"], entry["bytes"], address)


def execute(plan, xfel, expected_sid, output):
    if not re.fullmatch(r"[0-9a-fA-F]{32}", expected_sid):
        raise ValueError("--expected-sid must be the identified box's 32 hexadecimal SID digits")
    version = run(xfel, "version")
    if "AWUSBFEX" not in version or "0x00188600" not in version:
        raise ValueError(f"Expected responsive V851/V853 FEL, got {version!r}")
    sid = run(xfel, "sid").strip().lower()
    if sid != expected_sid.lower():
        raise ValueError(f"FEL SID {sid!r} differs from the selected box; no RAM image was uploaded")
    readbacks = output / "readbacks"
    readbacks.mkdir(exist_ok=True)
    upload(xfel, plan["uploads"][0], readbacks)
    run(xfel, "exec", "0x28000")
    for entry in plan["uploads"][1:]:
        upload(xfel, entry, readbacks)
    run(xfel, "write32", "0x07090108", "0x5aa5a55a")
    run(xfel, "exec", "0x42000000")
    logging.info("Kernel launch requested. Confirm USB enumeration and Linux identity separately; this is not a boot PASS.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--images", type=Path, required=True)
    parser.add_argument("--probe-loader", type=Path, required=True)
    parser.add_argument("--probe-loader-sha256", required=True)
    parser.add_argument("--ddr-payload", type=Path, required=True)
    parser.add_argument("--factory-sha256", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--fdtput", default="fdtput")
    parser.add_argument("--xfel", default="xfel")
    parser.add_argument("--execute", action="store_true")
    parser.add_argument("--expected-sid")
    parser.add_argument("--sram-console", action="store_true", help="Select the built-in retained SRAM diagnostic console for this RAM test")
    args = parser.parse_args()
    if args.execute and not args.expected_sid:
        parser.error("--execute requires --expected-sid; identify the intended physical box first")
    plan = prepare(args.images, args.probe_loader, args.probe_loader_sha256, args.ddr_payload, args.factory_sha256, args.output, args.fdtput, args.sram_console)
    if args.execute:
        execute(plan, args.xfel, args.expected_sid, args.output)
    else:
        print(json.dumps(plan, indent=2))


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.SubprocessError):
        logging.exception("FEL RAM boot failed; no Flash write commands are used")
        raise SystemExit(1)
