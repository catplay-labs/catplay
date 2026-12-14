"""Kernel/RTL command contracts and staging isolation; no real builds."""

import hashlib
import importlib.util
import io
import json
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("p2l_yocto_kernel", ROOT / "scripts/p2l-yocto-kernel.py")
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


def assert_rtl_command(test, command, kernel, output):
    test.assertEqual(command[:3], ("make", "-C", str(output / "rtl8733bs")))
    for option in ("ARCH=arm", "CONFIG_PLATFORM_I386_PC=n", "CONFIG_RTL8733BS=m", "CONFIG_BR_EXT=n",
                   "CONFIG_AP_MODE=y", "CONFIG_BT_COEXIST=y", "CONFIG_PROC_DEBUG=y", "CONFIG_P2P=y", "KSRC=" + str(kernel)):
        test.assertIn(option, command)
    for feature in ("RTW_DEBUG", "MP_INCLUDED", "POWER_SAVING", "LAYER2_ROAMING",
                    "RTW_MBO", "TDLS", "WIFI_MONITOR", "DFS_MASTER"):
        test.assertIn(f"CONFIG_{feature}=n", command)
    test.assertIn("USER_EXTRA_CFLAGS=-DCONFIG_LITTLE_ENDIAN -DCONFIG_IOCTL_CFG80211 "
                  "-DRTW_USE_CFG80211_STA_EVENT -DCONFIG_RTW_IOCTL_SET_COUNTRY -DCONFIG_CONCURRENT_MODE", command)
    # These have no Makefile switch; MBO and the platform/header dependencies control them.
    for feature in ("RTW_80211K", "RTW_80211R", "CONCURRENT_MODE"):
        test.assertFalse(any(arg.startswith(f"CONFIG_{feature}=") for arg in command))
    test.assertEqual(command[-1], "modules")


class PreparedKernelTests(unittest.TestCase):
    def test_module_mode_never_builds_or_installs_kernel_or_replaces_shared_stage(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "yocto").mkdir()
            archive = root / "rtl.tar.gz"
            archive.write_bytes(b"pinned-rtl")
            # The kernel source archive is deliberately unavailable in module-only mode.
            lock = {"external": [{"name": "linux", "path": "missing-linux.tar.xz"},
                                 {"name": "rtl8733bs", "path": archive.name,
                                  "sha256": hashlib.sha256(archive.read_bytes()).hexdigest()}]}
            (root / "yocto/p2l-sources.lock.json").write_text(json.dumps(lock))
            kernel = root / "prepared"
            (kernel / "include/config").mkdir(parents=True)
            (kernel / "include/config/kernel.release").write_text("7.2.7-v851s-p5\n")
            shared_stage = root / "build/yocto-stage/ly2872/modules/keep"
            shared_stage.mkdir(parents=True)
            (shared_stage / "sentinel").write_text("current delivery")
            output = root / "candidate"

            def source_tree(archive_path, destination, patches):
                self.assertEqual(archive_path, archive)
                destination.mkdir(parents=True)
                (destination / "8733bs.ko").write_bytes(b"new-ko")

            argv = ["kernel", "--prepared-kernel", str(kernel), "--output", str(output),
                    "--cross-compile", "arm-test-", "--jobs", "3"]
            with patch.object(MODULE, "ROOT", root), patch.object(MODULE, "source_tree", side_effect=source_tree), \
                 patch.object(MODULE, "run") as run, patch.object(sys, "argv", argv):
                MODULE.main()
            calls = [tuple(map(str, call.args)) for call in run.call_args_list]
            self.assertEqual(len(calls), 2)
            assert_rtl_command(self, calls[0], kernel, output)
            self.assertIn("KVER=7.2.7-v851s-p5", calls[0])
            self.assertIn("CROSS_COMPILE=arm-test-", calls[0])
            self.assertIn("-j3", calls[0])
            self.assertEqual(calls[1], ("arm-test-strip", "--strip-unneeded",
                                       str(output / "install/lib/modules/7.2.7-v851s-p5/updates/8733bs.ko")))
            self.assertEqual((shared_stage / "sentinel").read_text(), "current delivery")
            self.assertEqual((output / "stage/modules/7.2.7-v851s-p5/updates/8733bs.ko").read_bytes(), b"new-ko")

    def test_prepared_kernel_requires_separate_explicit_output(self):
        with patch.object(sys, "argv", ["kernel", "--prepared-kernel", "/prepared"]):
            with self.assertRaises(SystemExit) as error:
                MODULE.main()
            self.assertEqual(error.exception.code, 2)

    def test_prepared_kernel_cannot_select_an_external_stage(self):
        argv = ["kernel", "--prepared-kernel", "/prepared", "--output", "/candidate", "--stage", "/shared"]
        with patch.object(sys, "argv", argv), patch.object(MODULE, "source_tree") as source_tree:
            with self.assertRaises(SystemExit) as error:
                MODULE.main()
            self.assertEqual(error.exception.code, 2)
            source_tree.assert_not_called()


