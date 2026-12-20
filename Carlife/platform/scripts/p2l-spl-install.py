#!/usr/bin/env python3
"""Plan a V851S SPL/FIT installation or rollback. Preserve identical boot code.

Only --execute accesses hardware. Verify that the board can enter hardware
FEL independently of NOR before proceeding. Keep the board in FEL on error.
The last MiB (live JFFS2) is never written. No automatic reboot.
"""

import argparse
import hashlib
import json
import logging
import os
from pathlib import Path
import re
import struct
import subprocess
import zlib

from p2l_fit import FIT_OFFSET, NOR_SPL, PERSIST, boot_filenames, checked_egon

SIZE = 0x1000000
STAMP = 0x5F0A6C39


def sha(data):
    return hashlib.sha256(data).hexdigest()


def stamped_sum(data, offset):
    work = bytearray(data)
    struct.pack_into("<I", work, offset, STAMP)
    return sum(struct.unpack(f"<{len(work) // 4}I", work)) & 0xFFFFFFFF


def run(executable, *args, timeout=15):
    logging.info("%s %s", executable, " ".join(str(arg) for arg in args))
    return subprocess.run(
        [executable, *map(str, args)],
        check=True, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout,
    ).stdout


def _parse_fit(fit):
    if len(fit) < 40:
        raise ValueError("Invalid external-data FIT header for LY2872 SPL")
    magic, totalsize, off_struct, off_strings, _off_rsv, version, last_comp, _cpu, sz_strings, sz_struct = struct.unpack_from(">10I", fit, 0)
    if magic != 0xD00DFEED or not 40 <= totalsize <= 0x10000 or totalsize >= len(fit):
        raise ValueError("Invalid external-data FIT header for LY2872 SPL")
    if version < 17 or last_comp > 17 or off_struct < 40 or off_strings < 40 or off_struct % 4:
        raise ValueError("Invalid FIT FDT header metadata")
    if off_struct + sz_struct > totalsize or off_strings + sz_strings > totalsize:
        raise ValueError("Truncated FIT FDT sections")
    pos, end_struct = off_struct, off_struct + sz_struct
    strings = fit[off_strings:off_strings + sz_strings]
    stack = []
    nodes = {}
    while pos + 4 <= end_struct:
        token = struct.unpack_from(">I", fit, pos)[0]
        pos += 4
        if token == 1:
            nul = fit.find(b"\0", pos, end_struct)
            if nul < 0:
                raise ValueError("Unterminated FIT node name")
            stack.append(fit[pos:nul].decode("ascii"))
            pos = (nul + 4) & ~3
            nodes["/".join(stack)] = {}
        elif token == 2:
            if not stack:
                raise ValueError("Unbalanced FIT FDT end node")
            stack.pop()
        elif token == 3:
            if pos + 8 > end_struct or not stack:
                raise ValueError("Invalid FIT FDT property")
            size, name_off = struct.unpack_from(">II", fit, pos)
            pos += 8
            aligned = (size + 3) & ~3
            if pos + aligned > end_struct or name_off >= sz_strings:
                raise ValueError("Truncated FIT FDT property")
            nul = strings.find(b"\0", name_off)
            if nul < 0:
                raise ValueError("Unterminated FIT property name")
            nodes["/".join(stack)][strings[name_off:nul].decode("ascii")] = fit[pos:pos + size]
            pos += aligned
        elif token == 4:
            continue
        elif token == 9:
            if stack:
                raise ValueError("Unclosed FIT FDT nodes")
            return totalsize, nodes
        else:
            raise ValueError(f"Unexpected FIT FDT token {token}")
    raise ValueError("Missing FIT FDT end token")


