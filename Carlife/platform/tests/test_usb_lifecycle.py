"""Exercise actual USB shell supervision with fake local processes and attributes."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
USB_LIBRARY = ROOT / "yocto/meta-p2l/recipes-bsp/p2l-runtime/files/usb.sh"

class UsbLifecycleTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="p2l-usb-test-")
        self.root = Path(self.temp.name)
        (self.root / "ffs").mkdir()
        (self.root / "UDC").touch()
        manager = self.root / "manager"
        manager.write_text('#!/bin/sh\nset -eu\nprintf "%s\\n" "$P2L_UDC" > UDC\nexec sleep 30\n')
        manager.chmod(0o755)

    def tearDown(self):
        self.temp.cleanup()

    def daemon(self, body):
        path = self.root / "adbd"
        path.write_text("#!/bin/sh\nset -eu\n" + body + "\n")
        path.chmod(0o755)
        return path

    def shell(self, body, timeout=8):
        return subprocess.run(
            ["/bin/sh", "-c", '. "$1"; cd "$2"; ADBD_PID=; MANAGER_PID=; ' + body, "usb-test", str(USB_LIBRARY), str(self.root)],
            text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout,
        )

    def test_binds_only_after_both_endpoint_descriptors_and_unbinds_after_exit(self):
        self.daemon("""
touch ffs/ep1
sleep 1
if [ -s UDC ]; then echo premature-bind >&2; exit 33; fi
touch ffs/ep2
i=0
while [ ! -s UDC ] && [ "$i" -lt 30 ]; do sleep 0.1; i=$((i+1)); done
cp UDC bound-controller
exit 7
""")
        result = self.shell('usb_adb_session UDC ffs musb-test 5 ./adbd ./manager true')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertNotIn("premature-bind", result.stderr)
        self.assertEqual((self.root / "bound-controller").read_text(), "musb-test\n")
        self.assertEqual((self.root / "UDC").read_text(), "\n")
        self.assertIn("exited (status 7)", result.stderr)

    def test_timeout_stops_daemon_without_binding(self):
        self.daemon("exec sleep 30")
        result = self.shell('usb_adb_session UDC ffs musb-test 1 ./adbd ./manager true')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual((self.root / "UDC").read_text(), "")
        self.assertIn("not ready after 1s", result.stderr)
        self.assertIn("reaped (status", result.stderr)

    def test_early_adbd_exit_has_context_and_acm_recovery_keeps_console_link(self):
        self.daemon("exit 17")
        gadget = self.root / "gadget"
        config = gadget / "configs/c.1"
        config.mkdir(parents=True)
        (gadget / "functions/acm.usb0").mkdir(parents=True)
        (gadget / "UDC").touch()
        (config / "ffs.adb").symlink_to("ffs")
        (config / "acm.usb0").symlink_to("acm")
        (config / "accessory.gs2").symlink_to("accessory")
        result = self.shell('if usb_adb_session UDC ffs musb-test 2 ./adbd ./manager true; then exit 99; fi; usb_acm_recovery "$PWD/gadget" musb-test')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("exited before FunctionFS", result.stderr)
        self.assertIn("status 17", result.stderr)
        self.assertFalse((config / "ffs.adb").is_symlink())
        self.assertTrue((config / "acm.usb0").is_symlink())
        self.assertFalse((config / "accessory.gs2").is_symlink())
        self.assertEqual((gadget / "UDC").read_text(), "musb-test\n")
        self.assertEqual((gadget / "idVendor").read_text(), "0x1d6b\n")
        self.assertIn("ACM-only USB recovery bound", result.stderr)

    def test_manager_exit_stops_adbd_and_recovers_acm_without_application(self):
        self.daemon("touch ffs/ep1 ffs/ep2; exec sleep 30")
        (self.root / "manager").write_text('#!/bin/sh\nset -eu\nprintf "%s\\n" "$P2L_UDC" > UDC\nsleep 2\nexit 23\n')
        gadget = self.root / "gadget"
        (gadget / "configs/c.1").mkdir(parents=True)
        (gadget / "functions/acm.usb0").mkdir(parents=True)
        (gadget / "UDC").touch()
        result = self.shell('if usb_adb_session UDC ffs musb-test 4 ./adbd ./manager true; then exit 99; fi; usb_acm_recovery "$PWD/gadget" musb-test')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("manager exited while adbd was running", result.stderr)
        self.assertIn("reaped (status 23)", result.stderr)
        self.assertIn("ACM-only USB recovery bound", result.stderr)

    def test_no_controller_reports_bounded_failure(self):
        (self.root / "controllers").mkdir()
        result = self.shell("usb_find_udc controllers 1")
        self.assertEqual(result.returncode, 1)
        self.assertIn("no USB device controller", result.stderr)

    def test_binding_failure_stops_adbd_with_context(self):
        (self.root / "bad-UDC").mkdir()
        self.daemon("touch ffs/ep1 ffs/ep2; exec sleep 30")
        (self.root / "manager").write_text('#!/bin/sh\nexit 19\n')
        result = self.shell('usb_adb_session bad-UDC ffs musb-test 3 ./adbd ./manager true')
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("failed to bind gadget", result.stderr)
        self.assertIn("reaped (status", result.stderr)



if __name__ == "__main__":
    unittest.main()
