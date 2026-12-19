"""Inspect a real Yocto EROFS export without booting it or accessing devices."""

import argparse
from collections import deque
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import stat
import struct
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
RUNTIME = ROOT / "yocto/meta-p2l/recipes-bsp/p2l-runtime/files"
COMMANDS = ("sh", "busybox", "adbd", "dbus-daemon", "dbus-uuidgen", "hostapd",
            "dropbear", "dropbearkey", "udhcpd", "usb-manager", "p2l-app", "p2l-device", "p2l-log-run", "p2l-system-web", "modprobe", "mount",
            "umount", "mountpoint", "devmem", "setsid", "ip", "iw", "usleep", "bluetoothctl")


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def fdt_properties(blob, node_path):
    """Read raw cells; dtc's DTS output may render address bytes as strings."""
    position, strings = struct.unpack_from(">II", blob, 8)
    stack = []
    properties = {}
    while True:
        token = struct.unpack_from(">I", blob, position)[0]
        position += 4
        if token == 1:  # FDT_BEGIN_NODE
            end = blob.index(b"\0", position)
            stack.append(blob[position:end].decode())
            position = (end + 4) & ~3
        elif token == 2:  # FDT_END_NODE
            stack.pop()
        elif token == 3:  # FDT_PROP
            size, name_offset = struct.unpack_from(">II", blob, position)
            position += 8
            name_start = strings + name_offset
            name = blob[name_start:blob.index(b"\0", name_start)].decode()
            if "/".join(stack) == node_path:
                properties[name] = blob[position:position + size]
            position = (position + size + 3) & ~3
        elif token == 4:  # FDT_NOP
            continue
        elif token == 9:  # FDT_END
            return properties
        else:
            raise ValueError(f"Unexpected FDT token {token} at {position - 4}")


