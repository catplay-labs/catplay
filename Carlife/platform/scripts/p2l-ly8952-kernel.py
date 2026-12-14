#!/usr/bin/env python3
"""Build an isolated, offline LY8952 kernel and AIC8800D80 SDIO ABI candidate.

No image packing, firmware copying, radio startup, hardware access or BitBake.
"""

import argparse
import hashlib
import json
import logging
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import struct

ROOT = Path(__file__).resolve().parents[1]
SDIO = Path("src/SDIO/driver_fw/driver/aic8800")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Build:
    def __init__(self, output):
        self.output = output
        self.logs = output / "logs"
        self.logs.mkdir(parents=True, exist_ok=True)
        self.sequence = 0

    def run(self, *args, cwd=None):
        self.sequence += 1
        command = list(map(str, args))
        log = self.logs / f"{self.sequence:03d}-{Path(command[0]).name}.log"
        record = {"argv": command, "cwd": str(cwd) if cwd else None,
                  "log": str(log.relative_to(self.output))}
        with (self.output / "commands.jsonl").open("a") as stream:
            stream.write(json.dumps(record) + "\n")
        logging.info("Running %s (log: %s)", shlex.join(command), log)
        with log.open("w") as stream:
            subprocess.run(command, cwd=cwd, stdout=stream, stderr=subprocess.STDOUT, check=True)
        return log.read_text()

    def extract(self, archive, destination):
        destination.mkdir()
        self.run("tar", "-xf", archive, "-C", destination, "--strip-components=1")

    def patch(self, source, patch):
        # The path is passed as an argument; no shell interpolation.
        self.run("patch", "--batch", "--fuzz=0", "-p1", "-i", patch.resolve(), cwd=source)


def verify_archive(archive, spec):
    if digest(archive) != spec["sha256"]:
        raise ValueError(f"Archive checksum mismatch: {archive}")


def kernel_patches():
    return [p for directory in ("patches-linux-7.2.7", "patches-p2l-accessory", "patches-p2l-diagnostics", "patches-linux-ly8952")
            for p in sorted((ROOT / "kernel" / directory).glob("*.patch"))
            if not p.name.startswith("0001-btrtl-")]


def sdio_patch(text):
    """Select upstream SDIO diff sections, preserving their exact text and order."""
    sections = re.split(r"(?=^diff --git )", text, flags=re.M)
    return "".join(section for section in sections
                   if section.startswith("diff --git a/src/SDIO/"))


def aic_options():
    # Generic upstream Linux SDIO path; no Tina/Rockchip private power hooks.
    # btlpm is not an HCI transport and is deliberately excluded.
    return ["CONFIG_AIC8800_BTLPM_SUPPORT=n", "CONFIG_AIC8800_WLAN_SUPPORT=m", "CONFIG_AIC_WLAN_SUPPORT=m",
            "CONFIG_PLATFORM_ALLWINNER=n", "CONFIG_PLATFORM_ROCKCHIP=n", "CONFIG_PLATFORM_ROCKCHIP2=n",
            "CONFIG_PLATFORM_AMLOGIC=n", "CONFIG_PLATFORM_UBUNTU=y", "CONFIG_USE_FW_REQUEST=y",
            "CONFIG_GPIO_WAKEUP=n", "CONFIG_OOB=n", "CONFIG_SDIO_BT=n"]


def abi_report(build, kernel, modules, cross):
    exports = {line.split()[1] for file in [kernel / "Module.symvers", *modules]
               for line in file.read_text().splitlines() if line.strip()}
    reports = []
    driver = build.output / "aic8800" / SDIO
    for module in sorted([*driver.rglob("*.ko"), *kernel.rglob("*.ko")]):
        undefined = build.run(cross + "nm", "--undefined-only", module)
        imports = [line.split()[-1] for line in undefined.splitlines() if line.split()[-2] == "U"]
        unresolved = sorted(set(imports) - exports)
        info = build.run("modinfo", module)
        vermagic = re.search(r"^vermagic:\s+(.+)$", info, re.M).group(1)
        release = (kernel / "include/config/kernel.release").read_text().strip()
        if vermagic.split()[0] != release or unresolved:
            raise ValueError(f"Module ABI mismatch: {module}: {vermagic}, unresolved={unresolved}")
        build.run(cross + "readelf", "-h", "-A", "-S", module)
        build.run(cross + "size", "-A", module)
        reports.append({"module": str(module.relative_to(build.output)), "vermagic": vermagic,
                        "imports": sorted(imports), "unresolved": unresolved})
    (build.output / "abi.json").write_text(json.dumps(reports, indent=2) + "\n")
    return reports