class FullKernelTests(unittest.TestCase):
    def test_full_build_uses_explicit_stage_and_strips_before_staging(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "yocto").mkdir()
            (root / "kernel").mkdir()
            (root / "kernel/linux-7.2.7-v851s.config").write_text("CONFIG_THUMB2_KERNEL=y\n")
            (root / "kernel/p2l-usb.fragment").write_text("CONFIG_USB=y\n")
            (root / "kernel/ly2872-led.fragment").write_text("CONFIG_SPI_LY2872_LED=y\n")
            external = []
            for name in ("linux", "rtl8733bs"):
                archive = root / f"{name}.tar.gz"
                archive.write_bytes(name.encode())
                external.append({"name": name, "path": archive.name,
                                 "sha256": hashlib.sha256(archive.read_bytes()).hexdigest()})
            (root / "yocto/p2l-sources.lock.json").write_text(json.dumps({"external": external}))
            output = root / "candidate"
            kernel = output / "linux"
            stage = root / "candidate-stage"
            shared = root / "build/yocto-stage/ly2872/modules/keep"
            shared.mkdir(parents=True)
            (shared / "sentinel").write_text("baseline")
            release = "7.2.7-v851s-p5"
            installed = output / "install/lib/modules" / release

            def source_tree(archive, destination, patches, sources=()):
                destination.mkdir(parents=True)
                if destination == kernel:
                    (kernel / "include/config").mkdir(parents=True)
                    (kernel / "include/config/kernel.release").write_text(release + "\n")
                else:
                    (destination / "8733bs.ko").write_bytes(b"unstripped")

            def run(*args, cwd=None):
                if "modules_install" in args:
                    (installed / "kernel").mkdir(parents=True)
                    (installed / "kernel/builtin.ko").write_bytes(b"kernel-module")
                    (installed / "build").symlink_to(kernel)
                    (installed / "source").symlink_to(kernel)
                elif args[0] == "arm-test-strip":
                    Path(args[2]).write_bytes(b"stripped")

            argv = ["kernel", "--output", str(output), "--stage", str(stage),
                    "--cross-compile", "arm-test-", "--jobs", "4"]
            with patch.object(MODULE, "ROOT", root), patch.object(MODULE, "source_tree", side_effect=source_tree), \
                 patch.object(MODULE, "run", side_effect=run) as runner, patch.object(sys, "argv", argv):
                MODULE.main()
            calls = [tuple(map(str, call.args)) for call in runner.call_args_list]
            make = ("make", "-C", str(kernel), "ARCH=arm", "CROSS_COMPILE=arm-test-")
            self.assertIn(str(root / "kernel/ly2872-led.fragment"), calls[0])
            self.assertEqual(calls[1], (*make, "olddefconfig"))
            self.assertEqual(calls[2], (*make, "-j4", "zImage", "modules"))
            self.assertEqual(calls[3], (*make, "modules_install", f"INSTALL_MOD_PATH={output / 'install'}",
                                       "INSTALL_MOD_STRIP=1"))
            assert_rtl_command(self, calls[4], kernel, output)
            self.assertEqual(calls[5], ("arm-test-strip", "--strip-unneeded", str(installed / "updates/8733bs.ko")))
            self.assertEqual(calls[6], ("depmod", "-b", str(output / "install"), release))
            self.assertEqual((stage / "modules" / release / "updates/8733bs.ko").read_bytes(), b"stripped")
            self.assertEqual((stage / "modules" / release / "kernel/builtin.ko").read_bytes(), b"kernel-module")
            self.assertFalse((stage / "modules" / release / "build").is_symlink())
            self.assertFalse((stage / "modules" / release / "source").is_symlink())
            self.assertEqual((shared / "sentinel").read_text(), "baseline")


class LedSourceTests(unittest.TestCase):
    def test_build_patch_and_encoder_inputs_are_staged_and_fingerprinted(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sources = []
            for original in sorted((ROOT / "kernel/ly2872-led").glob("*.[ch]")):
                source = root / original.name
                source.write_bytes(original.read_bytes())
                sources.append(source)
            build_patch = root / "led.patch"
            build_patch.write_bytes((ROOT / "kernel/patches-p2l-led/0001-spi-add-LY2872-board-status-LED.patch").read_bytes())
            archive = root / "linux.tar"
            files = {
                "drivers/spi/Makefile": "# SPDX-License-Identifier: GPL-2.0\n#\n# Makefile for kernel SPI drivers.\n#\n\nccflags-$(CONFIG_SPI_DEBUG) := -DDEBUG\n\n",
                "drivers/spi/Kconfig": "# SPDX-License-Identifier: GPL-2.0-only\n#\n# SPI driver configuration\n",
            }
            with tarfile.open(archive, "w") as tar:
                for name, contents in files.items():
                    data = contents.encode()
                    entry = tarfile.TarInfo("linux/" + name)
                    entry.size = len(data)
                    tar.addfile(entry, io.BytesIO(data))
            destination = root / "output"
            with patch.object(MODULE, "ROOT", root):
                MODULE.source_tree(archive, destination, [build_patch], sources=sources)
                MODULE.source_tree(archive, destination, [build_patch], sources=sources)
                self.assertIn("CONFIG_SPI_LY2872_LED", (destination / "drivers/spi/Makefile").read_text())
                self.assertIn("config SPI_LY2872_LED", (destination / "drivers/spi/Kconfig").read_text())
                for source in sources:
                    self.assertEqual((destination / "drivers/spi" / source.name).read_bytes(), source.read_bytes())
                marker = json.loads((destination / ".p2l-patched-source.json").read_text())
                self.assertEqual(set(marker), {archive.name, build_patch.name, *(source.name for source in sources)})
                sources[0].write_text(sources[0].read_text() + "\n")
                with self.assertRaisesRegex(ValueError, "Source inputs changed"):
                    MODULE.source_tree(archive, destination, [build_patch], sources=sources)


if __name__ == "__main__":
    unittest.main()
