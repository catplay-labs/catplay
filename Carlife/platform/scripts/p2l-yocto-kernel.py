#!/usr/bin/env python3
"""Build the upstream external kernel and RTL module without Buildroot."""

import argparse
import hashlib
import json
import logging
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def run(*args, cwd=None):
    logging.info("Running %s", " ".join(map(str, args)))
    subprocess.run(list(map(str, args)), cwd=cwd, check=True)


def source_tree(archive, destination, patches, sources=()):
    marker = destination / ".p2l-patched-source.json"
    expected = {str(p.relative_to(ROOT)): hashlib.sha256(p.read_bytes()).hexdigest() for p in [archive, *patches, *sources]}
    if destination.exists():
        if not marker.exists() or json.loads(marker.read_text()) != expected:
            raise ValueError(f"Source inputs changed at {destination}; select a fresh output directory to rebuild")
        return
    destination.mkdir(parents=True)
    run("tar", "-xf", archive, "-C", destination, "--strip-components=1")
    for patch in patches:
        with patch.open("rb") as source:
            subprocess.run(["patch", "--batch", "--fuzz=0", "-p1"], cwd=destination, stdin=source, check=True)
    for source in sources:
        shutil.copyfile(source, destination / "drivers/spi" / source.name)
    marker.write_text(json.dumps(expected, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--prepared-kernel", type=Path,
                        help="Build only RTL against this prepared kernel; stage inside --output")
    parser.add_argument("--stage", type=Path,
                        help="Stage a full build here instead of build/yocto-stage/ly2872")
    parser.add_argument("--cross-compile", default="arm-linux-gnueabihf-")
    parser.add_argument("--jobs", type=int, default=2)
    args = parser.parse_args()
    if args.prepared_kernel and args.output is None:
        parser.error("--prepared-kernel requires an independent --output directory")
    if args.prepared_kernel and args.stage is not None:
        parser.error("--prepared-kernel always stages inside --output; --stage is for full builds")
    args.output = (args.output or Path("/yocto/kernel-ly2872")).resolve()
    lock = json.loads((ROOT / "yocto/p2l-sources.lock.json").read_text())
    specs = {entry["name"]: entry for entry in lock["external"]}
    for spec in ([specs["rtl8733bs"]] if args.prepared_kernel else specs.values()):
        archive = ROOT / spec["path"]
        if hashlib.sha256(archive.read_bytes()).hexdigest() != spec["sha256"]:
            raise ValueError(f"Archive checksum mismatch: {archive}")
    kernel = args.prepared_kernel.resolve() if args.prepared_kernel else args.output / "linux"
    if args.prepared_kernel and (args.output.is_relative_to(kernel) or kernel.is_relative_to(args.output)):
        parser.error("--output must be separate from --prepared-kernel")
    rtl = args.output / "rtl8733bs"
    patches = [p for directory in ("patches-linux-7.2.7", "patches-p2l-accessory", "patches-p2l-diagnostics", "patches-p2l-led") for p in sorted((ROOT / "kernel" / directory).glob("*.patch"))]
    source_tree(ROOT / specs["rtl8733bs"]["path"], rtl, sorted((ROOT / "kernel/patches-rtl8733bs").glob("*.patch")))
    make = ["make", "-C", kernel, "ARCH=arm", f"CROSS_COMPILE={args.cross_compile}"]
    if not args.prepared_kernel:
        source_tree(ROOT / specs["linux"]["path"], kernel, patches,
                    sources=sorted((ROOT / "kernel/ly2872-led").glob("*.[ch]")))
        shutil.copyfile(ROOT / "kernel/linux-7.2.7-v851s.config", kernel / ".config")
        run("bash", kernel / "scripts/kconfig/merge_config.sh", "-m", kernel / ".config", ROOT / "kernel/p2l-usb.fragment", ROOT / "kernel/ly2872-led.fragment", cwd=kernel)
        run(*make, "olddefconfig")
        run(*make, f"-j{args.jobs}", "zImage", "modules")
    release = (kernel / "include/config/kernel.release").read_text().strip()
    stage = args.output / "stage" if args.prepared_kernel else (args.stage.resolve() if args.stage else ROOT / "build/yocto-stage/ly2872")
    install_root = args.output / "install"
    if not args.prepared_kernel:
        run(*make, "modules_install", f"INSTALL_MOD_PATH={install_root}", "INSTALL_MOD_STRIP=1")
    run("make", "-C", rtl, "ARCH=arm", f"CROSS_COMPILE={args.cross_compile}",
        f"KSRC={kernel}", f"KVER={release}", "CONFIG_PLATFORM_I386_PC=n", "CONFIG_RTL8733BS=m",
        "CONFIG_BR_EXT=n", "CONFIG_AP_MODE=y", "CONFIG_BT_COEXIST=y",
        "CONFIG_RTW_DEBUG=n", "CONFIG_PROC_DEBUG=y", "CONFIG_MP_INCLUDED=n", "CONFIG_POWER_SAVING=n",
        "CONFIG_LAYER2_ROAMING=n", "CONFIG_RTW_MBO=n", "CONFIG_P2P=y", "CONFIG_TDLS=n",
        "CONFIG_WIFI_MONITOR=n", "CONFIG_DFS_MASTER=n",
        "USER_EXTRA_CFLAGS=-DCONFIG_LITTLE_ENDIAN -DCONFIG_IOCTL_CFG80211 -DRTW_USE_CFG80211_STA_EVENT -DCONFIG_RTW_IOCTL_SET_COUNTRY -DCONFIG_CONCURRENT_MODE",
        f"-j{args.jobs}", "modules")
    installed = install_root / "lib/modules" / release
    updates = installed / "updates"
    updates.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(rtl / "8733bs.ko", updates / "8733bs.ko")
    run(args.cross_compile + "strip", "--strip-unneeded", updates / "8733bs.ko")
    for link in (installed / "build", installed / "source"):
        if link.is_symlink():
            link.unlink()
    if not args.prepared_kernel:
        run("depmod", "-b", install_root, release)
    else:
        logging.info("RTL-only stage; regenerate dependency indexes against the complete target root")
    modules = stage / "modules" / release
    if modules.exists():
        shutil.rmtree(modules)
    modules.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(installed, modules, symlinks=True)
    logging.info("%s built for %s in %s", "RTL module" if args.prepared_kernel else "Kernel and modules", release, args.output)


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError):
        logging.exception("External Yocto kernel build failed")
        raise