class BuiltImageTests(unittest.TestCase):
    root = None
    artifacts = None
    dtc = None
    report = {}

    @classmethod
    def setUpClass(cls):
        if cls.root is None:
            raise unittest.SkipTest("Run this file with --artifacts, --erofs-tool and --dtc")
        cls.manifest = json.loads((cls.artifacts / "p2l-base-manifest.json").read_text())

    def target(self, name):
        """Resolve absolute target symlinks inside the extracted filesystem."""
        pending = deque(PurePosixPath(name).parts)
        resolved = []
        links = 0
        while pending:
            part = pending.popleft()
            if part in ("/", "."):
                continue
            if part == "..":
                if resolved:
                    resolved.pop()
                continue
            path = self.root.joinpath(*resolved, part)
            if path.is_symlink():
                links += 1
                if links > 40:
                    raise ValueError(f"Target symlink loop: {name}")
                target = PurePosixPath(os.readlink(path))
                if target.is_absolute():
                    resolved = []
                pending.extendleft(reversed(target.parts))
            else:
                resolved.append(part)
        return self.root.joinpath(*resolved)

    def commands(self):
        result = {}
        for name in COMMANDS:
            for directory in ("/usr/sbin", "/usr/bin", "/sbin", "/bin"):
                path = self.target(directory + "/" + name)
                if path.is_file() and path.stat().st_mode & 0o111:
                    result[name] = path
                    break
            else:
                self.fail(f"Missing executable startup command: {name}")
        result["bluetoothd"] = self.target("/usr/libexec/bluetooth/bluetoothd")
        self.assertTrue(result["bluetoothd"].is_file())
        self.assertTrue(result["bluetoothd"].stat().st_mode & 0o111)
        return result

    def test_01_ram_mountpoints_are_real_directories(self):
        for name in ("tmp", "run", "var"):
            with self.subTest(mountpoint=name):
                path = self.root / name
                self.assertFalse(path.is_symlink(), f"/{name} must be a real mountpoint")
                self.assertTrue(path.is_dir())
                if name == "tmp":
                    self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o1777)
        self.assertTrue((self.root / "persist").is_dir())
        self.assertEqual(list((self.root / "persist").iterdir()), [])
        self.report["ram_mountpoints"] = ["/tmp", "/run", "/var"]
        self.report["persist_directory_empty"] = True

    def test_02_packaged_runtime_matches_reviewed_sources(self):
        files = {"p2l-init": "/sbin/p2l-init", "usb.sh": "/usr/lib/p2l/usb.sh"}
        files.update({name: "/usr/sbin/" + name for name in
                      ("p2l-persist-init", "p2l-adb", "p2l-usb-console", "p2l-service")})
        chain = self.manifest["boot_chain"]
        self.assertEqual(chain, "spl")
        files["p2l-boot-ready-spl"] = "/usr/sbin/p2l-boot-ready"
        self.assertTrue(self.target("/usr/sbin/p2l-reboot-fel").is_file())
        self.assertFalse(self.target("/sbin/u5a-init").exists())
        self.report["boot_chain"] = chain
        for source, target in files.items():
            with self.subTest(file=source):
                self.assertEqual(self.target(target).read_bytes(), (RUNTIME / source).read_bytes())
        def active_entries(path):
            return [line.strip() for line in path.read_text().splitlines()
                    if line.strip() and not line.lstrip().startswith("#")]
        self.assertEqual(active_entries(self.root / "etc/inittab"),
                         active_entries(ROOT / "yocto/meta-p2l/recipes-core/busybox/files/inittab"))
        self.assertEqual(self.target("/usr/libexec/p2l/radio-start").read_bytes(),
                         (ROOT / "yocto/boards/ly2872/radio-start").read_bytes())
        self.assertFalse(list((self.root / "etc/dropbear").glob("*_host_key")))
        self.assertFalse((self.root / "usr/sbin/p2l-field-log").exists())
        self.report["runtime_sources_match"] = True
        self.report["pregenerated_ssh_host_keys"] = False

    def test_03_real_arm_daemons_and_dynamic_dependency_closure(self):
        commands = self.commands()
        if self.manifest["boot_chain"] == "spl":
            commands["p2l-reboot-fel"] = self.target("/usr/sbin/p2l-reboot-fel")
            self.assertTrue(commands["p2l-reboot-fel"].stat().st_mode & 0o111)
        queue = list(commands.values())
        checked = {}
        while queue:
            path = queue.pop()
            if path in checked:
                continue
            self.assertEqual(path.read_bytes()[:4], b"\x7fELF", str(path))
            text = subprocess.check_output(["readelf", "-W", "-h", "-l", "-d", str(path)], text=True)
            self.assertRegex(text, r"Class:\s+ELF32")
            self.assertRegex(text, r"Machine:\s+ARM\b")
            self.assertIn("hard-float ABI", text)
            interpreter = re.search(r"Requesting program interpreter: ([^\]]+)", text)
            if interpreter:
                self.assertTrue(self.target(interpreter[1]).is_file(), interpreter[1])
            dependencies = re.findall(r"Shared library: \[([^\]]+)\]", text)
            for library in dependencies:
                candidates = [self.target(directory + "/" + library)
                              for directory in ("/lib", "/usr/local/lib", "/usr/lib")]
                available = [candidate for candidate in candidates if candidate.is_file()]
                self.assertTrue(available, f"{path}: missing {library}")
                queue.append(available[0])
            checked[path] = dependencies
        self.report["commands"] = {name: {"path": "/" + str(path.relative_to(self.root)),
                                           "sha256": sha256(path)} for name, path in commands.items()}
        self.report["arm_hard_float_elf_dependency_closure"] = {
            "/" + str(path.relative_to(self.root)): dependencies for path, dependencies in checked.items()}

    def test_04_native_firmware_and_matching_kernel_modules(self):
        for name in ("regulatory.db", "regulatory.db.p7s"):
            path = self.target("/lib/firmware/" + name)
            self.assertGreater(path.stat().st_size, 0, str(path))
        expected = {
            "rtl8723fs_fw.bin": (46156, "69e8fb60844099be0bd1c65047f18b920db089423d0bae1281cd0312c6b01667"),
            "rtl8723fs_config.bin": (33, "efa8915db59c5bc30aaa23e1f264656bbf425fcaf091db0954c27752a1d8f7a0"),
        }
        firmware = {}
        for name, (size, digest) in expected.items():
            path = self.target("/lib/firmware/rtl_bt/" + name)
            self.assertEqual(path.stat().st_size, size)
            self.assertEqual(sha256(path), digest)
            firmware[name] = {"bytes": size, "sha256": digest}
        release = self.manifest["kernel_release"]
        directory = self.target("/lib/modules/" + release)
        modules = list(directory.rglob("*.ko"))
        self.assertTrue({"crc-ccitt.ko", "btrtl.ko", "hci_uart.ko", "8733bs.ko"}
                        <= {path.name for path in modules})
        depmod = (directory / "modules.dep").read_text()
        inventory = {}
        for path in modules:
            relative = str(path.relative_to(directory))
            self.assertIn(relative + ":", depmod)
            vermagic = subprocess.check_output(["modinfo", "-F", "vermagic", str(path)], text=True).strip()
            self.assertEqual(vermagic.split()[0], release)
            inventory[relative] = {"bytes": path.stat().st_size, "sha256": sha256(path), "vermagic": vermagic}
        self.report["firmware"] = firmware
        self.report["kernel_modules"] = inventory

    def test_05_export_hashes_package_inventory_and_exact_dtb_window(self):
        for name, entry in self.manifest["images"].items():
            path = self.artifacts / name
            self.assertEqual(path.stat().st_size, entry["bytes"])
            self.assertLessEqual(path.stat().st_size, entry["capacity"])
            self.assertEqual(sha256(path), entry["sha256"])
        inventory = self.artifacts / "packages.manifest"
        self.assertEqual(sha256(inventory), self.manifest["package_manifest"]["sha256"])
        packages = {line.split()[0] for line in inventory.read_text().splitlines()}
        self.assertTrue({"dbus-1", "bluez5", "hostapd", "iw", "wireless-regdb-static", "busybox-udhcpd", "dropbear",
                         "android-tools-adbd", "p2l-runtime", "firmware-rtl8733bs", "p2l-usb-manager", "p2l-app", "p2l-device", "p2l-log-run", "p2l-system-web"} <= packages)
        self.assertFalse({"catplay", "lycarplay"} & packages)
        self.assertEqual(self.target("/etc/p2l/business").is_file(), "catplay-p2l" in packages)
        if "catplay-p2l" in packages:
            self.assertTrue(self.target("/usr/bin/catplay_c2a").is_file())
            installed = json.loads(self.target("/usr/share/p2l/application-source.json").read_text())
            self.assertEqual(installed, self.manifest["business_application"]["source_snapshot"])
        else:
            self.assertIsNone(self.manifest["business_application"])
        dtb = self.artifacts / "board.dtb"
        subprocess.run([str(self.dtc), "-q", "-I", "dtb", "-O", "dts", str(dtb)],
                       stdout=subprocess.DEVNULL, check=True)
        chosen = fdt_properties(dtb.read_bytes(), "/chosen")
        restart = fdt_properties(dtb.read_bytes(), "/soc/watchdog@20500a0")
        self.assertEqual(restart["status"], b"okay\0")
        self.assertIn(b"allwinner,sun20i-d1-wdt\0", restart["compatible"])
        config = (self.artifacts / "kernel.config").read_text().splitlines()
        self.assertIn("CONFIG_SUNXI_WATCHDOG=y", config)
        for option in ("OF_RESERVED_MEM", "PSTORE", "PSTORE_RAM", "PSTORE_CONSOLE"):
            self.assertIn(f"CONFIG_{option}=y", config)
        ram = fdt_properties(dtb.read_bytes(), "/reserved-memory/ramoops@43f80000")
        self.assertEqual(ram["compatible"], b"ramoops\0")
        self.assertNotIn("no-map", ram)
        addr, size = struct.unpack(">II", ram["reg"])
        self.assertEqual((addr, size), (0x43f80000, 128 * 1024))
        self.assertLessEqual(addr + size, 0x43ffc000)  # Loader translation table.
        self.assertEqual(int.from_bytes(ram["record-size"], "big"), 32 * 1024)
        self.assertEqual(int.from_bytes(ram["console-size"], "big"), 64 * 1024)
        self.assertEqual(int.from_bytes(ram["max-reason"], "big"), 4)
        self.report["ramoops"] = {"address": hex(addr), "bytes": size}
        # The measured LY2872 factory DT assigns BT reset to PE7, high to run.
        bt = fdt_properties(dtb.read_bytes(), "/soc/serial@2500800/bluetooth")
        gpio = struct.unpack(">IIII", bt["enable-gpios"])
        self.assertEqual(gpio[1:], (4, 7, 0))
        pio = fdt_properties(dtb.read_bytes(), "/soc/pinctrl@2000000")
        self.assertEqual(gpio[0], int.from_bytes(pio["phandle"], "big"))
        start = int.from_bytes(chosen["linux,initrd-start"], "big")
        end = int.from_bytes(chosen["linux,initrd-end"], "big")
        self.assertEqual(start, 0x43400000)
        self.assertEqual(end - start, (self.artifacts / "rootfs.erofs").stat().st_size)
        self.assertLessEqual(end, addr)
        self.assertEqual(self.manifest["boot"]["fit_capacity"], 0xE80000)
        self.assertLessEqual(self.manifest["boot"]["fit_bytes"], self.manifest["boot"]["fit_capacity"])
        self.assertIn("root=/dev/initrd rootfstype=erofs ro init=/sbin/p2l-init",
                      chosen["bootargs"].rstrip(b"\0").decode())
        self.report["package_count"] = len(packages)
        self.report["initrd_window"] = {"start": hex(start), "end": hex(end)}
        self.report["images"] = self.manifest["images"]

    def test_06_reboot_mode_matches_boot_chain(self):
        dtb = (self.artifacts / "board.dtb").read_bytes()
        mode = fdt_properties(dtb, "/soc/rtc@7090000/reboot-mode")
        self.assertEqual(mode["status"], b"okay\0")
        self.assertEqual(mode["compatible"], b"syscon-reboot-mode\0")
        for name, value in (("offset", 0x108), ("mask", 0xffffffff),
                            ("mode-normal", 1), ("mode-usb", 0x5aa5a55a)):
            self.assertEqual(mode[name], struct.pack(">I", value), name)
        config = (self.artifacts / "kernel.config").read_text().splitlines()
        for option in ("MFD_SYSCON", "POWER_RESET", "REBOOT_MODE", "SYSCON_REBOOT_MODE"):
            self.assertIn(f"CONFIG_{option}=y", config)
        self.assertIn("# CONFIG_WATCHDOG_HANDLE_BOOT_ENABLED is not set", config)
        self.assertNotIn("CONFIG_WATCHDOG_HANDLE_BOOT_ENABLED=y", config)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--artifacts", type=Path, required=True)
    parser.add_argument("--erofs-tool", type=Path, required=True)
    parser.add_argument("--dtc", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    version = subprocess.check_output([str(args.erofs_tool), "--version"], text=True).strip()
    with tempfile.TemporaryDirectory(prefix="p2l-yocto-image-") as directory:
        root = Path(directory) / "rootfs"
        subprocess.run([str(args.erofs_tool), "--extract=" + str(root), "--no-preserve-owner",
                        "--preserve-perms", str(args.artifacts / "rootfs.erofs")], check=True)
        BuiltImageTests.root = root
        BuiltImageTests.artifacts = args.artifacts
        BuiltImageTests.dtc = args.dtc
        BuiltImageTests.report = {"erofs_tool": str(args.erofs_tool), "erofs_version": version,
                                  "erofs_integrity_and_all_file_decode": "passed", "device_accessed": False}
        result = unittest.TextTestRunner(verbosity=2).run(unittest.defaultTestLoader.loadTestsFromTestCase(BuiltImageTests))
        if not result.wasSuccessful():
            raise SystemExit(1)
        BuiltImageTests.report["tests_passed"] = result.testsRun
        args.report.write_text(json.dumps(BuiltImageTests.report, indent=2) + "\n")


if __name__ == "__main__":
    main()
