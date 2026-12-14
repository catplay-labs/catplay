"""FEL staging checks without a connected device."""

import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import struct
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


ddr = load("p2l-fel-prepare")
ram = load("p2l-ram-boot")
sram = load("p2l-decode-sram-log")


class RamTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="p2l-ram-test-")
        self.root = Path(self.temp.name)

    def tearDown(self):
        self.temp.cleanup()

    def factory(self):
        data = bytearray(0x1000000)
        data[4:12] = b"eGON.BT0"
        struct.pack_into("<I", data, 16, 0x9000)
        parameters = [528, 2, 0x7B7BF9, 0, 0xD2, 64 << 16] + [0] * 26
        struct.pack_into("<32I", data, 0x38, *parameters)
        struct.pack_into("<I", data, 12, 0x5F0A6C39)
        checksum = sum(struct.unpack("<9216I", data[:0x9000])) & 0xFFFFFFFF
        struct.pack_into("<I", data, 12, checksum)
        path = self.root / "factory.bin"
        path.write_bytes(data)
        return path, hashlib.sha256(data).hexdigest()

    def test_ddr_uses_exact_saved_parameters_and_rejects_corrupt_boot0(self):
        factory, sha = self.factory()
        source = self.root / "chip.c"
        source.write_text("static const uint8_t ddr_payload[] = {\n" + ", ".join(["0x00"] * 256) + "\n};\n")
        output = self.root / "ddr.bin"
        with patch.object(ddr, "XFEL_CHIP_SHA256", hashlib.sha256(source.read_bytes()).hexdigest()):
            ddr.prepare(factory, sha, source, output)
            self.assertEqual(output.read_bytes()[0x38:0xB8], factory.read_bytes()[0x38:0xB8])
            damaged = bytearray(factory.read_bytes())
            damaged[0x200] ^= 1
            factory.write_bytes(damaged)
            with self.assertRaisesRegex(ValueError, "Boot0 checksum"):
                ddr.prepare(factory, hashlib.sha256(damaged).hexdigest(), source, output)

    def test_ddr_rejects_unpinned_payload_source(self):
        factory, sha = self.factory()
        source = self.root / "chip.c"
        source.write_text("modified source")
        with self.assertRaisesRegex(ValueError, "unmodified xfel"):
            ddr.prepare(factory, sha, source, self.root / "ddr.bin")

    def test_wrong_fel_sid_stops_before_any_image_upload(self):
        with patch.object(ram, "run", side_effect=["AWUSBFEX ID=0x00188600(V851/V853)", "2" * 32]) as command:
            with patch.object(ram, "upload") as upload:
                with self.assertRaisesRegex(ValueError, "differs from the selected box"):
                    ram.execute({"uploads": []}, "xfel", "1" * 32, self.root)
                upload.assert_not_called()
                self.assertEqual([call.args[1] for call in command.call_args_list], ["version", "sid"])

    def test_sram_log_decodes_wrapped_console_and_rejects_uninitialized_page(self):
        page = bytearray(4096)
        with self.assertRaisesRegex(ValueError, "not initialized"):
            sram.decode(page)
        struct.pack_into("<4I", page, 0, 0x4C325053, 3, 4083, 1)
        page[16:19] = b"end"
        page[19:] = b"x" * 4077
        self.assertEqual(sram.decode(page), "x" * 4077 + "end")

    @unittest.skipUnless(shutil.which("dtc") and shutil.which("fdtput"), "dtc/fdtput required")
    def test_ram_plan_disables_spi_without_modifying_built_dtb(self):
        images = self.root / "images"
        images.mkdir()
        erofs = bytearray(4096)
        struct.pack_into("<I", erofs, 1024, 0xE0F5E1E2)
        (images / "rootfs.erofs").write_bytes(erofs)
        (images / "zImage").write_bytes(b"kernel fixture")
        import re
        import subprocess
        flat = subprocess.check_output(["dtc", "-q", "-I", "dts", "-O", "dts", str(ROOT / "kernel/dts/board-ly2872-p2l.dts")], text=True)
        end = 0x43400000 + (images / "rootfs.erofs").stat().st_size
        flat = re.sub(r"linux,initrd-end\s*=\s*<0x[0-9a-fA-F]+>;", f"linux,initrd-end = <0x{end:x}>;", flat)
        source = images / "board.dts"
        source.write_text(flat)
        subprocess.run(["dtc", "-q", "-I", "dts", "-O", "dtb", "-o", str(images / "board.dtb"), str(source)], check=True)
        manifest = {"images": {name: {"bytes": (images / name).stat().st_size, "sha256": ram.digest(images / name)} for name in ("zImage", "board.dtb", "rootfs.erofs")}}
        (images / "p2l-base-manifest.json").write_text(json.dumps(manifest))
        original = (images / "board.dtb").read_bytes()
        loader = self.root / "probe.img"
        head = bytearray(0x4000)
        struct.pack_into("<I", head, 0, 0xEA00018E)
        head[4:12] = b"uboot\0\0\0"
        loader.write_bytes(head)
        initializer = self.root / "ddr.bin"
        initializer.write_bytes(b"DDR payload fixture")
        initializer.with_suffix(".json").write_text(json.dumps({"factory_sha256": "1" * 64, "ddr_payload_sha256": ram.digest(initializer)}))
        plan = ram.prepare(images, loader, ram.digest(loader), initializer, "1" * 64, self.root / "ram", shutil.which("fdtput"))
        dtb = Path(plan["uploads"][3]["path"])
        import subprocess
        status = subprocess.check_output(["fdtget", "-t", "s", str(dtb), "/soc/spi@4025000", "status"], text=True)
        self.assertEqual(status.strip(), "disabled")
        self.assertEqual((images / "board.dtb").read_bytes(), original)
        self.assertFalse(plan["flash_written"])
        diagnostic = ram.prepare(images, loader, ram.digest(loader), initializer, "1" * 64, self.root / "diagnostic", shutil.which("fdtput"), True)
        bootargs = subprocess.check_output(["fdtget", "-t", "s", diagnostic["uploads"][3]["path"], "/chosen", "bootargs"], text=True)
        self.assertIn("earlycon=p2lsram,mmio,0x3c000", bootargs)
        self.assertIn("keep_bootcon", bootargs)


if __name__ == "__main__":
    unittest.main()
