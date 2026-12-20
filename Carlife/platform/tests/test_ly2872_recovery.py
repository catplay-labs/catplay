"""Offline checks for the LY2872 upstream RAM recovery image and DT wiring."""
import json
import os
from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[1]
LAYER = ROOT / "yocto/meta-p2l"
REVISION = json.loads((ROOT / "yocto/p2l-sources.lock.json").read_text())["firmware"]["revision"]
UPSTREAM = Path(os.environ.get("P2L_TEST_FIRMWARE", ROOT / f"build/src/catplay-firmware-{REVISION}"))


class Ly2872RecoveryTests(unittest.TestCase):
    def test_usb_recovery_has_its_own_package_selection(self):
        recipe = (LAYER / "recipes-system/images/p2l-recovery-image.bb").read_text()
        self.assertIn("inherit c2a-x-ro", recipe)
        self.assertNotIn("require p2l-base-image.bb", recipe)
        self.assertIn('COMPATIBLE_MACHINE = "^(ly2872|ly8952)$"', recipe)
        self.assertIn('IMAGE_FSTYPES = "erofs-lz4hc"', recipe)
        self.assertIn('MACHINE_FIRMWARE = "carlinkit-otalib"', recipe)
        self.assertIn('PACKAGE_INSTALL:append = " busybox-udhcpd"', recipe)
        self.assertNotRegex(recipe, r'\b(p2l-runtime|catplay-p2l|catplay-g-iphone|android-tools-adbd)\b')
        busybox = (LAYER / "recipes-core/busybox/files/p2l-base.cfg").read_text()
        self.assertIn("CONFIG_UDHCPD=y", busybox.splitlines())

    def test_boot_hardware_matches_ly2872(self):
        board = (ROOT / "kernel/dts/sun8i-v851s-ly2872.dts").read_text()
        self.assertIn('"allwinner,sun8i-v853"', board)
        self.assertIn("usb-role-switch;", board)
        machine = (LAYER / "conf/machine/ly2872.conf").read_text()
        params = (ROOT / "boot/board/recovery.dtsi").read_text()
        self.assertIn('compatible = "catplay,boot-params";', params)
        self.assertIn('main-udc = "musb-hdrc.2.auto";', params)
        self.assertIn('main-role-switch = "4100000.usb";', params)
        for prop, setting in (("mfi-bus", "P2L_MFI_I2C_BUS"), ("mfi-addr", "P2L_MFI_I2C_ADDR")):
            value = re.search(rf'^{setting} = "([^"]+)"$', machine, re.M)[1]
            self.assertIn(f"{prop} = <{value}>;", params)
        self.assertNotIn("fel-reboot-via-softbrick", params)

    def test_kernel_can_bind_ncm_before_module_loading(self):
        config = (ROOT / "kernel/linux-7.2.7-v851s.config").read_text().splitlines()
        for option in ("CONFIGFS_FS", "USB_LIBCOMPOSITE", "USB_CONFIGFS", "USB_CONFIGFS_NCM",
                       "USB_F_NCM", "USB_U_ETHER", "USB_ROLE_SWITCH", "USB_MUSB_SUNXI",
                       "WATCHDOG", "SUNXI_WATCHDOG"):
            self.assertIn(f"CONFIG_{option}=y", config)

    @unittest.skipUnless(UPSTREAM.is_dir(), "Pinned firmware sources are not staged")
    def test_upstream_recovery_contract(self):
        layer = UPSTREAM / "meta-carplay"
        image = (layer / "classes/c2a-x-ro.bbclass").read_text()
        self.assertIn("packagegroup-core-c2a", image)
        self.assertIn("${MACHINE_FIRMWARE}", image)
        boot = layer / "recipes-bsp/carlinkit-otalib/src/boot"
        platform = (boot / "boot_platform.rs").read_text()
        self.assertIn('read_cmdline_arg::<64>("c2a_boot")', platform)
        self.assertIn('Some("recovery") => BootTarget::Recovery', platform)
        gadget = (boot / "recovery_gadget.rs").read_text()
        for token in ("0x0525", "0xa4a1", "functions/ncm.usb0", "192.168.51.2/24 dev usb0",
                      'UdhcpdMode::Recovery("usb0")'):
            self.assertIn(token, gadget)


if __name__ == "__main__":
    unittest.main()