def elf32_symbol(path, name):
    """Read a named static symbol from a little-endian ARM ELF relocatable module."""
    data = path.read_bytes()
    if data[:6] != b"\x7fELF\x01\x01" or struct.unpack_from("<H", data, 18)[0] != 40:
        raise ValueError(f"Expected ELF32 little-endian ARM module: {path}")
    offset = struct.unpack_from("<I", data, 32)[0]
    stride, count = struct.unpack_from("<HH", data, 46)
    sections = [struct.unpack_from("<10I", data, offset + i * stride) for i in range(count)]
    for section in sections:
        if section[1] != 2:  # SHT_SYMTAB
            continue
        strings = sections[section[6]]
        names = data[strings[4]:strings[4] + strings[5]]
        for pos in range(section[4], section[4] + section[5], section[9]):
            key, value, size, _, _, index = struct.unpack_from("<IIIBBH", data, pos)
            end = names.index(b"\0", key)
            if names[key:end].decode() == name:
                source = sections[index]
                start = source[4] + value
                return data[start:start + size]
    raise ValueError(f"Missing compiled symbol {name}: {path}")


def controller_record(data):
    # Locked AICWF_IC enum: D80 is index 3. aicbt_info_t has six uint32_t fields.
    keys = ("btmode", "btport", "uart_baud", "uart_flowctrl", "lpm_enable", "txpwr_lvl")
    record = dict(zip(keys, struct.unpack_from("<6I", data, 3 * 24)))
    expected = dict(zip(keys, (5, 2, 500000, 1, 0, 0x6f2f)))
    if record != expected:
        raise ValueError(f"Compiled D80 controller config differs from LY8952 factory evidence: {record}")
    return record


