#!/usr/bin/env python3
"""Assemble the measured 16 MiB LY2872 NOR layout; install only with --execute.

Boot0 (0..64 KiB) and the live JFFS2 tail (15..16 MiB) are never written.
Installation requires FEL, an explicit board SID, a checked complete backup and
byte-for-byte readback. An existing backup can replace the fresh full read;
protected regions are always read live. It does not reboot the board automatically.
"""

import argparse
import hashlib
import json
import logging
from pathlib import Path
import re
import struct
import subprocess
import zlib

SIZE = 0x1000000
BEGIN, END = 0x10000, 0xF00000
STAMP = 0x5F0A6C39
LAYOUT = (
    ("zImage", 0x80000, 0x3E0000, 0x41800000),
    ("board.dtb", 0x460000, 0x10000, 0x43000000),
    ("rootfs.erofs", 0x480000, 0xA80000, 0x43400000),
)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def stamped_sum(data, offset):
    work = bytearray(data)
    struct.pack_into("<I", work, offset, STAMP)
    return sum(struct.unpack(f"<{len(work) // 4}I", work)) & 0xFFFFFFFF


def checked_backup(path, expected):
    data = path.read_bytes()
    if len(data) != SIZE or sha(data) != expected:
        raise ValueError(f"{path}: complete backup size/SHA256 mismatch")
    if data[4:12] != b"eGON.BT0" or struct.unpack_from("<I", data, 16)[0] != 0x9000:
        raise ValueError(f"{path}: unsupported Boot0 format")
    if stamped_sum(data[:0x9000], 12) != struct.unpack_from("<I", data, 12)[0]:
        raise ValueError(f"{path}: invalid Boot0 checksum")
    toc = data[0x10000:0x68000]
    if toc[:13] != b"sunxi-package" or struct.unpack_from("<II", toc, 0x20) != (2, 0x58000):
        raise ValueError(f"{path}: unsupported TOC1 layout")
    items = []
    for index in range(2):
        offset = 0x40 + index * 0x170
        items.append((toc[offset:offset + 64].split(b"\0")[0], *struct.unpack_from("<II", toc, offset + 64)))
    if items != [(b"u-boot", 0x400, 0x3C000), (b"dtb", 0x3C400, 0x1A5A7)]:
        raise ValueError(f"{path}: unsupported TOC1 items {items!r}")
    if stamped_sum(toc, 0x14) != struct.unpack_from("<I", toc, 0x14)[0]:
        raise ValueError(f"{path}: invalid TOC1 checksum")
    return data


def assemble(base, loader, images):
    if len(loader) != 0x3C000 or loader[4:12] != b"uboot\0\0\0":
        raise ValueError("Expected a factory-header production loader padded to 0x3c000")
    if stamped_sum(loader, 12) != struct.unpack_from("<I", loader, 12)[0]:
        raise ValueError("Invalid production loader checksum")
    image = bytearray(base)
    image[0x10400:0x4C400] = loader
    struct.pack_into("<I", image, 0x10014, stamped_sum(image[0x10000:0x68000], 0x14))
    image[0x80000:END] = b"\xff" * (END - 0x80000)
    entries = []
    for name, offset, capacity, address in LAYOUT:
        data = images[name]
        if not data or len(data) > capacity:
            raise ValueError(f"{name}: {len(data)} bytes exceeds slot {capacity}, or is empty")
        image[offset:offset + len(data)] = data
        entries.append((offset, len(data), address, zlib.crc32(data)))
    if len(images["rootfs.erofs"]) % 4096:
        raise ValueError("EROFS length must be aligned to 4096 bytes")
    table = struct.pack("<III", 0x42413555, 1, 3)
    table += b"".join(struct.pack("<IIII", *entry) for entry in entries)
    table += struct.pack("<I", zlib.crc32(table))
    image[0x470000:0x470000 + len(table)] = table
    return bytes(image), entries


