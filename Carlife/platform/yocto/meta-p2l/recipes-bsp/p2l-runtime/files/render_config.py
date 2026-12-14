"""Render the system AP and official AppConfig from the same machine settings."""

import json
from pathlib import PurePosixPath
import re
from string import Template

REQUIRED_SETTINGS = (
    "P2L_WIFI_IFACE", "P2L_WIFI_SSID", "P2L_WIFI_PASSPHRASE",
    "P2L_WIFI_CHANNEL", "P2L_WIFI_COUNTRY", "P2L_BLUETOOTH_DEVICE",
    "P2L_BLUETOOTH_NAME", "P2L_APP_PERSIST_DIR",
)


def text(name, value):
    if not value or any(character in value for character in "\0\r\n"):
        raise ValueError(f"{name} must be nonempty and contain no NUL or line breaks")
    return value


def render(settings, hostapd_template, udhcpd_template):
    # These are external machine-configuration inputs, not runtime fallbacks.
    for name in REQUIRED_SETTINGS:
        text(name, settings[name])
    iface = settings["P2L_WIFI_IFACE"]
    if not re.fullmatch(r"[A-Za-z0-9_.-]{1,15}", iface):
        raise ValueError("P2L_WIFI_IFACE must be a Linux interface name")
    ssid = settings["P2L_WIFI_SSID"]
    if len(ssid.encode("utf-8")) > 32:
        raise ValueError("P2L_WIFI_SSID exceeds 32 bytes")
    password = settings["P2L_WIFI_PASSPHRASE"]
    if not 8 <= len(password.encode("utf-8")) <= 63:
        raise ValueError("P2L_WIFI_PASSPHRASE must contain 8..63 bytes")
    channel = int(settings["P2L_WIFI_CHANNEL"])
    if not 1 <= channel <= 196:
        raise ValueError("P2L_WIFI_CHANNEL must be 1..196")
    country = settings["P2L_WIFI_COUNTRY"]
    if not re.fullmatch(r"[A-Z]{2}", country):
        raise ValueError("P2L_WIFI_COUNTRY must be two uppercase letters")
    if not re.fullmatch(r"hci[0-9]+", settings["P2L_BLUETOOTH_DEVICE"]):
        raise ValueError("P2L_BLUETOOTH_DEVICE must be hci<number>")
    if not PurePosixPath(settings["P2L_APP_PERSIST_DIR"]).is_absolute():
        raise ValueError("P2L_APP_PERSIST_DIR must be absolute")

    hostapd = Template(hostapd_template).substitute(
        iface=iface, ssid=ssid, passphrase=password, channel=channel,
        country=country, hw_mode="g" if channel <= 14 else "a",
    )
    # JSON string escaping is valid for TOML basic strings; preserve Unicode.
    quote = lambda value: json.dumps(value, ensure_ascii=False)
    catplay = (
        "# Generated with hostapd.conf; this is the system-applied snapshot.\n"
        "debug = false\n"
        f"persist_dir = {quote(settings['P2L_APP_PERSIST_DIR'])}\n\n"
        "[mfi]\nselftest = false\n"
    )
    bus, address = settings["P2L_MFI_I2C_BUS"], settings["P2L_MFI_I2C_ADDR"]
    if bool(bus) != bool(address):
        raise ValueError("Set both P2L_MFI_I2C_BUS and P2L_MFI_I2C_ADDR, or neither")
    if bus:
        bus_number, device_address = int(bus, 0), int(address, 0)
        if not 0 <= bus_number <= 0xFFFFFFFF or not 0x08 <= device_address <= 0x77:
            raise ValueError("MFi I2C bus/address is outside the supported range")
        catplay += (
            f"\n[mfi.i2c]\nbus_offset = {bus_number}\n"
            f"dev_addr = {device_address}\ntimeout_ms = 1000\n"
        )
    catplay += (
        "\n[bluetooth]\nenabled = false\n"
        f"device = {quote(settings['P2L_BLUETOOTH_DEVICE'])}\n"
        f"name = {quote(settings['P2L_BLUETOOTH_NAME'])}\n"
        "\n[wifi]\nenabled = false\n"
        f"device = {quote(iface)}\n"
        "\n[wifi_network]\n"
        f"ssid = {quote(ssid)}\npassword = {quote(password)}\n"
        f"wpa = true\nchannel = {channel}\n"
        "\n[gadget]\nenabled = true\npinned = false\n"
    )
    return {
        "p2l/hostapd.conf": hostapd,
        "p2l/udhcpd.conf": Template(udhcpd_template).substitute(iface=iface),
        "catplay/catplay.conf": catplay,
    }


def runtime_templates(files):
    """Keep radio/auth settings immutable; inject only system-owned device names."""
    hostapd, count = re.subn(r"^ssid=.*$", "ssid2=__P2L_SSID_HEX__", files["p2l/hostapd.conf"], flags=re.M)
    if count != 1:
        raise ValueError("Expected one hostapd SSID field")
    app, count = re.subn(r"^(?:name|ssid) = .*?$", lambda match: match.group(0).split(" = ")[0] + " = __P2L_DEVICE_NAME_JSON__", files["catplay/catplay.conf"], flags=re.M)
    if count != 2:
        raise ValueError("Expected Bluetooth name and Wi-Fi SSID fields")
    return {"hostapd.conf.in": hostapd, "catplay.conf.in": app}
