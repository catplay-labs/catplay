"""Offline checks for the LY2872 fragment merged over v851s_defconfig."""
from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[1]


class Ly2872SplBoardTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.fragment = (ROOT / "boot/board/board.config").read_text().splitlines()
        cls.config = dict(line.split("=", 1) for line in cls.fragment
                          if line.startswith("CONFIG_"))

    def dram(self, field):
        return int(self.config["CONFIG_DRAM_SUNXI_" + field], 16)

    def test_boot0_ddr2_profile(self):
        # The base .config already has the D1 driver's default DDR3 choice.
        self.assertIn("# CONFIG_SUNXI_DRAM_TYPE_DDR3 is not set", self.fragment)
        self.assertEqual(self.config["CONFIG_SUNXI_DRAM_TYPE_DDR2"], "y")
        self.assertEqual(int(self.config["CONFIG_DRAM_CLK"]), 528)
        self.assertEqual(int(self.config["CONFIG_DRAM_ZQ"]), 0x007B7BF9)
        self.assertEqual(self.dram("ODT_EN"), 0)
        self.assertEqual([self.dram(f"MR{i}") for i in range(3)], [0xE73, 2, 0])
        # Only these TPR words are configurable in the patched sun20i driver.
        self.assertEqual(
            [self.dram(f"TPR{i}") for i in (0, 1, 2, 3, 4, 7, 11, 12, 13)],
            [0x00471992, 0x0131A10C, 0x00057041, 0xB4787896, 0,
             0x1621121E, 0x22, 0x77, 0xB4006103],
        )

    def test_single_rank_geometry_matches_linux(self):
        para1, para2 = self.dram("PARA1"), self.dram("PARA2")
        self.assertEqual((para1, para2), (0xD2, 0x00400000))
        # mctl_com_init encodes the page in KiB, row bits and bank bits.
        page_bytes = (para1 & 0xF) * 1024
        rows = 1 << ((para1 >> 4) & 0xFF)
        banks = 1 << (2 + ((para1 >> 12) & 1))
        size = page_bytes * rows * banks
        self.assertEqual(size, (para2 >> 16) << 20)
        self.assertEqual(size, int(self.config["CONFIG_SUNXI_MINIMUM_DRAM_MB"]) << 20)
        dts = (ROOT / "kernel/dts/sun8i-v851s-ly2872.dts").read_text()
        self.assertIn(f"reg = <0x40000000 0x{size:08x}>;", dts)

    def test_spl_layout_between_kernel_and_dtb(self):
        text, stack, bss = (int(self.config[name], 16) for name in (
            "CONFIG_TEXT_BASE", "CONFIG_SPL_STACK_R_ADDR", "CONFIG_SPL_BSS_START_ADDR"))
        self.assertEqual((text, stack, bss), (0x42000000, 0x42C00000, 0x42E00000))
        self.assertGreater(0x43000000, bss + 0x80000)  # Inherited SPL_BSS_MAX_SIZE

    def test_fel_proper_constrains_dram_size_and_reads_0x28000_header(self):
        patch = (ROOT / "boot/spl-nor/0002-ly2872-spl-nor.patch").read_text()
        self.assertIn("default 0x04000000 if SPL_SUNXI_LY2872_NOR", patch)
        self.assertIn("CONFIG_SPL_TEXT_BASE == 0x28060", patch)
        self.assertIn("spl_addr = 0x28000", patch)
        bbappend = (ROOT / "yocto/meta-p2l/recipes-bsp/u-boot/u-boot_%.bbappend").read_text()
        self.assertIn("SUNXI_DRAM_MAX_SIZE=0x04000000", bbappend)


if __name__ == "__main__":
    unittest.main()
