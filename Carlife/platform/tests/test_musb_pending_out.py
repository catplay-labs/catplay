"""Exercise the built MUSB request restart with an already received packet."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class MusbPendingOutTests(unittest.TestCase):
    @unittest.skipUnless(os.environ.get("P2L_MUSB_SOURCE"), "Set P2L_MUSB_SOURCE to the built kernel musb_gadget.c")
    def test_pending_out_packet_is_consumed_without_flush(self):
        source = Path(os.environ["P2L_MUSB_SOURCE"]).read_text()
        start = source.index("void musb_ep_restart(")
        end = source.index("\n}", start) + 2
        function = source[start:end]
        harness = Path(__file__).with_name("musb_pending_out.c").read_text()
        with tempfile.TemporaryDirectory(prefix="p2l-musb-test-") as directory:
            directory = Path(directory)
            unit = directory / "restart.c"
            unit.write_text(harness.replace("/* PRODUCTION_FUNCTION */", function))
            binary = directory / "test"
            subprocess.run(["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", str(unit), "-o", str(binary)], check=True)
            result = subprocess.run([str(binary)], check=True, text=True, capture_output=True)
            self.assertIn("PASS buffered OUT packet", result.stdout)


if __name__ == "__main__":
    unittest.main()
