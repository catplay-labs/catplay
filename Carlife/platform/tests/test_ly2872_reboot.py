"""Check the reboot request and exercise boot readiness without device access."""
from pathlib import Path
import subprocess
import unittest

RUNTIME = Path(__file__).resolve().parents[1] / "yocto/meta-p2l/recipes-bsp/p2l-runtime/files"
DISARM = "0x020500b8 32 0x16aa0000"
CLEAR = "0x07090108 32 0"
ARM = "0x07090108 32 0x5aa5a55a"


class BootReadyTests(unittest.TestCase):
    def test_fel_requests_usb_without_rebooting_the_test_host(self):
        source = " ".join((RUNTIME / "p2l-reboot-fel.c").read_text().split())
        self.assertIn('syscall(SYS_reboot, LINUX_REBOOT_MAGIC1, LINUX_REBOOT_MAGIC2, '
                      'LINUX_REBOOT_CMD_RESTART2, "usb")', source)

    def run_ready(self, script, expected, fail=""):
        harness = """
devmem() {
    echo "$*"
    [ "$*" != "$failure" ]
}
failure=$1
"""
        result = subprocess.run(["sh", "-c", harness + (RUNTIME / script).read_text(), script, fail],
                                capture_output=True, text=True, timeout=3)
        self.assertEqual(result.stdout.splitlines(), expected)
        self.assertEqual(result.returncode, 1 if fail else 0, result.stderr)
        if fail:
            self.assertIn("failed", result.stderr)

    def test_spl_never_writes_rtc(self):
        self.run_ready("p2l-boot-ready-spl", [DISARM])
        self.run_ready("p2l-boot-ready-spl", [DISARM], fail=DISARM)

    def test_legacy_clears_and_restores_the_loader_request(self):
        self.run_ready("p2l-boot-ready", [CLEAR, DISARM])
        self.run_ready("p2l-boot-ready", [CLEAR], fail=CLEAR)
        self.run_ready("p2l-boot-ready", [CLEAR, DISARM, ARM], fail=DISARM)


if __name__ == "__main__":
    unittest.main()