def build(args):
    base = checked_backup(args.base_backup, args.base_sha256)
    manifest = json.loads((args.artifacts / "p2l-base-manifest.json").read_text())
    if manifest.get("temporary_ram_runtime"):
        raise ValueError("Temporary RAM overlays are not installable business images")
    images = {}
    for name, *_ in LAYOUT:
        data = (args.artifacts / name).read_bytes()
        record = manifest["images"][name]
        if len(data) != record["bytes"] or sha(data) != record["sha256"]:
            raise ValueError(f"{name}: exported manifest mismatch")
        images[name] = data
    dtb = str(args.artifacts / "board.dtb")
    def prop(node, field, kind="x"):
        return subprocess.check_output([args.fdtget, "-t", kind, dtb, node, field], text=True).strip()
    expected_end = 0x43400000 + len(images["rootfs.erofs"])
    if int(prop("/chosen", "linux,initrd-start"), 16) != 0x43400000 or int(prop("/chosen", "linux,initrd-end"), 16) != expected_end:
        raise ValueError("DT initrd window does not match this EROFS image")
    if prop("/soc/spi@4025000", "status", "s") != "okay":
        raise ValueError("NOR cold boot requires the SPI controller enabled")
    loader = args.loader.read_bytes()
    image, entries = assemble(base, loader, images)
    args.output.mkdir(parents=True, exist_ok=False)
    (args.output / "u5a-nor.bin").write_bytes(image)
    metadata = {
        "board": manifest["board"], "base_sha256": sha(base),
        "image_sha256": sha(image), "loader_sha256": sha(loader),
        "write_begin": BEGIN, "write_end": END,
        "boot0_sha256": sha(base[:BEGIN]), "persist_sha256": sha(base[END:]),
        "business_application": manifest.get("business_application"),
        "images": {name: {"offset": entry[0], "bytes": entry[1], "address": entry[2], "crc32": entry[3], "sha256": sha(images[name])}
                   for (name, *_), entry in zip(LAYOUT, entries)},
        "device_written": False,
    }
    (args.output / "nor-manifest.json").write_text(json.dumps(metadata, indent=2) + "\n")
    return metadata


def run(xfel, *args, timeout=30):
    logging.info("xfel %s", " ".join(map(str, args)))
    result = subprocess.run([xfel, *map(str, args)], text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout)
    if result.returncode:
        logging.error("xfel failed (%s): %s", result.returncode, result.stdout)
        result.check_returncode()
    return result.stdout


def verify_readback(boot0, persist, after, target):
    if len(after) != SIZE:
        raise ValueError("NOR readback is not a complete 16 MiB image")
    if after[:BEGIN] != boot0 or after[END:] != persist:
        raise ValueError("NOR readback: protected Boot0 or persist region changed")
    if after[BEGIN:END] != target[BEGIN:END]:
        raise ValueError("NOR readback differs from the install image; leave the board in FEL")


