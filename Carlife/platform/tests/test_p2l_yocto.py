"""Offline validation of the new Yocto foundation runtime (no device access)."""

import hashlib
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
REVISION = json.loads((ROOT / "yocto/p2l-sources.lock.json").read_text())["firmware"]["revision"]
UPSTREAM = Path(os.environ.get("P2L_TEST_FIRMWARE", ROOT / f"build/src/catplay-firmware-{REVISION}"))
AOSP = Path(os.environ.get("P2L_TEST_AOSP", ROOT / "build/src/aosp-core-2314b110bdeb"))


class FoundationTests(unittest.TestCase):
    def test_parse_time_source_bundles(self):
        recipes = LAYER / "recipes-apps/catplay"
        for name in ("catplay", "catplay-g-iphone", "catplay-bench"):
            append, = recipes.glob(name + "_*.bbappend")
            self.assertIn("require p2l-catplay-source.inc", append.read_text())
        source = (recipes / "p2l-catplay-source.inc").read_text()
        self.assertIn('CATPLAY_SRC_BUNDLE_NAME:p2l = "catplay.tar.gz"', source)
        self.assertIn('CATPLAY_SRC_BUNDLE:p2l = "${P2L_CATPLAY_BUNDLE_DIR}/catplay.tar.gz"', source)

    def test_runtime_shell_syntax(self):
        scripts = [p for p in RUNTIME.iterdir() if p.is_file() and p.read_text().startswith("#!/bin/sh")]
        scripts.append(RUNTIME / "usb.sh")
        for script in scripts:
            with self.subTest(script=script.name):
                subprocess.run(["sh", "-n", str(script)], check=True)

    def run_init(self, fail_mount="", indicator="", shell=None):
        with tempfile.TemporaryDirectory(prefix="p2l-yocto-init-") as directory:
            root = Path(directory)
            bindir = root / "bin"
            bindir.mkdir()
            log = root / "commands.jsonl"
            dispatcher = bindir / "dispatch"
            dispatcher.write_text("#!" + shutil.which("python3") + "\n" +
                "import json, os, pathlib, sys\n"
                "name=pathlib.Path(sys.argv[0]).name\n"
                "with open(os.environ['COMMAND_LOG'],'a') as out: out.write(json.dumps([name]+sys.argv[1:])+'\\n')\n"
                "if name=='mkdir':\n"
                " for arg in sys.argv[1:]:\n"
                "  if not arg.startswith('-'): pathlib.Path(arg).mkdir(parents=True,exist_ok=True)\n"
                "if name=='p2l-device' and sys.argv[1]=='hostname': print('lynxair-fixture-unique')\n"
                "if name=='mount' and os.environ.get('FAIL_MOUNT') in sys.argv[1:]: sys.exit(23)\n")
            dispatcher.chmod(0o755)
            for name in ("mount", "mkdir", "ln", "hostname", "ip", "busybox", "p2l-device"):
                (bindir / name).symlink_to(dispatcher)
            (root / "dev").mkdir()
            (root / "dev/kmsg").touch()
            if indicator == "present":
                (root / "dev/p2l-led").touch()
            elif indicator == "broken":
                (root / "dev/p2l-led").mkdir()
            script = (RUNTIME / "p2l-init").read_text()
            script = re.sub(r"/(?:dev|run|var|sys|proc|tmp|etc)(?:/[A-Za-z0-9_.-]+)*",
                            lambda match: str(root) + match[0], script)
            script = script.replace("export PATH=/usr/sbin:/usr/bin:/sbin:/bin", "export PATH=" + str(bindir))
            script = script.replace("/bin/busybox", str(bindir / "busybox"))
            script = script.replace("/usr/sbin/p2l-device", str(bindir / "p2l-device"))
            result = subprocess.run([*(shell or ["/bin/sh"]), "-c", script], text=True, capture_output=True,
                                    env={**os.environ, "COMMAND_LOG": str(log), "FAIL_MOUNT": fail_mount}, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            if indicator == "present":
                self.assertEqual((root / "dev/p2l-led").read_text(), "ready\n")
            return [json.loads(line) for line in log.read_text().splitlines()], result.stdout

    def test_pid1_mounts_only_bounded_ram_and_never_persist_or_devtmpfs(self):
        commands, output = self.run_init()
        mounts = [command for command in commands if command[0] == "mount"]
        self.assertFalse(any("devtmpfs" in command or "jffs2" in command for command in mounts))
        self.assertFalse(any(any(arg.endswith("/persist") for arg in command) for command in mounts))
        ram_mounts = [command for command in mounts if "tmpfs" in command]
        self.assertEqual(len(ram_mounts), 4)
        self.assertTrue(all(any("size=" in arg for arg in command) for command in ram_mounts))
        self.assertEqual(commands[-1][-2:], ["busybox", "init"])
        self.assertLess(commands.index(["p2l-device", "early-init"]),
                        commands.index(["p2l-device", "hostname"]))
        self.assertIn(["hostname", "lynxair-fixture-unique"], commands)
        self.assertIn("USB and upstream system services start independently", output)

    def test_optional_board_indicator_ready_and_failure_both_reach_init(self):
        commands, output = self.run_init(indicator="present")
        self.assertIn("board LED indicates base system ready", output)
        self.assertEqual(commands[-1][-2:], ["busybox", "init"])
        commands, output = self.run_init(indicator="broken")
        self.assertIn("cannot set board LED ready state", output)
        self.assertEqual(commands[-1][-2:], ["busybox", "init"])

    @unittest.skipUnless(shutil.which("busybox"), "BusyBox is not installed")
    def test_board_indicator_under_busybox_ash(self):
        commands, output = self.run_init(indicator="present", shell=[shutil.which("busybox"), "ash"])
        self.assertIn("board LED indicates base system ready", output)
        self.assertEqual(commands[-1][-2:], ["busybox", "init"])

    @unittest.skipUnless(shutil.which("busybox") and hasattr(os, "pipe2") and hasattr(os, "O_DIRECT"),
                         "BusyBox and Linux packet pipes are required")
    def test_busybox_board_indicator_uses_one_complete_write(self):
        script = (RUNTIME / "p2l-init").read_text()
        command = re.search(r"^    if (.+) > /dev/p2l-led; then$", script, re.MULTILINE).group(1)
        # Packet mode preserves write boundaries: ash printf's individual bytes
        # must fail this check even though a regular file would contain ready\n.
        reader, writer = os.pipe2(os.O_DIRECT)
        with os.fdopen(reader, "rb", buffering=0) as packets:
            try:
                subprocess.run([shutil.which("busybox"), "ash", "-c", command],
                               stdout=writer, stderr=subprocess.PIPE, check=True, timeout=5)
            finally:
                os.close(writer)
            self.assertEqual(list(iter(lambda: packets.read(64), b"")), [b"ready\n"])

    def test_configfs_failure_reaches_init_and_keeps_watchdog_armed(self):
        commands, output = self.run_init("configfs")
        self.assertEqual(commands[-1][-2:], ["busybox", "init"])
        self.assertIn("configfs mount failed (23)", output)
        self.assertFalse(any(command[0] == "devmem" for command in commands))

    def test_early_mount_failure_logs_and_enters_recovery_init(self):
        commands, output = self.run_init("proc")
        self.assertEqual([command[0] for command in commands], ["mount", "busybox"])
        self.assertIn("early boot operation failed (23)", output)

    def test_init_supervises_usb_without_waiting_for_radio(self):
        inittab = (LAYER / "recipes-core/busybox/files/inittab").read_text()
        self.assertIn("::respawn:/usr/sbin/p2l-log-run adb /usr/sbin/p2l-adb", inittab)
        self.assertNotIn("p2l-field-log", inittab)
        self.assertIn("::once:/usr/sbin/p2l-log-run radio /usr/libexec/p2l/radio-start", inittab)
        self.assertIn("::respawn:/usr/sbin/p2l-app --supervise", inittab)
        self.assertNotIn("::sysinit:", inittab)
        self.assertNotIn("rcS", inittab)
        for service in ("dbus", "bluetooth", "wifi", "ssh", "web"):
            self.assertIn("::respawn:/usr/sbin/p2l-log-run " + service
                          + " /usr/sbin/p2l-service " + service, inittab)

    def run_service(self, service, regdb_status=0):
        with tempfile.TemporaryDirectory(prefix="p2l-yocto-service-") as directory:
            root = Path(directory)
            bindir = root / "bin"
            bindir.mkdir()
            log = root / "commands.jsonl"
            dispatcher = bindir / "dispatch"
            dispatcher.write_text("#!" + shutil.which("python3") + "\n" +
                "import json, os, pathlib, sys, time\n"
                "name=pathlib.Path(sys.argv[0]).name\n"
                "with open(os.environ['COMMAND_LOG'],'a') as out: out.write(json.dumps([name]+sys.argv[1:])+'\\n')\n"
                "if name=='iw': sys.exit(int(os.environ['REGDB_STATUS']))\n"
                "if name=='dropbearkey': pathlib.Path(sys.argv[sys.argv.index('-f')+1]).write_bytes(b'fixture-key')\n"
                "if name=='hostapd': sys.exit(19)\n"
                "if name=='udhcpd': time.sleep(10)\n")
            dispatcher.chmod(0o755)
            for name in ("ip", "iw", "dbus-uuidgen", "dbus-daemon", "bluetoothd", "hostapd", "udhcpd", "dropbear", "dropbearkey", "p2l-system-web", "p2l-device", "sync"):
                (bindir / name).symlink_to(dispatcher)
            for path in ("dev", "run/dbus", "run/p2l", "sys/class/net/wlan0"):
                (root / path).mkdir(parents=True)
            (root / "run/dbus/system_bus_socket").touch()
            (root / "etc/p2l").mkdir(parents=True)
            (root / "etc/p2l/board.conf").write_text("P2L_WIFI_IFACE=wlan0\n")
            script = (RUNTIME / "p2l-service").read_text()
            script = re.sub(r"/(?:dev|run|var|sys|proc|tmp|etc)(?:/[A-Za-z0-9_.-]+)*",
                            lambda match: str(root) + match[0], script)
            script = script.replace("export PATH=/usr/sbin:/usr/bin:/sbin:/bin", "export PATH=" + str(bindir) + ":/usr/bin:/bin")
            script = script.replace("/usr/libexec/bluetooth/bluetoothd", str(bindir / "bluetoothd"))
            script = script.replace("/usr/bin/p2l-system-web", str(bindir / "p2l-system-web"))
            script = script.replace("/usr/sbin/p2l-device", str(bindir / "p2l-device"))
            result = subprocess.run(["/bin/sh", "-c", script, "p2l-service", service], text=True,
                                    capture_output=True, env={**os.environ, "COMMAND_LOG": str(log),
                                                              "REGDB_STATUS": str(regdb_status)}, timeout=5)
            return [json.loads(line) for line in log.read_text().splitlines()], result

    def test_system_services_use_upstream_foreground_daemons_and_ram_state(self):
        for service, daemon in (("dbus", "dbus-daemon"), ("bluetooth", "bluetoothd"), ("ssh", "dropbear"), ("web", "p2l-system-web")):
            with self.subTest(service=service):
                commands, result = self.run_service(service)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(commands[-1][0], daemon)
                if service == "web":
                    self.assertEqual(commands[-1], ["p2l-system-web"])
                if service == "dbus":
                    self.assertIn("--nofork", commands[-1])
                    self.assertIn("--nopidfile", commands[-1])
                    self.assertTrue(commands[0][-1].endswith("/var/lib/dbus/machine-id"))
                if service == "bluetooth":
                    self.assertIn("-n", commands[-1])
                    self.assertTrue(commands[-1][-1].endswith("/etc/p2l/bluetooth-main.conf"))
                if service == "ssh":
                    self.assertEqual(commands[0][0], "dropbearkey")
                    self.assertIn("ed25519", commands[0])
                    self.assertIn("-F", commands[-1])
                    self.assertNotIn("-R", commands[-1])
                    self.assertTrue(commands[-1][-1].endswith("/run/p2l/dropbear_ed25519_host_key"))

    def test_wifi_failure_reaps_both_daemons_before_init_restarts_it(self):
        commands, result = self.run_service("wifi")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual({command[0] for command in commands}, {"p2l-device", "iw", "ip", "hostapd", "udhcpd"})
        self.assertEqual(commands[:2], [["p2l-device", "network-init"], ["iw", "reg", "reload"]])
        self.assertIn("hostapd or udhcpd exited", result.stderr)
        self.assertEqual(result.stderr.count("reaped (status"), 2)
        self.assertIn("status 19", result.stderr)

    def test_regdb_reload_failure_stops_wifi_before_starting_daemons(self):
        commands, result = self.run_service("wifi", regdb_status=74)
        self.assertEqual(result.returncode, 74, result.stderr)
        self.assertEqual(commands, [["p2l-device", "network-init"], ["iw", "reg", "reload"]])
        self.assertIn("regulatory database reload failed (74)", result.stderr)

    def test_only_ly8952_uses_external_staging(self):
        profiles = {board: (LAYER / ("conf/machine/" + board + ".conf")).read_text()
                    for board in ("ly2872", "ly8952")}
        self.assertIn('P2L_RADIO = "RTL8733BS"', profiles["ly2872"])
        self.assertIn('P2L_RADIO = "AIC8800D80"', profiles["ly8952"])
        self.assertNotIn("RTL", profiles["ly8952"])
        self.assertNotIn("AIC", profiles["ly2872"])
        common = (LAYER / "conf/machine/include/p2l-v851s.inc").read_text()
        self.assertNotIn("v851s-rtl8733bs.conf", common)
        self.assertIn('PREFERRED_PROVIDER_virtual/kernel = "linux-dummy"', profiles["ly8952"])
        self.assertIn('PREFERRED_PROVIDER_virtual/kernel = "linux-sunxi"', profiles["ly2872"])
        self.assertIn('firmware-rtl8733bs rtl8733bs', profiles["ly2872"])
        recipe = (LAYER / "recipes-bsp/p2l-board-stage/p2l-board-stage_1.0.bb").read_text()
        self.assertIn('do_install[prefuncs] += "p2l_validate_stage"', recipe)
        self.assertNotIn("python ()", recipe)

    def test_external_stage_validation_defers_missing_native_artifacts_until_build(self):
        recipe = (LAYER / "recipes-bsp/p2l-board-stage/p2l-board-stage_1.0.bb").read_text()
        self.assertIn('SRC_URI = ""', recipe)
        self.assertIn('do_install[file-checksums]', recipe)
        body = recipe.split("python p2l_validate_stage() {\n", 1)[1].split("\n}", 1)[0]
        class Fatal(RuntimeError):
            pass
        class Logger:
            @staticmethod
            def fatal(message):
                raise Fatal(message)
        class Data:
            def __init__(self, stage):
                self.values = {"P2L_STAGE_DIR": str(stage), "P2L_KERNEL_RELEASE": "7.2.7-ly8952-offline1", "MACHINE": "ly8952"}
            def getVar(self, name):
                return self.values[name]
        namespace = {"bb": Logger}
        exec("def validate(d):\n" + body, namespace)
        with self.assertRaisesRegex(Fatal, "Set P2L_STAGE_DIR"):
            namespace["validate"](Data(""))
        with tempfile.TemporaryDirectory(prefix="p2l-yocto-stage-") as directory:
            root = Path(directory)
            with self.assertRaisesRegex(Fatal, "Missing ly8952 native staging directory"):
                namespace["validate"](Data(root))
            (root / "modules/7.2.7-ly8952-offline1").mkdir(parents=True)
            (root / "firmware").mkdir()
            startup = root / "radio-start"
            startup.write_text("#!/bin/sh\nexit 0\n")
            with self.assertRaisesRegex(Fatal, "Missing executable ly8952 native radio initialization"):
                namespace["validate"](Data(root))
            startup.chmod(0o755)
            namespace["validate"](Data(root))

    def test_manager_runs_real_mode_transaction_state_tests(self):
        source = ROOT / "tools/p2l-usb-manager/usb_manager.c"
        harness = (ROOT / "tools/p2l-usb-manager/tests/usb_manager_test.c").read_text()
        harness = harness.replace('#include "../usb_manager.c"', '#include "' + str(source) + '"')
        with tempfile.TemporaryDirectory(prefix="p2l-yocto-manager-") as directory:
            root = Path(directory)
            unit = root / "manager_test.c"
            unit.write_text(harness)
            binary = root / "test"
            subprocess.run(["cc", "-O2", "-Wall", "-Wextra", "-Werror",
                            '-DMANAGER_ROOT="' + str(root / "g1") + '"',
                            '-DMANAGER_STATE="' + str(root / "manager") + '"',
                            str(unit), "-o", str(binary)], check=True)
            subprocess.run([str(binary)], check=True, capture_output=True)

    @unittest.skipUnless(AOSP.exists() and UPSTREAM.exists(), "Pinned OE/AOSP sources are not staged")
    def test_actual_oe_adbd_patch_and_functionfs_reconnect_lifecycle(self):
        metadata = json.loads((LAYER / "recipes-devtools/android-tools/files/source.json").read_text())
        original = AOSP / "adb/usb_linux_client.c"
        self.assertEqual(hashlib.sha256(original.read_bytes()).hexdigest(), metadata["upstream_sha256"])
        recipe = UPSTREAM / "meta-openembedded/meta-oe/recipes-devtools/android-tools/android-tools_5.1.1.r37.bb"
        with tempfile.TemporaryDirectory(prefix="p2l-yocto-adbd-") as directory:
            root = Path(directory)
            shutil.copytree(AOSP, root / "core")
            for name in re.findall(r"file://(core/[^ ;]+);patchdir=system/core", recipe.read_text()):
                patch = recipe.parent / "android-tools" / name
                subprocess.run(["patch", "--batch", "-p1", "-i", str(patch)], cwd=root / "core",
                               check=True, capture_output=True)
            patch = LAYER / "recipes-devtools/android-tools/files/0001-adbd-retain-FunctionFS-control-on-reconnect.patch"
            subprocess.run(["patch", "--batch", "-p1", "-i", str(patch)], cwd=root / "core",
                           check=True, capture_output=True)
            source = (root / "core/adb/usb_linux_client.c").read_text()
            initialize = source[source.index("static int init_functionfs("):source.index("static void *usb_ffs_open_thread(")]
            disconnect = source[source.index("static void usb_ffs_kick("):source.index("static void usb_ffs_init(")]
            harness = (ROOT / "tests/yocto_adbd_ffs_lifecycle.c").read_text()
            unit = root / "lifecycle.c"
            unit.write_text(harness.replace("/* PRODUCTION_FUNCTIONS */", initialize + disconnect))
            binary = root / "test"
            subprocess.run(["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", str(unit), "-o", str(binary)], check=True)
            result = subprocess.run([str(binary)], check=True, text=True, capture_output=True)
            self.assertIn("PASS adbd reconnect retains ep0", result.stdout)
            self.assertIn("open FunctionFS bulk-out", result.stderr)
            self.assertIn("short FunctionFS V2 descriptors", result.stderr)
            self.assertIn("write FunctionFS strings", result.stderr)


if __name__ == "__main__":
    unittest.main()
