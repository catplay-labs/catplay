#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Linux-only isolated host tests; Python is not installed on the target image."""
import concurrent.futures
import json
from pathlib import Path
import shutil
import stat
import struct
import subprocess
import tempfile
import tomllib
import unittest

SOURCE = Path(__file__).resolve().parents[1] / "p2l_device.c"
# Synthetic words make byte order and leading zeroes visible.
SID = "00112233445566778899aabbccddeeff"
SID_BYTES = struct.pack("<4I", *(int(SID[i:i + 8], 16) for i in range(0, 32, 8)))


class DeviceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.work = Path(tempfile.mkdtemp(prefix="p2l-device-tests-"))
        cls.root = cls.work / "root"
        cls.binary = cls.work / "p2l-device"
        cls.ioctl_binary = cls.work / "p2l-device-ioctl"
        flags = ["-std=c11", "-Wall", "-Wextra", "-Werror", "-O2"]
        subprocess.run(["gcc", *flags, str(SOURCE), "-o", str(cls.work / "production")], check=True)
        subprocess.run(["gcc", *flags, f'-DP2L_ROOT="{cls.root}"',
                        "-DP2L_TEST_FACTORY_MAC", str(SOURCE), "-o", str(cls.binary)], check=True)
        subprocess.run(["gcc", *flags, f'-DP2L_ROOT="{cls.root}"',
                        str(SOURCE), "-o", str(cls.ioctl_binary)], check=True)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.work)

    def setUp(self):
        if self.root.exists():
            shutil.rmtree(self.root)
        for directory in ["run/p2l", "persist/p2l", "persist/system", "persist/bluetooth",
                          "persist/diagnostics", "usr/share/p2l", "usr/sbin",
                          "sys/bus/nvmem/devices/sunxi-sid0", "etc/p2l"]:
            (self.root / directory).mkdir(parents=True, exist_ok=True)
        self.put("sys/bus/nvmem/devices/sunxi-sid0/nvmem", SID_BYTES + b"private-tail-untouched")
        self.put("factory-mac", "00:E0:4C:12:AB:CD")
        self.put("usr/share/p2l/hostapd.conf.in", "interface=wlan0\nssid2=__P2L_SSID_HEX__\nwpa_passphrase=unchanged\n")
        self.put("usr/share/p2l/catplay.conf.in", '[bluetooth]\nname = __P2L_DEVICE_NAME_JSON__\n[wifi_network]\nssid = __P2L_DEVICE_NAME_JSON__\npassword = "unchanged"\n')
        self.put("run/p2l/persist-ready", "")
        self.put("etc/p2l/business", "")

    def put(self, path, content):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(content, bytes):
            target.write_bytes(content)
        else:
            target.write_text(content)
        return target

    def run_helper(self, *args, success=True, stdin=None):
        result = subprocess.run([str(self.binary), *args], input=stdin, capture_output=True, text=True, timeout=15)
        if success:
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stderr, "")
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("p2l-device:", result.stderr)
        return result

    def status(self, *args):
        return json.loads(self.run_helper(*(args or ("status",))).stdout)

    def boot(self):
        self.run_helper("early-init")
        self.run_helper("network-init")
        return self.status()

    def reboot(self):
        shutil.rmtree(self.root / "run/p2l")
        self.put("run/p2l/persist-ready", "")
        return self.boot()

    def set_password(self, password):
        result = self.run_helper("set-wifi-password", stdin=password)
        self.assertEqual(result.stdout, '{"ok":true}\n')

    def assert_password(self, expected):
        ap = (self.root / "run/p2l/hostapd.conf").read_text().splitlines()
        self.assertEqual([line for line in ap if line.startswith("wpa_passphrase=")],
                         ["wpa_passphrase=" + expected])
        app = tomllib.loads((self.root / "run/p2l/catplay.conf").read_text())
        self.assertEqual(app["wifi_network"]["password"], expected)

    def test_aic_random_default_keeps_one_ap_identity(self):
        self.put("factory-mac", "88:00:33:77:A7:20")
        self.assertEqual(self.boot()["current_name"], "LynxAir-EEFF")
        address = self.root / "run/p2l/test-wlan-address"
        self.assertEqual(address.read_text(), "02:BB:CC:DD:EE:FF")
        self.put("factory-mac", "88:00:33:77:DB:1B")
        self.assertEqual(self.reboot()["current_name"], "LynxAir-EEFF")
        self.assertEqual(address.read_text(), "02:BB:CC:DD:EE:FF")

    def test_sid_endian_and_no_wifi_or_persist_dependency(self):
        (self.root / "factory-mac").unlink()
        (self.root / "run/p2l/persist-ready").unlink()
        shutil.rmtree(self.root / "persist")
        self.assertEqual(self.run_helper("serial").stdout, "LynxAir-" + SID.upper() + "\n")
        self.assertEqual(self.run_helper("hostname").stdout, "lynxair-" + SID + "\n")
        identity = self.status("early-init")
        self.assertEqual(identity["device_id"], SID)
        self.assertIsNone(identity["factory_mac"])
        self.assertIsNone(identity["current_name"])
        self.assertIsNone(identity["pending_name"])
        self.assertEqual((self.root / "run/p2l/serial").read_text(), "LynxAir-" + SID.upper())

    def test_sid_rejects_invalid_short_missing_and_ambiguous(self):
        provider = "sys/bus/nvmem/devices/sunxi-sid0/nvmem"
        for data in [bytes(16), b"\xff" * 16, SID_BYTES[:15]]:
            self.put(provider, data)
            self.run_helper("serial", success=False)
        self.put(provider, SID_BYTES)
        self.put("sys/bus/nvmem/devices/sunxi-sid1/nvmem", SID_BYTES)
        self.assertIn("found 2", self.run_helper("serial", success=False).stderr)
        shutil.rmtree(self.root / "sys/bus/nvmem/devices")
        self.assertIn("found 0", self.run_helper("serial", success=False).stderr)

    def test_persistent_identity_and_permissions(self):
        self.run_helper("early-init")
        for file in ["persist/system/device-id", "persist/system/machine-id"]:
            self.assertEqual((self.root / file).read_text(), SID)
            self.assertEqual(stat.S_IMODE((self.root / file).stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE((self.root / "persist/system").stat().st_mode), 0o700)
        self.put("persist/system/device-id", "0" * 32)
        self.assertIn("disagrees", self.run_helper("early-init", success=False).stderr)

    def test_name_lifecycle_quotes_and_reboot(self):
        initial = self.boot()
        self.assertEqual(initial["current_name"], "LynxAir-ABCD")
        name = '  A"\\$# Z  '
        ap_before = (self.root / "run/p2l/hostapd.conf").read_bytes()
        app_before = (self.root / "run/p2l/catplay.conf").read_bytes()
        identity_before = initial["serial"]
        pending = self.status("set-name", name)
        self.assertEqual(pending["pending_name"], name)
        self.assertTrue(pending["name_requires_reboot"])
        self.assertEqual(pending["current_name"], initial["current_name"])
        self.assertEqual((self.root / "run/p2l/hostapd.conf").read_bytes(), ap_before)
        self.assertEqual((self.root / "run/p2l/catplay.conf").read_bytes(), app_before)
        self.assertEqual(self.status(), pending)
        self.run_helper("network-init")
        self.assertEqual(self.status(), pending)
        self.assertEqual((self.root / "run/p2l/hostapd.conf").read_bytes(), ap_before)
        self.assertEqual((self.root / "run/p2l/catplay.conf").read_bytes(), app_before)
        applied = self.reboot()
        self.assertEqual(applied["serial"], identity_before)
        self.assertEqual(applied["current_name"], name)
        self.assertIsNone(applied["pending_name"])
        self.assertFalse(applied["name_requires_reboot"])
        self.assertIn("ssid2=" + name.encode().hex().upper(), (self.root / "run/p2l/hostapd.conf").read_text())
        app = tomllib.loads((self.root / "run/p2l/catplay.conf").read_text())
        self.assertEqual(app["bluetooth"]["name"], name)
        self.assertEqual(app["wifi_network"]["ssid"], name)
        self.assertEqual(app["wifi_network"]["password"], "unchanged")
        self.assertEqual(self.status("set-name", name), applied)

    def test_name_saved_before_radio_ready_also_waits_for_next_boot(self):
        self.run_helper("early-init")
        pending=self.status("set-name","LynxAir-Later")
        self.assertIsNone(pending["current_name"])
        self.run_helper("network-init")
        self.assertEqual(self.status()["current_name"],"LynxAir-ABCD")
        self.assertEqual(self.status()["pending_name"],"LynxAir-Later")
        self.assertEqual(self.reboot()["current_name"], "LynxAir-Later")

    def test_password_stdin_limits_and_no_disclosure(self):
        initial = self.boot()
        saved = self.root / "persist/system/wifi-password"
        self.set_password("  test  ")
        self.assertEqual(saved.read_bytes(), b"  test  ")
        for invalid in ["", "1234567", " " * 8, "x" * 64, "redacted\n", "redacted\r", "redacted\t",
                        "redacted\0tail", "redacted\x01", "redacted\x7f", "redacted密码"]:
            result = self.run_helper("set-wifi-password", stdin=invalid, success=False)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("redacted", result.stderr)
            self.assertEqual(saved.read_bytes(), b"  test  ")
        result = self.run_helper("set-wifi-password", "invalid-argument", success=False)
        self.assertNotIn("invalid-argument", result.stdout + result.stderr)
        longest = '"\\' * 31 + '"'
        self.set_password(longest)
        self.assertEqual(self.status(), initial)
        self.assertEqual(self.reboot(), initial)
        self.assert_password(longest)
        for path in [saved, self.root / "run/p2l/boot-wifi-password",
                     self.root / "run/p2l/hostapd.conf", self.root / "run/p2l/catplay.conf"]:
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        (self.root / "run/p2l/persist-ready").unlink()
        result = self.run_helper("set-wifi-password", stdin="redacted", success=False)
        self.assertNotIn("redacted", result.stderr + result.stdout)
        self.assertEqual(saved.read_text(), longest)

    def test_password_snapshot_before_radio_and_across_network_restart(self):
        self.run_helper("early-init")
        password = '  redacted "#\\=~$__P2L_DEVICE_NAME_JSON____P2L_SSID_HEX__  '
        self.set_password(password)
        self.run_helper("network-init")
        self.assert_password("unchanged")
        name = 'password = "__P2L_SSID_HEX__\\'
        self.status("set-name", name)
        applied = self.reboot()
        self.assert_password(password)
        app = tomllib.loads((self.root / "run/p2l/catplay.conf").read_text())
        self.assertEqual(app["bluetooth"]["name"], name)
        self.assertEqual(app["wifi_network"]["ssid"], name)
        self.assertEqual(applied["current_name"], name)
        self.assertNotIn("redacted", (self.root / "run/p2l/device.json").read_text())
        self.set_password("nextboot")
        self.assert_password(password)
        self.run_helper("network-init")
        self.assert_password(password)
        self.assertEqual(self.status(), applied)
        self.assertEqual(self.reboot(), applied)
        self.assert_password("nextboot")

    def test_password_files_and_template_failures(self):
        saved = self.put("persist/system/wifi-password", "redacted\n")
        result = self.run_helper("early-init", success=False)
        self.assertNotIn("redacted", result.stderr + result.stdout)
        saved.write_text("redacted")
        self.boot()
        live = [self.root / "run/p2l" / name for name in ["hostapd.conf", "catplay.conf"]]
        before = [path.read_bytes() for path in live]
        self.put("run/p2l/boot-wifi-password", "replacement")
        for filename, key in [("hostapd.conf.in", "wpa_passphrase="), ("catplay.conf.in", "password = ")]:
            template = self.root / "usr/share/p2l" / filename
            original = template.read_text()
            for malformed in [original.replace(key, "#" + key), original + key + '"duplicate"\n']:
                template.write_text(malformed)
                result = self.run_helper("network-init", success=False)
                self.assertNotIn("replacement", result.stderr + result.stdout)
                self.assertFalse((self.root / "run/p2l/network-ready").exists())
                self.assertEqual([path.read_bytes() for path in live], before)
            template.write_text(original)
        self.put("run/p2l/boot-wifi-password", b"redacted\0tail")
        result = self.run_helper("network-init", success=False)
        self.assertNotIn("redacted", result.stderr + result.stdout)
        self.assertEqual([path.read_bytes() for path in live], before)

    def test_factory_reset_removes_interrupted_password_writes_only(self):
        temps = [self.put("persist/system/.wifi-password." + suffix, "interrupted")
                 for suffix in ("123.1", "7.42")]
        keep = [self.put("persist/system/" + name, "unrelated")
                for name in (".wifi-password.1.2.bak", ".wifi-password.x.3", ".other.123.1")]
        self.run_helper("request-factory-reset")
        self.reboot()
        for path in temps:
            self.assertFalse(path.exists())
        for path in keep:
            self.assertEqual(path.read_text(), "unrelated")

    def test_password_reset_scope(self):
        self.mock_app()
        self.set_password("custom password")
        self.boot()
        self.run_helper("reset-app")
        self.reboot()
        self.assert_password("custom password")
        self.run_helper("request-factory-reset")
        self.assert_password("custom password")
        self.reboot()
        self.assertFalse((self.root / "persist/system/wifi-password").exists())
        self.assertFalse((self.root / "run/p2l/boot-wifi-password").exists())
        self.assert_password("unchanged")

    def test_base_recovery_network_uses_factory_default_without_persist(self):
        (self.root / "etc/p2l/business").unlink()
        (self.root / "run/p2l/persist-ready").unlink()
        shutil.rmtree(self.root / "persist")
        self.run_helper("early-init")
        self.run_helper("network-init")
        self.assertEqual(self.status()["current_name"],"LynxAir-ABCD")
        self.assertTrue((self.root/"run/p2l/network-ready").exists())
        self.run_helper("set-name","Custom",success=False)

    def test_name_limits_and_external_file_validation(self):
        self.boot()
        for name in ["", " " * 8, "x" * 33, "hello\n", "hello\t", "中文", "a\x7f", "a\x01"]:
            self.run_helper("set-name", name, success=False)
        self.status("set-name", "x" * 32)
        self.assertEqual((self.root / "persist/system/device-name").read_text(), "x" * 32)
        self.put("persist/system/device-name", b"ok\x00bad")
        self.run_helper("status", success=False)

    def test_readiness_and_invalid_factory_mac(self):
        for mac in ["00:00:00:00:00:00", "FF:FF:FF:FF:FF:FF", "01:00:00:00:00:01",
                    "02:00:00:00:00:01", "00:E0:4C:00:GG:01", "00E04C123456"]:
            self.put("factory-mac", mac)
            self.put("run/p2l/network-ready", "old")
            self.run_helper("network-init", success=False)
            self.assertFalse((self.root / "run/p2l/network-ready").exists())
            self.assertTrue(self.run_helper("serial").stdout.startswith("LynxAir-"))
        (self.root / "run/p2l/persist-ready").unlink()
        self.put("run/p2l/network-ready", "stale")
        for command in [("set-name", "valid"), ("network-init",), ("request-factory-reset",), ("reset-app",)]:
            self.run_helper(*command, success=False)
        self.assertFalse((self.root / "run/p2l/network-ready").exists())
        self.put("run/p2l/network-ready", "stale")
        self.put("sys/bus/nvmem/devices/sunxi-sid0/nvmem", bytes(16))
        self.run_helper("network-init", success=False)
        self.assertFalse((self.root / "run/p2l/network-ready").exists())

    def test_template_validation_preserves_live_files(self):
        self.boot()
        before = {name: (self.root / "run/p2l" / name).read_bytes() for name in ["hostapd.conf", "catplay.conf", "current-name"]}
        self.status("set-name", "next boot")
        self.put("usr/share/p2l/catplay.conf.in", "name = __P2L_DEVICE_NAME_JSON__\n")
        self.run_helper("network-init", success=False)
        self.assertFalse((self.root / "run/p2l/network-ready").exists())
        for name, contents in before.items():
            self.assertEqual((self.root / "run/p2l" / name).read_bytes(), contents)
        self.put("usr/share/p2l/hostapd.conf.in", "ssid2=no-token\n")
        self.run_helper("network-init", success=False)
        self.assertEqual(list((self.root / "run/p2l").glob(".*")), [])

    def test_board_interface_validation_precedes_ioctl(self):
        for config in ["", "P2L_WIFI_IFACE=\n", "P2L_WIFI_IFACE=wlan0\nP2L_WIFI_IFACE=wlan1\n",
                       "P2L_WIFI_IFACE=../wlan0\n", "P2L_WIFI_IFACE='wlan0'\n",
                       "P2L_WIFI_IFACE=" + "x" * 16 + "\n"]:
            self.put("etc/p2l/board.conf", config)
            result = subprocess.run([str(self.ioctl_binary), "network-init"], capture_output=True, text=True, timeout=5)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("board.conf:", result.stderr)
            self.assertNotIn("ETHTOOL_GPERMADDR", result.stderr)

    def test_factory_reset_allowlist_and_no_symlink_traversal(self):
        self.boot()
        self.status("set-name", "Custom")
        protected = ["persist/system/device-id", "persist/system/machine-id", "persist/system/ssh_host_key",
                     "persist/system/auth/secret", "persist/factory/calibration", "persist/firmware", "persist/other"]
        for path in protected[2:]:
            self.put(path, "preserve")
        before = {path: (self.root / path).read_bytes() for path in protected}
        self.put("persist/p2l/nested/cache", "delete")
        self.put("persist/bluetooth/pair", "delete")
        self.put("persist/diagnostics/archive", "delete")
        (self.root / "persist/p2l/escape").symlink_to(self.root / "persist/system", target_is_directory=True)
        queued = json.loads(self.run_helper("request-factory-reset").stdout)
        self.assertTrue(queued["factory_reset_pending"])
        self.assertTrue((self.root / "persist/p2l/nested/cache").exists())
        self.run_helper("early-init")
        for path, content in before.items():
            self.assertEqual((self.root / path).read_bytes(), content)
        for directory in ["p2l", "bluetooth", "diagnostics"]:
            self.assertEqual(list((self.root / "persist" / directory).iterdir()), [])
        self.assertFalse((self.root / "persist/system/device-name").exists())
        self.assertFalse((self.root / "persist/system/factory-reset").exists())
        # A symlink at an allowlisted root is removed; its target remains intact.
        (self.root / "persist/bluetooth").rmdir()
        (self.root / "persist/bluetooth").symlink_to(self.root / "persist/system", target_is_directory=True)
        self.run_helper("request-factory-reset")
        self.run_helper("early-init")
        self.assertFalse((self.root / "persist/bluetooth").is_symlink())
        self.assertEqual((self.root / "persist/system/ssh_host_key").read_text(), "preserve")

    def test_failed_reset_keeps_marker(self):
        self.run_helper("early-init")
        self.put("persist/system/device-name", "name")
        # unlink(device-name) must fail on a directory, retaining the queued marker.
        (self.root / "persist/system/device-name").unlink()
        (self.root / "persist/system/device-name").mkdir()
        self.run_helper("request-factory-reset")
        self.run_helper("early-init", success=False)
        self.assertTrue((self.root / "persist/system/factory-reset").exists())

    def mock_app(self, reject_start=False, stop_polls=0, reject_stop=False):
        source = self.put("mock-app.c", r'''
#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(int argc, char **argv) {
    if (argc != 2) return 2;
    const char *root = ROOT;
    char path[1024]; snprintf(path, sizeof(path), "%s/app-calls", root);
    FILE *f = fopen(path, "a"); if (!f) { perror("mock app calls"); return 1; }
    fprintf(f, "%s\n", argv[1]); if (fclose(f)) { perror("mock app close"); return 1; }
    if (!strcmp(argv[1], "status")) {
        snprintf(path, sizeof(path), "%s/poll-count", root);
        int count = 0;
        f = fopen(path, "r");
        if (f) { if (fscanf(f, "%d", &count) != 1) return 3; if (fclose(f)) return 3; }
        f = fopen(path, "w"); if (!f) { perror("mock count"); return 1; }
        fprintf(f, "%d", count + 1); if (fclose(f)) return 3;
        printf("{\"ok\":true,\"pid\":%d}\n", count < STOP_POLLS ? 123 : 0);
    } else if (REJECT_STOP && !strcmp(argv[1], "stop")) puts("{\"ok\":false,\"pid\":123}");
    else if (REJECT_START && !strcmp(argv[1], "start")) puts("{\"ok\":false,\"pid\":0}");
    else puts("{\"ok\":true,\"pid\":123}");
    return 0;
}
''')
        subprocess.run(["gcc", "-std=c11", "-Wall", "-Wextra", "-Werror", f'-DROOT="{self.root}"',
                        f"-DREJECT_START={int(reject_start)}", f"-DSTOP_POLLS={stop_polls}",
                        f"-DREJECT_STOP={int(reject_stop)}", str(source), "-o", str(self.root / "usr/sbin/p2l-app")], check=True)

    def test_reset_app_only_removes_config_and_uses_direct_commands(self):
        self.mock_app()
        keep = ["persist/p2l/pairing", "persist/system/device-name", "persist/bluetooth/pairs", "persist/diagnostics/log"]
        for path in keep:
            self.put(path, "keep")
        self.put("persist/p2l/carlife.toml", "remove")
        result = json.loads(self.run_helper("reset-app").stdout)
        self.assertTrue(result["app_reset"])
        self.assertEqual((self.root / "app-calls").read_text(), "stop\nstatus\nstart\n")
        for path in keep:
            self.assertEqual((self.root / path).read_text(), "keep")
        self.assertFalse((self.root / "persist/p2l/carlife.toml").exists())
        self.run_helper("reset-app")  # ENOENT is an expected default state.
        self.mock_app(reject_start=True)
        self.assertIn("rejected action", self.run_helper("reset-app", success=False).stderr)

    def test_reset_app_waits_for_stopped_pid(self):
        self.mock_app(stop_polls=2)
        self.put("persist/p2l/carlife.toml", "config")
        self.run_helper("reset-app")
        self.assertEqual((self.root / "app-calls").read_text(), "stop\nstatus\nstatus\nstatus\nstart\n")
        self.assertFalse((self.root / "persist/p2l/carlife.toml").exists())

    def test_reset_app_failed_stop_preserves_config(self):
        self.mock_app(reject_stop=True)
        self.put("persist/p2l/carlife.toml", "config")
        self.run_helper("reset-app", success=False)
        self.assertEqual((self.root / "persist/p2l/carlife.toml").read_text(), "config")
        self.assertEqual((self.root / "app-calls").read_text(), "stop\n")

    def test_reset_app_absent_directory_and_symlink(self):
        self.mock_app()
        (self.root / "persist/p2l").rmdir()
        self.run_helper("reset-app")
        self.put("persist/system/carlife.toml", "protected")
        (self.root / "persist/p2l").symlink_to(self.root / "persist/system", target_is_directory=True)
        self.run_helper("reset-app", success=False)
        self.assertEqual((self.root / "persist/system/carlife.toml").read_text(), "protected")

    def test_reset_app_timeout_preserves_config(self):
        self.mock_app(stop_polls=10000)
        self.put("persist/p2l/carlife.toml", "config")
        self.assertIn("within 10 seconds", self.run_helper("reset-app", success=False).stderr)
        self.assertEqual((self.root / "persist/p2l/carlife.toml").read_text(), "config")
        self.assertNotIn("start", (self.root / "app-calls").read_text())

    def test_concurrent_cli_leaves_complete_atomic_status(self):
        self.boot()
        names = [f'name {i} "\\' for i in range(12)]
        with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
            results = list(pool.map(lambda name: self.status("set-name", name), names))
        for result in results:
            self.assertIn(result["pending_name"], names)
            self.assertEqual(result["current_name"], "LynxAir-ABCD")
        saved = (self.root / "persist/system/device-name").read_text()
        self.assertIn(saved, names)
        self.assertEqual(json.loads((self.root / "run/p2l/device.json").read_text())["pending_name"], saved)
        self.assertEqual(list((self.root / "persist/system").glob(".*")), [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
