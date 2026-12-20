"""Package the upstream eGON SPL and standard U-Boot FITs. No device I/O."""

import hashlib
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

TEMPLATE = Path(__file__).resolve().parents[1] / "boot/ly2872.its"
FIT_OFFSET = 0x80000
PERSIST = 0xF00000
RAM_FIT = 0x40080000
KERNEL = 0x41000000
PROPER = 0x42000000
FEL_SPL = "ly2872-u-boot-fel.egon.bin"
NOR_SPL = "ly2872-u-boot-spl.egon.bin"
UBOOT = "ly2872-u-boot-proper.bin"


def boot_filenames(machine="ly2872"):
    return (
        f"{machine}-u-boot-fel.egon.bin",
        f"{machine}-u-boot-spl.egon.bin",
        f"{machine}-u-boot-proper.bin",
    )


def checked_egon(blob, limit):
    # Same eGON length and stamp convention as meta-sunxi's u-boot append.
    if not 96 <= len(blob) <= limit or len(blob) % 512 or blob[:12] != bytes.fromhex("160000ea") + b"eGON.BT0":
        raise ValueError("Invalid V851 eGON header or SRAM size")
    checksum, length = struct.unpack_from("<II", blob, 12)
    total = sum(v for v, in struct.iter_unpack("<I", blob)) - checksum + 0x5F0A6C39
    if length != len(blob) or total & 0xFFFFFFFF != checksum:
        raise ValueError("Invalid eGON declared length or checksum")


def build_fit(output, recovery=None):
    its = TEMPLATE.read_text()
    with tempfile.TemporaryDirectory(dir=output) as directory:
        work = Path(directory)
        (work / "zImage").symlink_to((output / "zImage").resolve())
        dtb = work / "board.dtb"
        shutil.copyfile(output / "board.dtb", dtb)
        command = ["mkimage"]
        if recovery is None:
            rootfs = output / "rootfs.erofs"
            name = "fitImage"
            limit = PERSIST - FIT_OFFSET
            command += ["-E", "-B", "0x200"]
        else:
            # U-Boot proper places the recovery ramdisk and DTB below its
            # relocated heap. Do not force the production SPL addresses.
            rootfs = recovery
            name = "recovery.itb"
            limit = KERNEL - RAM_FIT
            its = its.replace('loadables = "rootfs"', 'ramdisk = "rootfs"')
            its = its.replace('load = <0x43400000>;', 'os = "linux";').replace('load = <0x43000000>;', '')
            subprocess.run(["fdtput", "-t", "s", dtb, "/soc/spi@4025000", "status", "disabled"], check=True)
            subprocess.run(["fdtput", "-d", dtb, "/chosen", "linux,initrd-start", "linux,initrd-end"], check=True)
            args = "root=/dev/initrd rootfstype=erofs ro init=/usr/bin/carlinkit_otalib c2a_boot=recovery console=ttyS0,115200"
            subprocess.run(["fdtput", "-t", "s", dtb, "/chosen", "bootargs", args], check=True)
        (work / "rootfs.erofs").symlink_to(rootfs.resolve())
        (work / "image.its").write_text(its)
        subprocess.run(command + ["-f", "image.its", name], cwd=work, check=True)
        image = work / name
        if not 0 < image.stat().st_size <= limit:
            raise ValueError(f"{name} exceeds the {limit:#x} byte slot")
        if recovery is None:
            with image.open("rb") as stream:
                magic, size = struct.unpack(">II", stream.read(8))
            if magic != 0xD00DFEED or size > 0x10000:
                raise ValueError("FIT metadata exceeds SPL header window or has invalid magic")
        image.replace(output / name)


def export_fit(deploy, output, recovery, machine="ly2872"):
    fel_spl, nor_spl, uboot = boot_filenames(machine)
    boot = deploy / "p2l-boot"
    tools = output / "tools"
    tools.mkdir(exist_ok=True)
    for name in ("recov.py", "fel_client.py"):
        shutil.copyfile(deploy / "tools" / name, tools / name)
    for name, limit in ((nor_spl, 0x1E000), (fel_spl, 0x18000)):
        checked_egon((boot / name).read_bytes(), limit)
        shutil.copyfile(boot / name, output / name)
    if not 0 < (boot / uboot).stat().st_size <= 0xC00000:
        raise ValueError(f"U-Boot proper exceeds the {machine} recovery window")
    shutil.copyfile(boot / uboot, output / uboot)
    build_fit(output)
    build_fit(output, recovery)
    # No bytes for the live JFFS2 tail. The Boot0 installer cannot consume this format.
    prefix = (output / nor_spl).read_bytes().ljust(FIT_OFFSET, b"\xff")
    (output / "spl-fit.bin").write_bytes(prefix + (output / "fitImage").read_bytes())
    names = [nor_spl, fel_spl, uboot, "fitImage", "recovery.itb", "spl-fit.bin", "tools/recov.py", "tools/fel_client.py"]
    return {
        "machine": machine,
        "spl_nor": nor_spl,
        "spl_fel": fel_spl,
        "u_boot_proper": uboot,
        "u_boot_revision": (boot / "uboot-revision").read_text().strip(),
        "fit_offset": FIT_OFFSET,
        "persist_start": PERSIST,
        "fit_capacity": PERSIST - FIT_OFFSET,
        "fit_bytes": (output / "fitImage").stat().st_size,
        "sha256": {name: hashlib.sha256((output / name).read_bytes()).hexdigest() for name in names},
    }
