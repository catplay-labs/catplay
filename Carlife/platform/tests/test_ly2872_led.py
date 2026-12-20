"""Offline tests of the actual LED wire encoder and driver; no hardware needed."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class LedDriverTests(unittest.TestCase):
    def test_encoder_and_driver_lifecycle(self):
        with tempfile.TemporaryDirectory(prefix="ly2872-led-test-") as directory:
            temp = Path(directory)
            linux = temp / "linux"
            linux.mkdir()
            for name in ("fs", "jiffies", "miscdevice", "kref", "module", "mutex", "of", "reboot",
                         "slab", "spi/spi", "string", "uaccess", "workqueue"):
                header = linux / (name + ".h")
                header.parent.mkdir(exist_ok=True)
                header.write_text("/* Kernel API provided by the test fixture. */\n")
            binary = temp / "led-test"
            subprocess.run(["cc", "-std=c11", "-Wall", "-Wextra", "-Werror",
                            "-Wno-unused-parameter", "-fsanitize=address,undefined",
                            "-I", str(temp), "-I", str(ROOT / "kernel/ly2872-led"),
                            str(ROOT / "tests/fixtures/ly2872_led_driver.c"), "-o", str(binary)], check=True)
            subprocess.run([str(binary)], check=True)


if __name__ == "__main__":
    unittest.main()
