"""Check the system AP and official application snapshot use identical values."""

import importlib.util
from pathlib import Path
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
FILES = ROOT / "yocto/meta-p2l/recipes-bsp/p2l-runtime/files"
SPEC = importlib.util.spec_from_file_location("render_config", FILES / "render_config.py")
RENDERER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(RENDERER)


def settings():
    return {
        "P2L_WIFI_IFACE": "wlan0", "P2L_WIFI_SSID": "P2L-ly2872",
        "P2L_WIFI_PASSPHRASE": "change-me-before-use", "P2L_WIFI_CHANNEL": "36",
        "P2L_WIFI_COUNTRY": "CA", "P2L_BLUETOOTH_DEVICE": "hci0",
        "P2L_BLUETOOTH_NAME": "P2L-ly2872", "P2L_APP_PERSIST_DIR": "/persist/p2l",
        "P2L_MFI_I2C_BUS": "3", "P2L_MFI_I2C_ADDR": "0x10",
    }


def render(values):
    return RENDERER.render(values, (FILES / "hostapd.conf.in").read_text(),
                           (FILES / "udhcpd.conf.in").read_text())


class NetworkConfigTests(unittest.TestCase):
    def assert_consistent(self, values):
        files = render(values)
        app = tomllib.loads(files["catplay/catplay.conf"])
        ap = dict(line.split("=", 1) for line in files["p2l/hostapd.conf"].splitlines())
        self.assertEqual(app["wifi"]["device"], ap["interface"])
        self.assertEqual(app["wifi_network"]["ssid"], ap["ssid"])
        self.assertEqual(app["wifi_network"]["password"], ap["wpa_passphrase"])
        self.assertEqual(app["wifi_network"]["channel"], int(ap["channel"]))
        self.assertIn("interface " + ap["interface"], files["p2l/udhcpd.conf"])
        return app, ap

    def test_measured_ly2872_snapshot_matches_ap_and_mfi(self):
        app, ap = self.assert_consistent(settings())
        self.assertEqual(app["persist_dir"], "/persist/p2l")
        self.assertEqual(app["mfi"]["i2c"], {"bus_offset": 3, "dev_addr": 16, "timeout_ms": 1000})
        self.assertEqual(ap["hw_mode"], "a")
        self.assertEqual(set(app), {"debug", "persist_dir", "mfi", "bluetooth", "wifi", "wifi_network", "gadget"})

    def test_quotes_backslashes_and_unicode_roundtrip(self):
        values = settings()
        values["P2L_WIFI_SSID"] = '测试"$ssid\\'
        values["P2L_WIFI_PASSPHRASE"] = 'quoted"pass\\word'
        app, _ = self.assert_consistent(values)
        self.assertEqual(app["wifi_network"]["ssid"], values["P2L_WIFI_SSID"])

    def test_interface_band_and_configured_persist_directory_are_shared(self):
        values = settings()
        values.update(P2L_WIFI_IFACE="wlan1", P2L_WIFI_CHANNEL="6", P2L_APP_PERSIST_DIR="/persist/custom")
        app, ap = self.assert_consistent(values)
        self.assertEqual(ap["hw_mode"], "g")
        self.assertEqual(app["persist_dir"], "/persist/custom")

    def test_ly8952_does_not_invent_an_mfi_address(self):
        values = settings()
        values.update(P2L_MFI_I2C_BUS="", P2L_MFI_I2C_ADDR="", P2L_WIFI_SSID="P2L-ly8952")
        app, _ = self.assert_consistent(values)
        self.assertNotIn("i2c", app["mfi"])

    def test_external_values_cannot_inject_hostapd_lines(self):
        for key in ("P2L_WIFI_SSID", "P2L_WIFI_PASSPHRASE"):
            with self.subTest(key=key):
                values = settings()
                values[key] = "value\ninterface=wrong"
                with self.assertRaisesRegex(ValueError, key):
                    render(values)

    def test_partial_mfi_configuration_and_oversize_ssid_fail(self):
        values = settings()
        values["P2L_MFI_I2C_ADDR"] = ""
        with self.assertRaisesRegex(ValueError, "Set both"):
            render(values)
        values = settings()
        values["P2L_WIFI_SSID"] = "中" * 11
        with self.assertRaisesRegex(ValueError, "32 bytes"):
            render(values)

    def test_actual_recipe_install_hook_writes_private_consistent_configs(self):
        recipe = (FILES.parent / "p2l-runtime_1.0.bb").read_text()
        body = recipe.split("python p2l_generate_configs() {\n", 1)[1].split("\n}", 1)[0]
        namespace = {}
        exec("def install(d):\n" + body, namespace)
        with tempfile.TemporaryDirectory(prefix="p2l-config-install-") as temporary:
            destination = Path(temporary)
            board = destination / "etc/p2l/board.conf"
            board.parent.mkdir(parents=True)
            board.write_text("P2L_BOARD=ly2872\nP2L_RADIO=RTL8733BS\n")
            values = settings() | {"S": str(FILES), "D": str(destination), "sysconfdir": "/etc", "datadir": "/usr/share"}
            class Data:
                def getVar(self, name):
                    return values.get(name)
            namespace["install"](Data())
            for relative, expected in render(settings()).items():
                path = destination / "etc" / relative
                if relative in ("p2l/hostapd.conf", "catplay/catplay.conf"):
                    self.assertTrue(path.is_symlink())
                    self.assertEqual(str(path.readlink()), "/run/p2l/" + path.name)
                else:
                    self.assertEqual(path.read_text(), expected)
                    self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            hostapd = (destination/"usr/share/p2l/hostapd.conf.in").read_text()
            self.assertIn("ssid2=__P2L_SSID_HEX__\n",hostapd)
            app = (destination/"usr/share/p2l/catplay.conf.in").read_text()
            self.assertEqual(app.count("__P2L_DEVICE_NAME_JSON__"),2)
            self.assertNotIn('name = "P2L-ly2872"',app)
            self.assertIn("P2L_WIFI_IFACE=wlan0\n", board.read_text())


if __name__ == "__main__":
    unittest.main()
