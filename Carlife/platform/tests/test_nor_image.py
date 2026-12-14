import argparse
import importlib.util
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).parents[1] / "scripts/p2l-nor-image.py"
SPEC = importlib.util.spec_from_file_location("p2l_nor_image", SCRIPT)
nor = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(nor)


class NorImageTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        factory = bytearray(b"\xff" * nor.SIZE)
        factory[4:12] = b"eGON.BT0"
        struct.pack_into("<I", factory, 16, 0x9000)
        struct.pack_into("<I", factory, 12, nor.stamped_sum(factory[:0x9000], 12))
        toc = bytearray(0x58000)
        toc[:13] = b"sunxi-package"
        struct.pack_into("<II", toc, 0x20, 2, len(toc))
        for i, (name, offset, length) in enumerate(((b"u-boot", 0x400, 0x3C000), (b"dtb", 0x3C400, 0x1A5A7))):
            start = 0x40 + i * 0x170
            toc[start:start + len(name)] = name
            struct.pack_into("<II", toc, start + 64, offset, length)
        struct.pack_into("<I", toc, 0x14, nor.stamped_sum(toc, 0x14))
        factory[0x10000:0x68000] = toc
        factory[nor.END:nor.END + 12] = bytes.fromhex("851903200c000000b1b01ee4")
        cls.factory = bytes(factory)
        loader = bytearray(0x3C000)
        loader[4:12] = b"uboot\0\0\0"
        struct.pack_into("<I", loader, 12, nor.stamped_sum(loader, 12))
        cls.loader = bytes(loader)
        cls.images = {"zImage": b"kernel", "board.dtb": b"dtb", "rootfs.erofs": bytes(4096)}

    def test_backup_hash_and_factory_checksums(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "backup.bin"
            path.write_bytes(self.factory)
            self.assertEqual(nor.checked_backup(path, nor.sha(self.factory)), self.factory)
            with self.assertRaisesRegex(ValueError, "SHA256"):
                nor.checked_backup(path, "0" * 64)
            bad = bytearray(self.factory)
            bad[100] ^= 1
            path.write_bytes(bad)
            with self.assertRaisesRegex(ValueError, "Boot0 checksum"):
                nor.checked_backup(path, nor.sha(bad))

    def test_assembler_preserves_boot0_tail_and_factory_dtb(self):
        image, entries = nor.assemble(self.factory, self.loader, self.images)
        self.assertEqual(image[:nor.BEGIN], self.factory[:nor.BEGIN])
        self.assertEqual(image[nor.END:], self.factory[nor.END:])
        self.assertEqual(image[0x4C400:0x669A7], self.factory[0x4C400:0x669A7])
        self.assertEqual(entries[2][:3], (0x480000, 4096, 0x43400000))
        toc = image[0x10000:0x68000]
        self.assertEqual(nor.stamped_sum(toc, 0x14), struct.unpack_from("<I", toc, 0x14)[0])

    def test_assembler_rejects_over_capacity(self):
        with self.assertRaisesRegex(ValueError, "exceeds slot"):
            nor.assemble(self.factory, self.loader, {**self.images, "rootfs.erofs": bytes(0xA81000)})

    def test_assembler_rejects_bad_loader(self):
        loader = bytearray(self.loader)
        loader[100] ^= 1
        with self.assertRaisesRegex(ValueError, "loader checksum"):
            nor.assemble(self.factory, loader, self.images)

    def test_readback_must_match_target_and_live_protected_regions(self):
        target, _ = nor.assemble(self.factory, self.loader, self.images)
        live = bytearray(self.factory)
        live[-1] = 42
        after = bytearray(target)
        after[nor.END:] = live[nor.END:]
        nor.verify_readback(live[:nor.BEGIN], live[nor.END:], after, target)
        after[0x80000] ^= 1
        with self.assertRaisesRegex(ValueError, "differs"):
            nor.verify_readback(live[:nor.BEGIN], live[nor.END:], after, target)
        after[0x80000] ^= 1
        after[-1] ^= 1
        with self.assertRaisesRegex(ValueError, "protected"):
            nor.verify_readback(live[:nor.BEGIN], live[nor.END:], after, target)

    def installation(self, directory):
        root = Path(directory)
        target, _ = nor.assemble(self.factory, self.loader, self.images)
        (root / "u5a-nor.bin").write_bytes(target)
        (root / "nor-manifest.json").write_text(json.dumps({"image_sha256": nor.sha(target), "boot0_sha256": nor.sha(self.factory[:nor.BEGIN])}))
        return argparse.Namespace(image=root, expected_sid="a" * 32, execute=True, xfel="unused",
                                  backup_directory=root / "backup", existing_backup=None,
                                  existing_backup_sha256=None), target

    def reuse_backup(self, args, data=None):
        data = self.factory if data is None else data
        args.existing_backup = args.image / "existing.bin"
        args.existing_backup.write_bytes(data)
        args.existing_backup_sha256 = nor.sha(data)

    def flash_device(self, args, flash, reads, writes, *, corrupt_offset=None, short_read=None):
        def xfel(_tool, *command, timeout=30):
            if command[0] == "version": return "AWUSBFEX 0x00188600"
            if command[0] == "sid": return args.expected_sid
            if command[:2] == ("spinor", "read"):
                offset, length = int(command[2], 0), int(command[3], 0)
                reads.append((offset, length))
                data = flash[offset:offset + length]
                if short_read == (offset, length):
                    data = data[:-1]
                Path(command[4]).write_bytes(data)
            else:
                self.assertEqual(command[:3], ("spinor", "write", "0x10000"))
                data = Path(command[3]).read_bytes()
                writes.append((nor.BEGIN, len(data)))
                flash[nor.BEGIN:nor.END] = data
                if corrupt_offset is not None:
                    flash[corrupt_offset] ^= 1
            return ""
        return xfel

    def test_install_wrong_sid_cannot_write(self):
        with tempfile.TemporaryDirectory() as directory:
            args, _ = self.installation(directory)
            with patch.object(nor, "run", side_effect=["AWUSBFEX 0x00188600", "b" * 32]) as run:
                with self.assertRaisesRegex(ValueError, "SID differs"):
                    nor.install(args)
                self.assertEqual(run.call_count, 2)
            self.assertFalse(args.backup_directory.exists())

    def test_install_fresh_backup_and_readback_preserve_live_tail(self):
        with tempfile.TemporaryDirectory() as directory:
            args, target = self.installation(directory)
            flash = bytearray(self.factory)
            flash[-1] = 42
            original = bytes(flash)
            reads, writes = [], []
            with patch.object(nor, "run", side_effect=self.flash_device(args, flash, reads, writes)):
                result = nor.install(args)
            self.assertTrue(result["readback_verified"])
            self.assertEqual(reads, [(0, nor.SIZE), (0, nor.SIZE)])
            self.assertEqual(writes, [(nor.BEGIN, nor.END - nor.BEGIN)])
            self.assertEqual((args.backup_directory / "before.bin").read_bytes(), original)
            self.assertEqual(flash[nor.END:], original[nor.END:])
            self.assertEqual(flash[nor.BEGIN:nor.END], target[nor.BEGIN:nor.END])

    def test_install_reuses_backup_and_preserves_current_paired_tail(self):
        with tempfile.TemporaryDirectory() as directory:
            args, target = self.installation(directory)
            self.reuse_backup(args)
            flash = bytearray(self.factory)
            flash[-1] = 42
            original = bytes(flash)
            reads, writes = [], []
            with patch.object(nor, "run", side_effect=self.flash_device(args, flash, reads, writes)):
                result = nor.install(args)
            self.assertEqual(reads, [(0, nor.BEGIN), (nor.END, nor.SIZE - nor.END), (0, nor.SIZE)])
            self.assertEqual(writes, [(nor.BEGIN, nor.END - nor.BEGIN)])
            self.assertTrue(result["readback_verified"])
            self.assertEqual(result["existing_backup_sha256"], nor.sha(self.factory))
            self.assertEqual(result["boot0_sha256"], nor.sha(original[:nor.BEGIN]))
            self.assertEqual(result["persist_sha256"], nor.sha(original[nor.END:]))
            self.assertNotIn("before_sha256", result)
            self.assertFalse((args.backup_directory / "before.bin").exists())
            self.assertEqual((args.backup_directory / "boot0-before.bin").read_bytes(), original[:nor.BEGIN])
            self.assertEqual((args.backup_directory / "persist-before.bin").read_bytes(), original[nor.END:])
            self.assertEqual(args.backup_directory.stat().st_mode & 0o777, 0o700)
            self.assertEqual(json.loads((args.backup_directory / "installation.json").read_text()), result)
            self.assertEqual(flash[:nor.BEGIN], original[:nor.BEGIN])
            self.assertEqual(flash[nor.END:], original[nor.END:])
            self.assertEqual(flash[nor.BEGIN:nor.END], target[nor.BEGIN:nor.END])

    def test_existing_backup_options_are_required_together(self):
        for path, digest in ((Path("unused.bin"), None), (None, "a" * 64)):
            with self.subTest(path=path), tempfile.TemporaryDirectory() as directory:
                args, _ = self.installation(directory)
                args.existing_backup, args.existing_backup_sha256 = path, digest
                args.execute = False
                with patch.object(nor, "run") as run:
                    with self.assertRaisesRegex(ValueError, "supplied together"):
                        nor.install(args)
                    run.assert_not_called()

    def test_reused_backup_validation_precedes_hardware_access(self):
        bad_boot0 = bytearray(self.factory)
        bad_boot0[100] ^= 1
        different_boot0 = bytearray(self.factory)
        different_boot0[100] ^= 1
        struct.pack_into("<I", different_boot0, 12, nor.stamped_sum(different_boot0[:0x9000], 12))
        for name, data, digest, message in (
            ("short", self.factory[:-1], None, "size/SHA256"),
            ("hash", self.factory, "0" * 64, "size/SHA256"),
            ("checksum", bad_boot0, None, "Boot0 checksum"),
            ("other board", different_boot0, None, "Existing backup Boot0 differs"),
        ):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as directory:
                args, _ = self.installation(directory)
                self.reuse_backup(args, data)
                if digest is not None:
                    args.existing_backup_sha256 = digest
                with patch.object(nor, "run") as run:
                    with self.assertRaisesRegex(ValueError, message):
                        nor.install(args)
                    run.assert_not_called()
                self.assertFalse(args.backup_directory.exists())

    def test_reused_backup_still_requires_matching_live_boot0(self):
        with tempfile.TemporaryDirectory() as directory:
            args, _ = self.installation(directory)
            self.reuse_backup(args)
            flash = bytearray(self.factory)
            flash[100] ^= 1
            reads, writes = [], []
            with patch.object(nor, "run", side_effect=self.flash_device(args, flash, reads, writes)):
                with self.assertRaisesRegex(ValueError, "Live Boot0 differs"):
                    nor.install(args)
            self.assertEqual(writes, [])
            self.assertEqual((args.backup_directory / "boot0-before.bin").read_bytes(), flash[:nor.BEGIN])

    def test_reused_backup_rejects_short_protected_reads(self):
        for region in ((0, nor.BEGIN), (nor.END, nor.SIZE - nor.END)):
            with self.subTest(region=region), tempfile.TemporaryDirectory() as directory:
                args, _ = self.installation(directory)
                self.reuse_backup(args)
                reads, writes = [], []
                device = self.flash_device(args, bytearray(self.factory), reads, writes, short_read=region)
                with patch.object(nor, "run", side_effect=device):
                    with self.assertRaisesRegex(ValueError, "not a complete"):
                        nor.install(args)
                self.assertEqual(writes, [])

    def test_reused_backup_verifies_write_boundaries_and_protected_regions(self):
        for offset in (0, nor.BEGIN - 1, nor.BEGIN, nor.END - 1, nor.END, nor.SIZE - 1):
            with self.subTest(offset=hex(offset)), tempfile.TemporaryDirectory() as directory:
                args, _ = self.installation(directory)
                self.reuse_backup(args)
                reads, writes = [], []
                device = self.flash_device(args, bytearray(self.factory), reads, writes, corrupt_offset=offset)
                with patch.object(nor, "run", side_effect=device):
                    with self.assertRaisesRegex(ValueError, "protected|differs from the install image"):
                        nor.install(args)
                record = json.loads((args.backup_directory / "installation.json").read_text())
                self.assertNotIn("readback_verified", record)

    def test_reused_backup_rejects_incomplete_verification_read(self):
        with tempfile.TemporaryDirectory() as directory:
            args, _ = self.installation(directory)
            self.reuse_backup(args)
            reads, writes = [], []
            device = self.flash_device(args, bytearray(self.factory), reads, writes, short_read=(0, nor.SIZE))
            with patch.object(nor, "run", side_effect=device):
                with self.assertRaisesRegex(ValueError, "readback is not a complete"):
                    nor.install(args)

    def test_reused_backup_cli_dry_run_has_concrete_plan_without_xfel(self):
        with tempfile.TemporaryDirectory() as directory:
            args, _ = self.installation(directory)
            self.reuse_backup(args)
            output = subprocess.check_output([
                sys.executable, str(SCRIPT), "install", "--image", str(args.image),
                "--expected-sid", args.expected_sid, "--backup-directory", str(args.backup_directory),
                "--existing-backup", str(args.existing_backup),
                "--existing-backup-sha256", args.existing_backup_sha256,
                "--xfel", "/nonexistent/xfel",
            ], text=True)
            plan = json.loads(output)
            self.assertFalse(plan["execute"])
            self.assertEqual(plan["backup_mode"], "existing")
            self.assertEqual((plan["write_begin"], plan["write_end"]), (nor.BEGIN, nor.END))
            self.assertEqual(plan["pre_write_reads"], [{"offset": 0, "bytes": nor.BEGIN},
                                                      {"offset": nor.END, "bytes": nor.SIZE - nor.END}])
            self.assertEqual(plan["verification_read"], {"offset": 0, "bytes": nor.SIZE})
            self.assertFalse(args.backup_directory.exists())


if __name__ == "__main__":
    unittest.main()
