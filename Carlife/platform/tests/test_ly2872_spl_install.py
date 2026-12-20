"""Offline LY2872 SPL install and rollback checks with an in-memory NOR."""

from contextlib import redirect_stdout
import importlib.util
import io
import json
from pathlib import Path
import struct
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch
import zlib

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))
SPEC = importlib.util.spec_from_file_location("spl_install", SCRIPTS / "p2l-spl-install.py")
installer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(installer)

FIT_OFFSET, PERSIST, SIZE = 0x80000, 0xF00000, 0x1000000
SID = "ab" * 16


def egon(length):
    data = bytearray(length)
    data[:12] = bytes.fromhex("160000ea") + b"eGON.BT0"
    struct.pack_into("<II", data, 12, 0x5F0A6C39, length)
    struct.pack_into("<I", data, 12, sum(struct.unpack(f"<{length // 4}I", data)) & 0xFFFFFFFF)
    return bytes(data)


def build_fdt(tree):
    strings = bytearray()
    string_offsets = {}

    def str_off(name):
        if name not in string_offsets:
            string_offsets[name] = len(strings)
            strings.extend(name.encode("ascii") + b"\0")
        return string_offsets[name]

    body = bytearray()

    def emit(name, node):
        body.extend(struct.pack(">I", 1))
        raw = name.encode("ascii") + b"\0"
        body.extend(raw.ljust((len(raw) + 3) & ~3, b"\0"))
        for prop, val in node.get("props", {}).items():
            body.extend(struct.pack(">III", 3, len(val), str_off(prop)))
            body.extend(val.ljust((len(val) + 3) & ~3, b"\0"))
        for child, subnode in node.get("children", {}).items():
            emit(child, subnode)
        body.extend(struct.pack(">I", 2))

    emit("", tree)
    body.extend(struct.pack(">I", 9))
    off_rsv = 40
    off_struct = 48
    off_strings = off_struct + len(body)
    totalsize = off_strings + len(strings)
    header = struct.pack(">10I", 0xD00DFEED, totalsize, off_struct, off_strings, off_rsv, 17, 16, 0, len(strings), len(body))
    return header + (b"\0" * 8) + bytes(body) + bytes(strings)


def make_fit(kernel_load=0x41000000, rootfs_os=None, crc_corrupt=False, bad_offset=False):
    dtb_payload = build_fdt({"props": {}, "children": {}})
    payloads = [("kernel", b"KERNEL"), ("fdt", dtb_payload), ("rootfs", b"ROOTFS")]
    ext = bytearray()
    offsets = {}
    for name, data in payloads:
        offsets[name] = (len(ext), len(data))
        ext.extend(data.ljust((len(data) + 3) & ~3, b"\0"))
    if bad_offset:
        offsets["rootfs"] = (len(ext) + 64, 6)
    images = {}
    for (name, data), load_addr in zip(payloads, (kernel_load, 0x43000000, 0x43400000)):
        off, sz = offsets[name]
        props = {
            "load": struct.pack(">I", load_addr),
            "data-offset": struct.pack(">I", off),
            "data-size": struct.pack(">I", sz),
        }
        if name == "kernel":
            props["entry"] = struct.pack(">I", 0x41000000)
            props["os"] = b"linux\0"
        if name == "rootfs" and rootfs_os is not None:
            props["os"] = rootfs_os
        crc = (zlib.crc32(data) & 0xFFFFFFFF) ^ (1 if (crc_corrupt and name == "kernel") else 0)
        images[name] = {
            "props": props,
            "children": {"hash-1": {"props": {"algo": b"crc32\0", "value": struct.pack(">I", crc)}}},
        }
    fdt = build_fdt({
        "children": {
            "images": {"children": images},
            "configurations": {
                "props": {"default": b"ly2872\0"},
                "children": {"ly2872": {"props": {"kernel": b"kernel\0", "fdt": b"fdt\0", "loadables": b"rootfs\0"}}},
            },
        },
    })
    return fdt.ljust((len(fdt) + 3) & ~3, b"\0") + bytes(ext)


class SplInstallTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.output = self.root / "backup"
        self.spl = egon(512)
        self.fit = make_fit()
        self.export(self.spl, self.fit)
        self.install = ["install", str(self.root)]
        self.write = ["--execute", "--confirm-hardware-fel", "--expected-sid", SID,
                      "--backup-directory", str(self.output)]
        self.usb = Mock()
        self.usb.core.find.return_value = [object()]
        modules = patch.dict(sys.modules, {"usb": self.usb, "usb.core": self.usb.core})
        modules.start()
        self.addCleanup(modules.stop)
        self.io = []
        self.device_sid = SID.upper() + "\n"
        runner = patch.object(installer, "run", side_effect=self.xfel)
        self.run_xfel = runner.start()
        self.addCleanup(runner.stop)

    def export(self, spl, fit):
        image = spl.ljust(FIT_OFFSET, b"\xff") + fit
        hashes = {}
        for name, data in ((installer.NOR_SPL, spl), ("fitImage", fit), ("spl-fit.bin", image)):
            (self.root / name).write_bytes(data)
            hashes[name] = installer.sha(data)
        self.manifest = {"board": "LY2872 / V851S / 64 MiB / RTL8733BS", "boot_chain": "spl",
                         "boot": {"sha256": hashes, "fit_offset": FIT_OFFSET, "persist_start": PERSIST}}
        self.save_manifest()

    def save_manifest(self):
        (self.root / "p2l-base-manifest.json").write_text(json.dumps(self.manifest))

    def invoke(self, argv):
        with redirect_stdout(io.StringIO()) as output:
            installer.main(argv)
        return json.loads(output.getvalue())

    def xfel(self, tool, *args, timeout=30):
        if args == ("version",):
            return "AWUSBFEX ID=0x00188600(V851/V853)"
        if args == ("sid",):
            return self.device_sid
        self.assertEqual(args[0], "spinor")
        offset = int(args[2], 0)
        if args[1] == "read":
            length = int(args[3], 0)
            self.io.append(("read", offset, length))
            path = Path(args[4])
            data = self.flash[offset:offset + length]
            if path.name == self.short_read:
                data = data[:-1]
            path.write_bytes(data)
        else:
            self.assertEqual(args[1], "write")
            self.assertTrue((self.output / "before.bin").is_file())
            data = Path(args[3]).read_bytes()
            self.io.append(("write", offset, len(data)))
            self.flash[offset:offset + len(data)] = data
            if self.corrupt and offset == self.corrupt[0]:
                self.flash[self.corrupt[1]] ^= 1
        return ""

    def device(self, short_read=None, corrupt=None):
        self.short_read = short_read
        self.corrupt = corrupt
        self.flash = bytearray(egon(0x9000).ljust(SIZE, b"\x5a"))
        self.flash[-1] = 42

    def rollback(self, backup):
        path = self.root / "original.bin"
        path.write_bytes(backup)
        return ["rollback", str(path), "--sha256", installer.sha(backup)]

    def test_dry_run_and_required_confirmations(self):
        for command in (self.install, self.rollback(egon(0x9000).ljust(SIZE, b"\xff"))):
            plan = self.invoke(command)
            self.assertFalse(plan["execute"])
            self.assertEqual(plan["writes"], [{"offset": FIT_OFFSET, "bytes": PERSIST - FIT_OFFSET},
                                              {"offset": 0, "bytes": FIT_OFFSET}])
            for flags in (["--execute"], self.write[:1] + self.write[2:], self.write[:2] + self.write[4:],
                          self.write[:4], self.write + ["--expected-sid", "short"], ["--exec"] + self.write[1:]):
                with self.subTest(flags=flags), patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit):
                    self.invoke(command + flags)
        self.run_xfel.assert_not_called()
        self.usb.core.find.assert_not_called()
        self.assertFalse(self.output.exists())

    def test_checks_export_before_hardware(self):
        for key, value in (("boot_chain", "legacy"), ("board", "UNKNOWN"), ("temporary_ram_runtime", True)):
            self.export(self.spl, self.fit)
            self.manifest[key] = value
            self.save_manifest()
            with self.subTest(key=key), self.assertRaises(ValueError):
                self.invoke(self.install + self.write)
        for name in (installer.NOR_SPL, "fitImage", "spl-fit.bin"):
            self.export(self.spl, self.fit)
            (self.root / name).write_bytes(b"changed")
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "SHA256"):
                self.invoke(self.install + self.write)
        self.export(self.spl[:-1] + b"x", self.fit)
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.invoke(self.install + self.write)
        self.export(self.spl, self.fit[:40])
        with self.assertRaisesRegex(ValueError, "FIT header"):
            self.invoke(self.install + self.write)
        for bad_fit in (
            struct.pack(">II", 0xD00DFEED, 512).ljust(512, b"\0") + b"external payload",
            make_fit(kernel_load=0x40008000),
            make_fit(rootfs_os=b"linux\0"),
            make_fit(crc_corrupt=True),
            make_fit(bad_offset=True),
        ):
            self.export(self.spl, bad_fit)
            with self.subTest(bad_fit=len(bad_fit)), self.assertRaises(ValueError):
                self.invoke(self.install + self.write)
        self.export(self.spl, self.fit.ljust(PERSIST - FIT_OFFSET + 1, b"\0"))
        with self.assertRaisesRegex(ValueError, "persist"):
            self.invoke(self.install + self.write)
        self.run_xfel.assert_not_called()

    def test_rollback_requires_full_checked_backup(self):
        original = egon(0x9000).ljust(SIZE, b"\xff")
        command = self.rollback(original)
        with self.assertRaisesRegex(ValueError, "SHA256"):
            self.invoke(command[:-1] + ["0" * 64] + self.write)
        with self.assertRaisesRegex(ValueError, "size"):
            self.invoke(self.rollback(original[:-1]) + self.write)
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.invoke(self.rollback(original[:100] + b"x" + original[101:]) + self.write)
        self.run_xfel.assert_not_called()

    def test_single_device_and_sid_required_before_backup(self):
        self.usb.core.find.return_value = [object(), object()]
        with self.assertRaisesRegex(RuntimeError, "exactly one"):
            self.invoke(self.install + self.write)
        self.run_xfel.assert_not_called()
        self.usb.core.find.return_value = [object()]
        self.device_sid = "b" * 32
        with self.assertRaisesRegex(ValueError, "SID differs"):
            self.invoke(self.install + self.write)
        self.assertFalse(self.output.exists())
        self.assertEqual(self.io, [])

    def test_identical_spl_only_writes_payload(self):
        self.device()
        self.flash[:FIT_OFFSET] = self.spl.ljust(FIT_OFFSET, b"\xff")
        plan = self.invoke(self.install + self.write)
        self.assertTrue(plan["readback_verified"])
        self.assertEqual(plan["writes"], [{"offset": FIT_OFFSET, "bytes": PERSIST - FIT_OFFSET}])
        self.assertEqual(self.io, [("read", 0, SIZE), ("write", FIT_OFFSET, PERSIST - FIT_OFFSET),
                                   ("read", FIT_OFFSET, PERSIST - FIT_OFFSET), ("read", 0, SIZE)])

    def test_install_then_rollback_preserves_current_persist(self):
        self.device()
        original = bytes(self.flash)
        plan = self.invoke(self.install + self.write)
        self.assertTrue(plan["readback_verified"])
        self.assertEqual(plan["before_sha256"], installer.sha(original))
        self.assertEqual((self.output / "before.bin").read_bytes(), original)
        self.assertEqual(self.output.stat().st_mode & 0o777, 0o700)
        self.assertEqual(self.io, [("read", 0, SIZE), ("write", FIT_OFFSET, PERSIST - FIT_OFFSET),
                                   ("read", FIT_OFFSET, PERSIST - FIT_OFFSET), ("write", 0, FIT_OFFSET),
                                   ("read", 0, SIZE)])
        expected = self.spl.ljust(FIT_OFFSET, b"\xff") + self.fit.ljust(PERSIST - FIT_OFFSET, b"\xff")
        self.assertEqual(self.flash, expected + original[PERSIST:])
        self.assertEqual(json.loads((self.output / "installation.json").read_text()), plan)
        self.assertFalse((self.output / "installation.json.tmp").exists())
        self.flash[4] ^= 1  # Rollback must also recover a torn SPL.
        self.flash[PERSIST] ^= 1
        self.flash[-1] ^= 1
        current = bytes(self.flash)
        command = ["rollback", str(self.output / "before.bin"), "--sha256", plan["before_sha256"]]
        self.output = self.root / "rollback"
        result = self.invoke(command + self.write[:-1] + [str(self.output)])
        self.assertTrue(result["readback_verified"])
        self.assertEqual((self.output / "before.bin").read_bytes(), current)
        self.assertEqual(self.flash, original[:PERSIST] + current[PERSIST:])

    def test_install_refuses_unusable_live_backup(self):
        self.device()
        self.flash[100] ^= 1
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.invoke(self.install + self.write)
        self.assertEqual(self.io, [("read", 0, SIZE)])

    def test_short_backup_or_failed_payload_verification_stops_before_boot_write(self):
        self.device(short_read="before.bin")
        with self.assertRaisesRegex(ValueError, "before.bin"):
            self.invoke(self.install + self.write)
        self.assertEqual(self.io, [("read", 0, SIZE)])
        self.output = self.root / "retry"
        self.device(corrupt=(FIT_OFFSET, PERSIST - 1))
        with self.assertRaisesRegex(ValueError, "Payload readback"):
            self.invoke(self.install + self.write[:-1] + [str(self.output)])
        self.assertEqual([op for op in self.io if op[0] == "write"], [("write", FIT_OFFSET, PERSIST - FIT_OFFSET)])
        self.assertFalse(json.loads((self.output / "installation.json").read_text())["readback_verified"])

    def test_full_readback_covers_boot_payload_and_live_persist(self):
        for offset, message in ((0, "differs"), (FIT_OFFSET, "differs"), (PERSIST, "persist"), (SIZE - 1, "persist")):
            self.output = self.root / str(offset)
            self.device(corrupt=(0, offset))
            with self.subTest(offset=offset), self.assertRaisesRegex(ValueError, message):
                self.invoke(self.install + self.write[:-1] + [str(self.output)])
            self.assertFalse(json.loads((self.output / "installation.json").read_text())["readback_verified"])


if __name__ == "__main__":
    unittest.main()
