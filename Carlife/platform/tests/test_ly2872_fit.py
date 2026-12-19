"""Host-only packaging and recovery checks. No FEL device needed."""
import hashlib
import json
from pathlib import Path
import runpy
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))
import p2l_fit as fit

prepare = runpy.run_path(str(SCRIPTS / "p2l-recover.py"))["prepare"]


class FitTests(unittest.TestCase):
    def test_egon(self):
        data = bytearray(512)
        data[:12] = bytes.fromhex("160000ea") + b"eGON.BT0"
        struct.pack_into("<II", data, 12, 0x5F0A6C39, len(data))
        struct.pack_into("<I", data, 12, sum(struct.unpack("<128I", data)) & 0xFFFFFFFF)
        fit.checked_egon(data, 512)
        with self.assertRaises(ValueError):
            fit.checked_egon(data, 511)
        data[-1] = 1
        with self.assertRaises(ValueError):
            fit.checked_egon(data, 512)

    def test_recovery_input_integrity(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tools").mkdir()
            hashes = {}
            spl = bytearray(512)
            spl[:12] = bytes.fromhex("160000ea") + b"eGON.BT0"
            struct.pack_into("<II", spl, 12, 0x5F0A6C39, len(spl))
            struct.pack_into("<I", spl, 12, sum(struct.unpack("<128I", spl)) & 0xFFFFFFFF)
            blobs = {fit.FEL_SPL: bytes(spl), fit.UBOOT: b"uboot", "recovery.itb": b"fit",
                     "tools/recov.py": b"recov", "tools/fel_client.py": b"fel"}
            for name, data in blobs.items():
                (root / name).write_bytes(data)
                hashes[name] = hashlib.sha256(data).hexdigest()
            (root / "p2l-base-manifest.json").write_text(json.dumps(
                {"boot_chain": "spl", "boot": {"sha256": hashes}}))
            self.assertFalse(prepare(root).staging)

            # Oversized U-Boot proper must be rejected even if its hash matches.
            huge = b"\0" * (0xC00000 + 1)
            (root / fit.UBOOT).write_bytes(huge)
            hashes[fit.UBOOT] = hashlib.sha256(huge).hexdigest()
            (root / "p2l-base-manifest.json").write_text(json.dumps(
                {"boot_chain": "spl", "boot": {"sha256": hashes}}))
            with self.assertRaisesRegex(ValueError, "RAM window"):
                prepare(root)

            (root / fit.UBOOT).write_bytes(blobs[fit.UBOOT])
            hashes[fit.UBOOT] = hashlib.sha256(blobs[fit.UBOOT]).hexdigest()
            (root / "p2l-base-manifest.json").write_text(json.dumps(
                {"boot_chain": "spl", "boot": {"sha256": hashes}}))
            (root / "recovery.itb").write_bytes(b"modified")
            with self.assertRaisesRegex(ValueError, "hash mismatch"):
                prepare(root)

    @unittest.skipUnless(all(shutil.which(cmd) for cmd in ("mkimage", "dtc", "fdtget", "fdtput")),
                         "Needs device-tree-compiler and u-boot-tools")
    def test_fit_placement(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("zImage", "rootfs.erofs", "rescue"):
                (root / name).write_bytes(name.encode())
            subprocess.run(["dtc", "-I", "dts", "-O", "dtb", "-o", root / "board.dtb"],
                           input=b'/dts-v1/; / { soc { spi@4025000 { status = "okay"; }; };'
                                 b' chosen { linux,initrd-start = <1>; linux,initrd-end = <2>; }; };', check=True)
            fit.build_fit(root)
            fit.build_fit(root, root / "rescue")
            for name, prop in (("fitImage", "loadables"), ("recovery.itb", "ramdisk")):
                value = subprocess.check_output(["fdtget", root / name, "/configurations/ly2872", prop])
                self.assertEqual(value.strip(), b"rootfs")
            rescued = root / "rescue.dtb"
            data = subprocess.check_output(["fdtget", "-t", "bx", root / "recovery.itb", "/images/fdt", "data"])
            rescued.write_bytes(bytes(int(x, 16) for x in data.split()))
            self.assertEqual(subprocess.check_output(["fdtget", rescued, "/soc/spi@4025000", "status"]).strip(),
                             b"disabled")
            self.assertIn(b"c2a_boot=recovery", subprocess.check_output(["fdtget", rescued, "/chosen", "bootargs"]))

