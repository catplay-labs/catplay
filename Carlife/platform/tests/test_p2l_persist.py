"""Exercise business boot and persistent-state setup without mounts or device access."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
LAYER = ROOT / "yocto/meta-p2l"
RUNTIME = LAYER / "recipes-bsp/p2l-runtime/files"


class PersistentBootTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="p2l-persist-test-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.command_log = self.root / "commands.jsonl"
        self.command_log.touch()
        for path in ("dev", "proc", "persist", "run/dbus", "etc/p2l"):
            (self.root / path).mkdir(parents=True)
        (self.root / "dev/kmsg").touch()
        (self.root / "run/dbus/system_bus_socket").touch()
        # A deliberately different MTD number catches hard-coded mtd2 mounts.
        (self.root / "proc/mtd").write_text(
            'dev:    size   erasesize  name\n'
            'mtd3: 00080000 00010000 "loader"\n'
            'mtd9: 00100000 00010000 "persist"\n')
        dispatch = self.bin / "dispatch"
        dispatch.write_text("#!" + shutil.which("python3") + "\n" +
            "import json, os, pathlib, sys\n"
            "name=pathlib.Path(sys.argv[0]).name\n"
            "with open(os.environ['COMMAND_LOG'],'a') as out: out.write(json.dumps([name]+sys.argv[1:])+'\\n')\n"
            "if name=='mount' and 'jffs2' in sys.argv and os.environ.get('FAIL_PERSIST')=='1': sys.exit(32)\n"
            "if name=='p2l-device' and sys.argv[1]=='hostname': print('lynxair-fixture-unique')\n"
            "if name=='dropbearkey': pathlib.Path(sys.argv[sys.argv.index('-f')+1]).write_bytes(b'fixture-key')\n")
        dispatch.chmod(0o755)
        for name in ("mount", "hostname", "ip", "busybox", "bluetoothd", "dropbearkey", "dropbear", "p2l-system-web", "p2l-device", "sync"):
            (self.bin / name).symlink_to(dispatch)
        helper = self.bin / "p2l-persist-init"
        helper.write_text(self.rewrite((RUNTIME / "p2l-persist-init").read_text()))
        helper.chmod(0o755)

    def rewrite(self, script):
        script = re.sub(r"/(?:dev|run|var|sys|proc|tmp|etc|persist)(?:/[A-Za-z0-9_.-]+)*",
                        lambda match: str(self.root) + match[0], script)
        script = script.replace("export PATH=/usr/sbin:/usr/bin:/sbin:/bin",
                                "export PATH=" + str(self.bin) + ":/usr/bin:/bin")
        for source, target in (("/bin/busybox", "busybox"),
                               ("/usr/sbin/p2l-persist-init", "p2l-persist-init"),
                               ("/usr/sbin/p2l-device", "p2l-device"),
                               ("/usr/libexec/bluetooth/bluetoothd", "bluetoothd"),
                               ("/usr/bin/p2l-system-web", "p2l-system-web")):
            script = script.replace(source, str(self.bin / target))
        return script

    def run_script(self, name, *args, fail_persist=False):
        return subprocess.run(["/bin/sh", "-c", self.rewrite((RUNTIME / name).read_text()), name, *args],
                              text=True, capture_output=True, timeout=5,
                              env={**os.environ, "COMMAND_LOG": str(self.command_log),
                                   "FAIL_PERSIST": "1" if fail_persist else "0"})

    def commands(self):
        return [json.loads(line) for line in self.command_log.read_text().splitlines()]

    def business(self):
        (self.root / "etc/p2l/business").touch()

    def assert_recovery_init(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.commands()[-1], ["busybox", "init"])
        self.assertIn("services start independently", result.stdout)

    def test_base_does_not_mount_persist_or_enable_business(self):
        result = self.run_script("p2l-init")
        self.assert_recovery_init(result)
        self.assertFalse(any("jffs2" in command for command in self.commands()))
        self.assertFalse((self.root / "run/p2l/persist-ready").exists())
        self.assertTrue((self.root / "var/lib/bluetooth").is_dir())
        self.assertFalse((self.root / "var/lib/bluetooth").is_symlink())
        self.assertIn("application initially stopped", result.stdout)

    def test_business_mounts_by_label_before_bluetooth_and_preserves_existing_data(self):
        self.business()
        existing = {
            "p2l/homekit_rx_db.bin": b"existing HomeKit receiver identity",
            "p2l/homekit_tx_db.bin": b"existing HomeKit transmitter identity",
            "p2l/carlife.toml": b"existing app settings",
            "bluetooth/AA:BB:CC:DD:EE:FF/info": b"existing BlueZ pairing",
            "legacy-file": b"unrelated existing state",
        }
        for relative, content in existing.items():
            path = self.root / "persist" / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
        result = self.run_script("p2l-init")
        self.assert_recovery_init(result)
        mounts = [command for command in self.commands() if "jffs2" in command]
        self.assertEqual(mounts, [["mount", "-t", "jffs2", "-o", "rw", "mtd:persist", str(self.root / "persist")]])
        self.assertTrue((self.root / "run/p2l/persist-ready").is_file())
        self.assertEqual((self.root / "var/lib/bluetooth").resolve(), (self.root / "persist/bluetooth").resolve())
        for relative, content in existing.items():
            self.assertEqual((self.root / "persist" / relative).read_bytes(), content)
        result = self.run_script("p2l-service", "bluetooth")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.commands()[-1][0], "bluetoothd")

    def test_mount_failure_keeps_recovery_and_refuses_ram_pairings(self):
        self.business()
        result = self.run_script("p2l-init", fail_persist=True)
        self.assert_recovery_init(result)
        self.assertIn("setup failed (32): mount -t jffs2", result.stderr)
        self.assertIn("recovery services continue", result.stdout)
        self.assertFalse((self.root / "run/p2l/persist-ready").exists())
        self.assertFalse((self.root / "var/lib/bluetooth").exists())
        self.assertEqual(list((self.root / "persist").iterdir()), [])
        count = len(self.commands())
        result = self.run_script("p2l-service", "bluetooth")
        self.assertEqual(result.returncode, 1)
        self.assertIn("refusing to create RAM-only pairings", result.stderr)
        self.assertEqual(len(self.commands()), count)
        for service, executable in (("ssh", "dropbear"), ("web", "p2l-system-web")):
            result = self.run_script("p2l-service", service)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self.commands()[-1][0], executable)

    def test_missing_or_ambiguous_label_never_mounts_a_numbered_partition(self):
        self.business()
        for contents in ('mtd2: 00100000 00010000 "other"\n',
                         'mtd2: 00100000 00010000 "persist"\nmtd9: 00100000 00010000 "persist"\n'):
            with self.subTest(mtd=contents):
                (self.root / "proc/mtd").write_text(contents)
                result = self.run_script("p2l-persist-init")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("cannot locate one persist partition", result.stderr)
                self.assertEqual(self.commands(), [])
                self.assertFalse((self.root / "run/p2l/persist-ready").exists())

    def test_ssh_uses_stable_target_and_existing_stale_temp_cannot_block_it(self):
        self.business()
        (self.root / "run/p2l").mkdir(exist_ok=True)
        (self.root / "run/p2l/persist-ready").touch()
        system = self.root / "persist/system"
        system.mkdir()
        (system / "dropbear_ed25519_host_key.tmp").write_bytes(b"stale owned temporary")
        for _ in range(2):
            result=self.run_script("p2l-service","ssh")
            self.assertEqual(result.returncode,0,result.stderr)
        created=[cmd for cmd in self.commands() if cmd[0]=='dropbearkey']
        self.assertEqual(len(created),1)
        self.assertEqual(created[0][-1],str(system/"dropbear_ed25519_host_key"))
        self.assertEqual((system/"dropbear_ed25519_host_key").read_bytes(),b"fixture-key")

    def test_only_business_package_installs_the_boot_contract(self):
        business = (LAYER / "recipes-apps/catplay-p2l/catplay-p2l_git.bb").read_text()
        self.assertIn("touch ${D}${sysconfdir}/p2l/business", business)
        runtime = (RUNTIME.parent / "p2l-runtime_1.0.bb").read_text()
        self.assertNotIn("touch ${D}${sysconfdir}/p2l/business", runtime)
        self.assertIn('P2L_APP_PERSIST_DIR ?= "/persist/p2l"',
                      (LAYER / "conf/machine/include/p2l-v851s.inc").read_text())


if __name__ == "__main__":
    unittest.main(verbosity=2)
