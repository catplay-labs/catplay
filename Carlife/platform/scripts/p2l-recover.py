#!/usr/bin/env python3
"""Boot the LY2872 RAM-only USB recovery FIT using CatPlay's deployed FEL tools."""

import argparse
from dataclasses import replace
import hashlib
import json
import logging
from pathlib import Path
import re
import subprocess
import sys

from p2l_fit import FEL_SPL, KERNEL, PROPER, RAM_FIT, UBOOT, boot_filenames, checked_egon

UBOOT_LIMIT = 0xC00000


def prepare(directory):
    manifest = json.loads((directory / "p2l-base-manifest.json").read_text())
    if manifest["boot_chain"] != "spl":
        raise ValueError("RAM recovery needs an LY2872 SPL export")
    machine = manifest.get("machine", "ly2872")
    fel_spl, _, uboot = boot_filenames(machine)
    for name in (fel_spl, uboot, "recovery.itb", "tools/recov.py", "tools/fel_client.py"):
        digest = hashlib.sha256((directory / name).read_bytes()).hexdigest()
        if digest != manifest["boot"]["sha256"][name]:
            raise ValueError(f"Recovery artifact hash mismatch for {name}")
    checked_egon((directory / fel_spl).read_bytes(), 0x18000)
    if not 0 < (directory / uboot).stat().st_size <= UBOOT_LIMIT:
        raise ValueError(f"U-Boot proper outside {machine} RAM window")
    if not 0 < (directory / "recovery.itb").stat().st_size <= KERNEL - RAM_FIT:
        raise ValueError("Recovery FIT outside RAM window")
    return argparse.Namespace(platform="v851", kernel=directory / "recovery.itb",
                              u_boot=directory / uboot, fel_spl=directory / fel_spl,
                              staging=False, staging_proper=False, monitor_seconds=90)


def execute(args, expected_sid, xfel):
    import usb.core

    if len(list(usb.core.find(find_all=True, idVendor=0x1F3A, idProduct=0xEFE8))) != 1:
        raise RuntimeError("Connect exactly one Allwinner FEL device")
    if usb.core.find(idVendor=0x0525):
        raise RuntimeError("Disconnect the existing 0525 USB gadget before monitoring recovery")
    sid = subprocess.check_output([xfel, "sid"], text=True, timeout=10).strip()
    if sid.lower() != expected_sid.lower():
        raise ValueError("FEL SID differs from the selected LY2872")
    sys.path.insert(0, str(args.kernel.parent / "tools"))
    import recov
    from fel_client import FelBootError

    recov.UBOOT_FEL_LAYOUTS["v851"] = replace(recov.UBOOT_FEL_LAYOUTS["v851"], fit=RAM_FIT, proper=PROPER)
    exec_failures = []
    orig_execute = recov.SunxiFel.execute

    def logged_execute(self, addr):
        try:
            return orig_execute(self, addr)
        except (FelBootError, usb.core.USBError) as exc:
            logging.warning("FEL execute @ %#x raised %s: %s", addr, type(exc).__name__, exc)
            exec_failures.append((addr, exc))
            raise

    recov.SunxiFel.execute = logged_execute
    try:
        result = recov.boot_uboot(args)
    finally:
        recov.SunxiFel.execute = orig_execute
    if result:
        detail = "; ".join(f"{a:#x}: {e}" for a, e in exec_failures)
        suffix = f" (FEL execute errors: {detail})" if detail else ""
        raise RuntimeError(f"Upstream FEL recovery failed with status {result}{suffix}")
    if usb.core.find(idVendor=0x0525, idProduct=0xA4A1) is None:
        raise RuntimeError("Missing recovery NCM gadget 0525:a4a1")


def main():
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("export", type=Path)
    parser.add_argument("--execute", action="store_true")
    parser.add_argument("--expected-sid")
    parser.add_argument("--xfel", default="xfel")
    options = parser.parse_args()
    args = prepare(options.export.resolve())
    print(f"FEL RAM only: {args.kernel} at {RAM_FIT:#x}, U-Boot at {PROPER:#x}")
    if options.execute:
        if not re.fullmatch(r"[0-9a-fA-F]{32}", options.expected_sid or ""):
            parser.error("--execute requires --expected-sid with 32 hexadecimal digits")
        execute(args, options.expected_sid, options.xfel)


if __name__ == "__main__":
    main()
