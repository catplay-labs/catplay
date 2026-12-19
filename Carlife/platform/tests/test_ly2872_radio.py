"""The LY2872 boot path follows the upstream SDIO / H5 order."""

from pathlib import Path
import subprocess
import tempfile
import unittest

START = Path(__file__).resolve().parents[1] / "yocto/boards/ly2872/radio-start"


class RadioStart(unittest.TestCase):
    def run_radio(self, wifi_at):
        with tempfile.TemporaryDirectory() as tmp:
            harness = """
polls=0
modprobe() { echo "$* $polls"; }
usleep() {
    polls=$((polls + 1))
    if [ "$polls" = "@WIFI@" ]; then touch address; fi
}
""".replace("@WIFI@", str(wifi_at))
            script = START.read_text().replace("/sys/class/net/wlan0/address", "./address")
            result = subprocess.run(["sh", "-c", harness + script], cwd=tmp,
                                    capture_output=True, text=True, timeout=3)
            polls = wifi_at if wifi_at > 0 else 200
            self.assertEqual(result.stdout.splitlines(), [
                "8733bs 0", f"crc-ccitt {polls}", f"btrtl {polls}", f"hci_uart async_probe=1 {polls}"
            ])
            return result

    def test_wait_for_wlan_before_h5(self):
        result = self.run_radio(3)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_wlan_timeout_still_attempts_bluetooth(self):
        result = self.run_radio(-1)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("wlan0 missing", result.stderr)


if __name__ == "__main__":
    unittest.main()