def install(args):
    if (args.existing_backup is None) != (args.existing_backup_sha256 is None):
        raise ValueError("--existing-backup and --existing-backup-sha256 must be supplied together")
    if not re.fullmatch(r"[0-9a-fA-F]{32}", args.expected_sid):
        raise ValueError("Expected SID must be 32 hexadecimal digits")
    metadata = json.loads((args.image / "nor-manifest.json").read_text())
    target = (args.image / "u5a-nor.bin").read_bytes()
    if len(target) != SIZE or sha(target) != metadata["image_sha256"]:
        raise ValueError("Install image changed after assembly")
    reuse = args.existing_backup is not None
    if reuse:
        existing = checked_backup(args.existing_backup, args.existing_backup_sha256)
        if sha(existing[:BEGIN]) != metadata["boot0_sha256"]:
            raise ValueError("Existing backup Boot0 differs from the image's board backup")
    plan = {"expected_sid": args.expected_sid, "image_sha256": sha(target),
            "write_begin": BEGIN, "write_end": END, "execute": args.execute,
            "backup_directory": str(args.backup_directory),
            "backup_mode": "existing" if reuse else "fresh",
            "pre_write_reads": [{"offset": 0, "bytes": BEGIN}, {"offset": END, "bytes": SIZE - END}]
                               if reuse else [{"offset": 0, "bytes": SIZE}],
            "verification_read": {"offset": 0, "bytes": SIZE}}
    if reuse:
        plan.update({"existing_backup": str(args.existing_backup), "existing_backup_sha256": sha(existing)})
    if not args.execute:
        return plan
    version = run(args.xfel, "version")
    if "AWUSBFEX" not in version or "0x00188600" not in version:
        raise ValueError(f"Unexpected FEL device: {version!r}")
    if run(args.xfel, "sid").strip().lower() != args.expected_sid.lower():
        raise ValueError("FEL SID differs from the selected board; nothing was written")
    args.backup_directory.mkdir(parents=True, exist_ok=False, mode=0o700)
    if reuse:
        boot0_path = args.backup_directory / "boot0-before.bin"
        persist_path = args.backup_directory / "persist-before.bin"
        run(args.xfel, "spinor", "read", "0", hex(BEGIN), boot0_path, timeout=240)
        boot0 = boot0_path.read_bytes()
        if len(boot0) != BEGIN:
            raise ValueError("Live Boot0 read is not a complete 64 KiB region; nothing was written")
        run(args.xfel, "spinor", "read", hex(END), hex(SIZE - END), persist_path, timeout=240)
        persist = persist_path.read_bytes()
        if len(persist) != SIZE - END:
            raise ValueError("Live persist read is not a complete 1 MiB region; nothing was written")
    else:
        backup = args.backup_directory / "before.bin"
        run(args.xfel, "spinor", "read", "0", hex(SIZE), backup, timeout=240)
        before = backup.read_bytes()
        if len(before) != SIZE:
            raise ValueError("Live backup is not a complete 16 MiB image; nothing was written")
        boot0, persist = before[:BEGIN], before[END:]
        plan["before_sha256"] = sha(before)
    if sha(boot0) != metadata["boot0_sha256"]:
        raise ValueError("Live Boot0 differs from the image's board backup; nothing was written")
    plan.update({"boot0_sha256": sha(boot0), "persist_sha256": sha(persist), "device_written": False})
    record = args.backup_directory / "installation.json"
    record.write_text(json.dumps(plan, indent=2) + "\n")
    payload = args.backup_directory / "write-0x10000.bin"
    payload.write_bytes(target[BEGIN:END])
    run(args.xfel, "spinor", "write", hex(BEGIN), payload, timeout=300)
    readback = args.backup_directory / "after.bin"
    run(args.xfel, "spinor", "read", "0", hex(SIZE), readback, timeout=240)
    after = readback.read_bytes()
    verify_readback(boot0, persist, after, target)
    plan.update({"device_written": True, "readback_verified": True, "after_sha256": sha(after)})
    record.write_text(json.dumps(plan, indent=2) + "\n")
    return plan


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    assemble_parser = commands.add_parser("build")
    assemble_parser.add_argument("--base-backup", type=Path, required=True)
    assemble_parser.add_argument("--base-sha256", required=True)
    assemble_parser.add_argument("--loader", type=Path, required=True)
    assemble_parser.add_argument("--artifacts", type=Path, required=True)
    assemble_parser.add_argument("--fdtget", default="fdtget")
    assemble_parser.add_argument("--output", type=Path, required=True)
    installer = commands.add_parser("install")
    installer.add_argument("--image", type=Path, required=True)
    installer.add_argument("--expected-sid", required=True)
    installer.add_argument("--backup-directory", type=Path, required=True)
    installer.add_argument("--existing-backup", type=Path,
                           help="Reuse a checked full backup; still read live Boot0 and persist before writing")
    installer.add_argument("--existing-backup-sha256", help="SHA256 of --existing-backup (both options required together)")
    installer.add_argument("--xfel", default="xfel")
    installer.add_argument("--execute", action="store_true")
    args = parser.parse_args()
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")
    print(json.dumps(build(args) if args.command == "build" else install(args), indent=2))


if __name__ == "__main__":
    main()
