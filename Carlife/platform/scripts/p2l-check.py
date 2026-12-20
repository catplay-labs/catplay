#!/usr/bin/env python3
"""Validate the currently supported LY2872 kernel contract."""

import argparse
from pathlib import Path


def read_config(path):
    values = {}
    for line in path.read_text().splitlines():
        if line and not line.startswith("#") and "=" in line:
            key, value = line.split("=", 1)
            values[key] = value
    return values


def require_config(path, required):
    config = read_config(path)
    for key, value in required.items():
        if config.get(key) != value:
            raise ValueError(f"{path}: {key}={config.get(key)!r}; expected {value!r}")
    return config


def check_kernel(path, machine="ly2872"):
    bt_opts = (
        {"CONFIG_BT_HCIUART_3WIRE": "y", "CONFIG_BT_HCIUART_RTL": "y"}
        if machine == "ly2872"
        else {"CONFIG_BT_HCIUART_H4": "y", "CONFIG_BT_HCIUART_AIC": "y"}
    )
    require_config(path, {
        "CONFIG_KERNEL_GZIP": "y", "CONFIG_THUMB2_KERNEL": "y",
        "CONFIG_NVMEM_SUNXI_SID": "y", "CONFIG_NVMEM_SYSFS": "y",
        "CONFIG_PSTORE_RAM": "y", "CONFIG_PSTORE_CONSOLE": "y",
        "CONFIG_SPI_LY2872_LED": "y",
        "CONFIG_USB_CONFIGFS": "y", "CONFIG_USB_CONFIGFS_F_FS": "y",
        "CONFIG_USB_F_FS": "y", "CONFIG_USB_FUNCTIONFS": "m",
        "CONFIG_USB_CONFIGFS_ACM": "y", "CONFIG_USB_F_ACM": "y",
        "CONFIG_USB_CONFIGFS_F_ACC": "y", "CONFIG_USB_F_ACC": "y",
        "CONFIG_CONFIGFS_FS": "y", "CONFIG_DEVTMPFS": "y", "CONFIG_DEVMEM": "y",
        "CONFIG_DEVTMPFS_MOUNT": "y",
        "CONFIG_UNIX98_PTYS": "y", "CONFIG_TMPFS": "y",
        "CONFIG_BLK_DEV_INITRD": "y", "CONFIG_EROFS_FS": "y", "CONFIG_EROFS_FS_ZIP": "y",
        "CONFIG_MTD": "y", "CONFIG_MTD_SPI_NOR": "y", "CONFIG_MTD_SPI_NOR_SWP_KEEP": "y",
        "CONFIG_I2C_CHARDEV": "y", "CONFIG_BT": "y", "CONFIG_BT_HCIUART": "m",
        "CONFIG_BT_HCIUART_SERDEV": "y",
        "CONFIG_CFG80211": "y", "CONFIG_MMC": "y",
        "CONFIG_WATCHDOG": "y", "CONFIG_SUNXI_WATCHDOG": "y",
        **bt_opts,
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kernel-config", type=Path, required=True)
    parser.add_argument("--machine", choices=("ly2872", "ly8952"), default="ly2872")
    args = parser.parse_args()
    check_kernel(args.kernel_config, args.machine)
    print(f"P2L {args.machine.upper()} kernel contract passed")


if __name__ == "__main__":
    main()
