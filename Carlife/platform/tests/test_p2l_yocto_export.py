"""Reject compressed boot roots that the selected built-in kernel cannot read."""
import importlib.util
from pathlib import Path
import struct
import tempfile
import unittest

spec = importlib.util.spec_from_file_location(
    "yocto_export", Path(__file__).resolve().parents[1] / "scripts/p2l-yocto-export.py")
export = importlib.util.module_from_spec(spec)
spec.loader.exec_module(export)


class CompressionSupportTests(unittest.TestCase):
    def check(self, algorithms, config):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            image = bytearray(4096)
            struct.pack_into("<IH", image, 1024 + 80, 2, algorithms)
            (root / "rootfs.erofs").write_bytes(image)
            (root / "config").write_text(config)
            export.check_compression_support(root / "rootfs.erofs", root / "config")

    def test_lz4_control_needs_no_additional_decoder(self):
        self.check(1, "CONFIG_EROFS_FS_ZIP=y\n")

    def test_lzma_and_zstd_need_their_own_built_in_decoder(self):
        for bitmap, name in ((2, "LZMA"), (8, "ZSTD")):
            with self.subTest(algorithm=name):
                option = "CONFIG_EROFS_FS_ZIP_" + name
                for setting in ("", option + "=m\n"):
                    with self.assertRaisesRegex(ValueError, option):
                        self.check(bitmap, setting)
                self.check(bitmap, option + "=y\n")

    def test_mixed_compression_requires_every_decoder(self):
        with self.assertRaisesRegex(ValueError, "ZSTD"):
            self.check(10, "CONFIG_EROFS_FS_ZIP_LZMA=y\n")
        self.check(10, "CONFIG_EROFS_FS_ZIP_LZMA=y\nCONFIG_EROFS_FS_ZIP_ZSTD=y\n")

    def test_unknown_algorithm_is_not_exported(self):
        with self.assertRaisesRegex(ValueError, "bitmap"):
            self.check(16, "")
