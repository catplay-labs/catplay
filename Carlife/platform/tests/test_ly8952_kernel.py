"""Offline LY8952 source integrity, ABI rejection and board isolation contracts."""

import hashlib
import importlib.util
from pathlib import Path
import tempfile
import struct
import json
import shutil
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("ly8952_kernel", ROOT / "scripts/p2l-ly8952-kernel.py")
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


class SourceBoundaryTests(unittest.TestCase):
    def test_archive_corruption_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive = Path(tmp) / "source.tar.gz"
            archive.write_bytes(b"original")
            expected = {"sha256": hashlib.sha256(b"original").hexdigest()}
            MODULE.verify_archive(archive, expected)
            archive.write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "checksum mismatch"):
                MODULE.verify_archive(archive, expected)

    def test_patch_scoping_does_not_import_usb_or_pcie(self):
        sdio = "diff --git a/src/SDIO/x b/src/SDIO/x\n--- a/src/SDIO/x\n+++ b/src/SDIO/x\n@@ -1 +1 @@\n-old\n+new\n"
        usb = "diff --git a/src/USB/y b/src/USB/y\n-usb\n+changed\n"
        pcie = "diff --git a/src/PCIE/z b/src/PCIE/z\n-pcie\n+changed\n"
        self.assertEqual(MODULE.sdio_patch("upstream notice\n" + usb + sdio + pcie), sdio)
        self.assertEqual(MODULE.sdio_patch(usb), "")

    def test_native_linux_path_excludes_private_platform_and_false_bt_support(self):
        options = MODULE.aic_options()
        for value in ("CONFIG_AIC8800_BTLPM_SUPPORT=n", "CONFIG_SDIO_BT=n",
                      "CONFIG_PLATFORM_ALLWINNER=n", "CONFIG_USE_FW_REQUEST=y"):
            self.assertIn(value, options)
        self.assertFalse(any("btusb" in str(p) or "btrtl" in str(p) for p in MODULE.kernel_patches()))

    def test_dt_does_not_inherit_realtek_or_factory_partition_claims(self):
        dt = (ROOT / "kernel/dts/board-ly8952-offline.dts").read_text()
        self.assertIn("/delete-node/ bluetooth;", dt)
        self.assertIn("/delete-node/ partitions;", dt)
        self.assertIn("/delete-property/ linux,initrd-start;", dt)
        self.assertNotIn("realtek,", dt)
        self.assertNotIn("enable-gpios", dt)


class ControllerTests(unittest.TestCase):
    def test_compiled_controller_record_matches_factory_uart_and_coexistence(self):
        data = bytes(3 * 24) + struct.pack("<6I", 5, 2, 500000, 1, 0, 0x6f2f)
        self.assertEqual(MODULE.controller_record(data)["uart_baud"], 500000)

    def test_generic_one_point_five_megabaud_override_is_rejected(self):
        data = bytes(3 * 24) + struct.pack("<6I", 5, 2, 1500000, 1, 0, 0x6f2f)
        with self.assertRaisesRegex(ValueError, "Compiled D80 controller config"):
            MODULE.controller_record(data)

    def test_official_native_h4_patch_is_byte_for_byte_locked(self):
        directory = ROOT / "kernel/patches-linux-ly8952"
        receipt = json.loads((directory / "source.json").read_text())
        self.assertEqual(MODULE.digest(directory / "0001-official-aic8800-h4-serdev.patch"), receipt["sha256"])
        self.assertEqual(receipt["revision"], "bd33f3286a7bac6b2569d331441332ccf3201f54")
        dt = (ROOT / "kernel/dts/board-ly8952-offline.dts").read_text()
        self.assertIn("max-speed = <500000>", dt)


class ConsoleDeviceTreeTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which("dtc") and shutil.which("fdtget"), "dtc/fdtget required")
    def test_compiled_uart0_uses_factory_pins_and_115200_console(self):
        with tempfile.TemporaryDirectory() as tmp:
            dtb = Path(tmp) / "board.dtb"
            subprocess.run(["dtc", "-q", "-I", "dts", "-O", "dtb", "-i", str(ROOT / "kernel/dts"),
                            "-o", str(dtb), str(ROOT / "kernel/dts/board-ly8952-offline.dts")], check=True)

            def prop(node, name, kind="s"):
                return subprocess.check_output(["fdtget", "-t", kind, str(dtb), node, name], text=True).strip()

            uart = prop("/aliases", "serial0")
            self.assertEqual(uart, "/soc/serial@2500000")
            self.assertEqual(prop(uart, "status"), "okay")
            self.assertEqual(prop(uart, "pinctrl-names"), "default")
            pins = "/soc/pinctrl@2000000/uart0-pins"
            self.assertEqual(prop(uart, "pinctrl-0", "x"), prop(pins, "phandle", "x"))
            self.assertEqual(prop(pins, "pins"), "PH9 PH10")
            self.assertEqual(prop(pins, "function"), "uart0")
            self.assertEqual(prop(pins, "allwinner,pinmux", "x"), "5")
            self.assertEqual(prop(pins, "bias-pull-up"), "")
            self.assertIn("console=ttyS0,115200", prop("/chosen", "bootargs").split())
            self.assertEqual(prop("/chosen", "stdout-path"), "serial0:115200n8")
            for node in ("/soc/serial@2500800", "/soc/serial@2500800/bluetooth",
                         "/soc/mmc@4021000", "/soc/i2c@2502c00", "/soc/spi@4025000/flash@0"):
                with self.subTest(node=node):
                    self.assertEqual(prop(node, "status"), "disabled")


class AbiBoundaryTests(unittest.TestCase):
    def run_abi(self, imported, vermagic):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp)
            kernel = output / "linux"
            (kernel / "include/config").mkdir(parents=True)
            (kernel / "include/config/kernel.release").write_text("7.2.7-ly8952-offline1\n")
            (kernel / "Module.symvers").write_text("0x01 kernel_export vmlinux EXPORT_SYMBOL\n")
            driver = output / "aic8800" / MODULE.SDIO
            driver.mkdir(parents=True)
            (driver / "aic8800_bsp.ko").write_bytes(b"ELF")
            (driver / "Module.symvers").write_text("0x02 driver_export aic8800_bsp EXPORT_SYMBOL\n")

            class Runner:
                def __init__(self):
                    self.output = output

                def run(self, *args):
                    if args[0].endswith("nm"):
                        return "\n".join("         U " + name for name in imported)
                    if args[0] == "modinfo":
                        return "vermagic:       " + vermagic + "\n"
                    return ""

            return MODULE.abi_report(Runner(), kernel, [driver / "Module.symvers"], "arm-test-")

    def test_kernel_and_cross_module_exports_resolve(self):
        report = self.run_abi(["kernel_export", "driver_export"], "7.2.7-ly8952-offline1 preempt mod_unload ARMv7 thumb2")
        self.assertEqual(report[0]["unresolved"], [])

    def test_unresolved_import_fails_before_staging(self):
        with self.assertRaisesRegex(ValueError, "missing_export"):
            self.run_abi(["missing_export"], "7.2.7-ly8952-offline1")

    def test_wrong_kernel_release_fails_before_staging(self):
        with self.assertRaisesRegex(ValueError, "ABI mismatch"):
            self.run_abi(["kernel_export"], "7.2.7-v851s-p5")


if __name__ == "__main__":
    unittest.main()