def validate_fit(fit):
    totalsize, nodes = _parse_fit(fit)
    configs = nodes.get("/configurations")
    if not configs or configs.get("default") != b"ly2872\0":
        raise ValueError("FIT missing default configuration 'ly2872'")
    conf = nodes.get("/configurations/ly2872")
    if not conf or "firmware" in conf:
        raise ValueError("Invalid FIT configuration '/configurations/ly2872'")
    for prop, expected in (("kernel", b"kernel\0"), ("fdt", b"fdt\0"), ("loadables", b"rootfs\0")):
        if conf.get(prop) != expected:
            raise ValueError(f"FIT configuration property {prop!r} mismatch")

    data_base = (totalsize + 3) & ~3
    for name, load_addr, limit in (("kernel", 0x41000000, 0x1000000), ("fdt", 0x43000000, 0x10000), ("rootfs", 0x43400000, 0xB80000)):
        props = nodes.get(f"/images/{name}")
        if not props or "data-position" in props:
            raise ValueError(f"FIT image {name!r} missing or uses embedded data-position")
        if props.get("load") != struct.pack(">I", load_addr):
            raise ValueError(f"FIT image {name!r} load address mismatch")
        if name == "kernel" and (props.get("entry") != struct.pack(">I", 0x41000000) or props.get("os") != b"linux\0"):
            raise ValueError("FIT kernel entry or os mismatch")
        if name == "rootfs" and "os" in props:
            raise ValueError("FIT rootfs loadable must omit os")
        if len(props.get("data-offset", b"")) != 4 or len(props.get("data-size", b"")) != 4:
            raise ValueError(f"FIT image {name!r} missing external data-offset/data-size")
        offset = struct.unpack(">I", props["data-offset"])[0]
        size = struct.unpack(">I", props["data-size"])[0]
        if not 0 < size <= limit or data_base + offset + size > len(fit):
            raise ValueError(f"FIT image {name!r} external payload out of range")
        payload = fit[data_base + offset:data_base + offset + size]
        if name == "fdt":
            if len(payload) < 40 or struct.unpack_from(">II", payload, 0)[0] != 0xD00DFEED or struct.unpack_from(">II", payload, 0)[1] > len(payload):
                raise ValueError("FIT fdt payload is not a valid DTB")
        hprops = nodes.get(f"/images/{name}/hash-1")
        if not hprops or "uboot-ignore" in hprops or hprops.get("algo") != b"crc32\0" or len(hprops.get("value", b"")) != 4:
            raise ValueError(f"FIT image {name!r} missing valid crc32 hash-1")
        expected_crc = struct.unpack(">I", hprops["value"])[0]
        if (zlib.crc32(payload) & 0xFFFFFFFF) != expected_crc:
            raise ValueError(f"FIT image {name!r} crc32 checksum mismatch")


def write_atomic_json(path, data):
    tmp = path.with_suffix(".json.tmp")
    with tmp.open("w") as stream:
        stream.write(json.dumps(data, indent=2) + "\n")
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(tmp, path)


def install_prefix(directory):
    manifest = json.loads((directory / "p2l-base-manifest.json").read_text())
    if manifest.get("boot_chain") != "spl" or manifest["board"].partition(" / ")[0] not in ("LY2872", "LY8952"):
        raise ValueError("Installation requires a V851S SPL export")
    machine = manifest.get("machine", "ly2872")
    _, nor_spl, _ = boot_filenames(machine)
    if manifest.get("temporary_ram_runtime"):
        raise ValueError("Temporary RAM overlays cannot be installed")
    boot = manifest["boot"]
    if (boot["fit_offset"], boot["persist_start"]) != (FIT_OFFSET, PERSIST):
        raise ValueError("Unexpected FIT or persist offset")

    def artifact(name):
        data = (directory / name).read_bytes()
        if sha(data) != boot["sha256"][name]:
            raise ValueError(f"Exported SHA256 mismatch for {name}")
        return data

    spl = artifact(nor_spl)
    checked_egon(spl, 0x1E000)
    fit = artifact("fitImage")
    if not 40 <= len(fit) <= PERSIST - FIT_OFFSET:
        raise ValueError("fitImage is truncated or extends into persist")
    validate_fit(fit)
    image = artifact("spl-fit.bin")
    if image != spl.ljust(FIT_OFFSET, b"\xff") + fit:
        raise ValueError("spl-fit.bin differs from the exported NOR SPL and fitImage")
    return image.ljust(PERSIST, b"\xff")


def check_boot_header(image, backup):
    checksum, length = struct.unpack_from("<II", image, 12)
    if image[4:12] != b"eGON.BT0" or not 96 <= length <= 0x1E000 or length % 512:
        raise ValueError(f"{backup}: invalid Boot0/SPL header")
    if stamped_sum(image[:length], 12) != checksum:
        raise ValueError(f"{backup}: invalid Boot0/SPL checksum")


def rollback_prefix(backup, expected_sha256):
    image = backup.read_bytes()
    if len(image) != SIZE or sha(image) != expected_sha256.lower():
        raise ValueError(f"{backup}: complete 16 MiB backup size/SHA256 mismatch")
    check_boot_header(image, backup)
    return image[:PERSIST]


def check_device(xfel, expected_sid):
    import usb.core

    if len(list(usb.core.find(find_all=True, idVendor=0x1F3A, idProduct=0xEFE8))) != 1:
        raise RuntimeError("Connect exactly one Allwinner FEL device")
    version = run(xfel, "version")
    if "AWUSBFEX" not in version or "0x00188600" not in version:
        raise ValueError(f"Expected V851/V853 FEL, got {version!r}")
    if run(xfel, "sid").strip().lower() != expected_sid.lower():
        raise ValueError("FEL SID differs from the selected board")