def build(args):
    output = args.output.resolve()
    # Each invocation owns a fresh directory: no deleting shared stages or reusing stale objects.
    if output.exists():
        raise ValueError(f"Output already exists; select a fresh isolated directory: {output}")
    if args.jobs < 1:
        raise ValueError("--jobs must be positive")
    lock_path = ROOT / "yocto/ly8952-sources.lock.json"
    lock = json.loads(lock_path.read_text())
    for name, archive in (("linux", args.linux_archive), ("aic8800", args.aic_archive)):
        verify_archive(archive, lock[name])
    output.mkdir(parents=True)
    runner = Build(output)
    os.environ.update({"KBUILD_BUILD_TIMESTAMP": "2026-12-12 00:00:00 UTC",
                       "KBUILD_BUILD_USER": "p2l", "KBUILD_BUILD_HOST": "ly8952-offline",
                       "KBUILD_BUILD_VERSION": "1"})
    kernel = output / "linux"
    aic = output / "aic8800"
    runner.extract(args.linux_archive.resolve(), kernel)
    runner.extract(args.aic_archive.resolve(), aic)
    patches = kernel_patches()
    for patch in patches:
        runner.patch(kernel, patch)
    for patch in sorted((ROOT / "kernel/patches-aic8800/pre").glob("*.patch")):
        runner.patch(aic, patch)
        patches.append(patch)
    for spec in lock["aic8800"]["patches"]:
        patch = aic / spec["path"]
        verify_archive(patch, spec)
        selected = sdio_patch(patch.read_text())
        if selected:
            scoped = output / "sdio-patches" / patch.name
            scoped.parent.mkdir(exist_ok=True)
            scoped.write_text(selected)
            runner.patch(aic, scoped)
    for patch in sorted((ROOT / "kernel/patches-aic8800").glob("*.patch")):
        runner.patch(aic, patch)
        patches.append(patch)
    shutil.copyfile(ROOT / "kernel/linux-7.2.7-v851s.config", kernel / ".config")
    make = ["make", "-C", kernel, "ARCH=arm", f"CROSS_COMPILE={args.cross_compile}"]
    runner.run("bash", kernel / "scripts/kconfig/merge_config.sh", "-m", kernel / ".config",
               ROOT / "kernel/p2l-usb.fragment", ROOT / "kernel/ly8952.fragment", cwd=kernel)
    runner.run(*make, "olddefconfig")
    runner.run(*make, f"-j{args.jobs}", "zImage", "modules", "scripts_dtc")
    dtb = output / "board-ly8952-offline.dtb"
    runner.run(kernel / "scripts/dtc/dtc", "-I", "dts", "-O", "dtb", "-i", ROOT / "kernel/dts",
               "-o", dtb, ROOT / "kernel/dts/board-ly8952-offline.dts")
    runner.run(kernel / "scripts/dtc/dtc", "-I", "dtb", "-O", "dts", "-o",
               output / "effective-board.dts", dtb)
    runner.run(*make, f"M={aic / SDIO}", *aic_options(), f"-j{args.jobs}", "modules")
    reports = abi_report(runner, kernel, [aic / SDIO / "Module.symvers"], args.cross_compile)
    controller = controller_record(elf32_symbol(aic / SDIO / "aic8800_bsp/aic8800_bsp.ko", "aicbt_info"))
    (output / "bt-controller.json").write_text(json.dumps(controller, indent=2) + "\n")
    runner.run(args.cross_compile + "readelf", "-h", "-A", "-S", kernel / "vmlinux")
    runner.run(args.cross_compile + "size", "-A", kernel / "vmlinux")
    release = (kernel / "include/config/kernel.release").read_text().strip()
    install = output / "install"
    runner.run(*make, "modules_install", f"INSTALL_MOD_PATH={install}", "INSTALL_MOD_STRIP=1")
    module_root = install / "lib/modules" / release
    updates = module_root / "updates"
    updates.mkdir()
    for report in reports:
        source = output / report["module"]
        if not source.is_relative_to(aic):
            continue
        target = updates / source.name
        shutil.copyfile(source, target)
        runner.run(args.cross_compile + "strip", "--strip-unneeded", target)
    for name in ("build", "source"):
        path = module_root / name
        if path.is_symlink():
            path.unlink()
    depmod = runner.run("depmod", "-e", "-F", kernel / "System.map", "-b", install, release)
    if "needs unknown symbol" in depmod:
        raise ValueError("depmod found unresolved symbols; see the depmod log")
    stage = output / "stage"
    stage.mkdir()
    shutil.copytree(module_root, stage / "modules" / release)
    for source, name in ((kernel / "arch/arm/boot/zImage", "zImage"),
                         (kernel / ".config", "kernel.config"), (dtb, dtb.name),
                         (kernel / "System.map", "System.map"), (kernel / "Module.symvers", "Module.symvers")):
        shutil.copyfile(source, stage / name)
    shutil.copyfile(lock_path, output / lock_path.name)
    inputs = [lock_path, ROOT / "scripts/p2l-ly8952-kernel.py", ROOT / "kernel/linux-7.2.7-v851s.config",
              ROOT / "kernel/ly8952.fragment", ROOT / "kernel/p2l-usb.fragment",
              ROOT / "kernel/dts/board-bench.dts", ROOT / "kernel/dts/board-ly8952-offline.dts",
              ROOT / "kernel/patches-linux-ly8952/source.json", ROOT / "yocto/boards/ly8952/factory-evidence.json", *patches]
    warnings = []
    for log in sorted(runner.logs.glob("*.log")):
        for line in log.read_text().splitlines():
            if re.search(r"warning:|WARNING:|Warning \(", line):
                warnings.append({"log": str(log.relative_to(output)), "message": line})
    manifest = {"schema": 1, "board": "ly8952", "status": "offline-build-only", "release": release,
                "radio": {"wifi": "AIC8800D80 SDIO", "bluetooth": "Native AIC UART2 H4 serdev compiled; SDIO firmware-ready/shared-power ordering unimplemented",
                          "firmware_staged": False, "compiled_controller_config": controller},
                "limitations": ["No boot or hardware validation", "No flash image or partition map generated",
                                "No matching firmware/calibration staged", "Native H4 serdev compiled only; cold-start sequencing and hardware validation pending"],
                "environment": {"KBUILD_BUILD_TIMESTAMP": os.environ["KBUILD_BUILD_TIMESTAMP"],
                                "compiler": runner.run(args.cross_compile + "gcc", "--version").splitlines()[0]},
                "source_lock": lock,
                "applied_sdio_patches": {str(p.relative_to(output)): digest(p) for p in sorted((output / "sdio-patches").glob("*.patch"))},
                "inputs": {str(p.relative_to(ROOT)): digest(p) for p in inputs},
                "artifacts": {str(p.relative_to(stage)): {"sha256": digest(p), "bytes": p.stat().st_size}
                              for p in sorted(stage.rglob("*")) if p.is_file()}, "abi": reports, "warnings": warnings}
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    logging.info("Offline build complete: %s", output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--linux-archive", type=Path, required=True)
    parser.add_argument("--aic-archive", type=Path, required=True)
    parser.add_argument("--cross-compile", default="arm-linux-gnueabihf-")
    parser.add_argument("--jobs", type=int, default=2)
    build(parser.parse_args())


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError):
        logging.exception("LY8952 offline build failed")
        raise