def execute(args, prefix, plan):
    directory = args.backup_directory
    check_device(args.xfel, args.expected_sid)
    directory.mkdir(mode=0o700, parents=True, exist_ok=False)

    def read(name, offset, length):
        path = directory / name
        run(args.xfel, "spinor", "read", hex(offset), hex(length), path, timeout=240)
        data = path.read_bytes()
        if len(data) != length:
            raise ValueError(f"{name}: expected {length} bytes from NOR, got {len(data)}. Leave board in FEL")
        return data

    before = read("before.bin", 0, SIZE)
    # Only installation needs a recoverable live boot header. Rollback must
    # still work if a previous boot-region write was interrupted.
    if args.command == "install":
        check_boot_header(before, directory / "before.bin")
    update_boot = before[:FIT_OFFSET] != prefix[:FIT_OFFSET]
    if not update_boot:
        plan["writes"] = [write for write in plan["writes"] if write["offset"] != 0]
    persist = before[PERSIST:]
    plan.update(before_sha256=sha(before), persist_sha256=sha(persist), readback_verified=False)
    record = directory / "installation.json"
    write_atomic_json(record, plan)
    with (directory / "before.bin").open("rb+") as stream:
        os.fsync(stream.fileno())

    # Stage both writes before modifying NOR. Do not switch the boot code
    # until the entire payload region has been read back successfully.
    payload = directory / "write-0x80000.bin"
    boot = directory / "write-0x0.bin"
    payload.write_bytes(prefix[FIT_OFFSET:])
    if update_boot:
        boot.write_bytes(prefix[:FIT_OFFSET])
    check_device(args.xfel, args.expected_sid)
    run(args.xfel, "spinor", "write", hex(FIT_OFFSET), payload, timeout=300)
    if read("payload-back.bin", FIT_OFFSET, PERSIST - FIT_OFFSET) != prefix[FIT_OFFSET:]:
        raise ValueError("Payload readback mismatch. Boot region untouched. Leave board in FEL")
    check_device(args.xfel, args.expected_sid)
    if update_boot:
        run(args.xfel, "spinor", "write", "0x0", boot, timeout=300)
    after = read("after.bin", 0, SIZE)
    if after[PERSIST:] != persist:
        raise ValueError("Live persist changed during NOR write. Leave board in FEL")
    if after[:PERSIST] != prefix:
        raise ValueError("NOR readback differs from target. Leave board in FEL")
    plan.update(readback_verified=True, after_sha256=sha(after))
    write_atomic_json(record, plan)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    commands = parser.add_subparsers(dest="command", required=True)
    install = commands.add_parser("install", allow_abbrev=False, help="Replace Boot0 with the exported NOR SPL")
    install.add_argument("export", type=Path)
    rollback = commands.add_parser("rollback", allow_abbrev=False, help="Restore this board's original boot and payload")
    rollback.add_argument("backup", type=Path, help="Original before.bin from this board")
    rollback.add_argument("--sha256", required=True, help="Original before_sha256 from installation.json")
    for command in (install, rollback):
        command.add_argument("--execute", action="store_true", help="Write and verify NOR using pyusb and xfel")
        command.add_argument("--confirm-hardware-fel", action="store_true",
                             help="I have verified hardware FEL entry independent of the installed firmware")
        command.add_argument("--expected-sid")
        command.add_argument("--backup-directory", type=Path, help="New private directory for full backup and readbacks")
        command.add_argument("--xfel", default="xfel")
    args = parser.parse_args(argv)
    if args.execute and not (args.confirm_hardware_fel and args.expected_sid and args.backup_directory):
        parser.error("--execute requires --confirm-hardware-fel, --expected-sid and --backup-directory")
    if args.expected_sid is not None and not re.fullmatch(r"[0-9a-fA-F]{32}", args.expected_sid):
        parser.error("--expected-sid must contain 32 hexadecimal digits")

    prefix = install_prefix(args.export) if args.command == "install" else rollback_prefix(args.backup, args.sha256)
    plan = {
        "command": args.command, "execute": args.execute, "expected_sid": args.expected_sid,
        "backup_directory": str(args.backup_directory) if args.backup_directory else None,
        "backup_bytes": SIZE, "prefix_sha256": sha(prefix),
        "writes": [{"offset": FIT_OFFSET, "bytes": PERSIST - FIT_OFFSET}, {"offset": 0, "bytes": FIT_OFFSET}],
        "preserve_live_persist_from": PERSIST, "verification_bytes": SIZE,
    }
    if args.command == "rollback":
        plan["original_backup_sha256"] = args.sha256
    if args.execute:
        execute(args, prefix, plan)
    print(json.dumps(plan, indent=2))


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")
    main()
