# 64 MiB NOR V851S boards; do not inherit the 128 MiB NAND V851S3 profile.
DEFAULTTUNE = "cortexa7thf-neon-vfpv4"
require conf/machine/include/arm/armv7a/tune-cortexa7.inc
DISTRO = "c2a-musl"
MACHINE_FEATURES += "wifi bluetooth"
PREFERRED_PROVIDER_virtual/kernel = "linux-dummy"
KERNEL_IMAGETYPE = "zImage"
CATPLAY_DEBUG_BUILD ?= "0"
# Preserve the Cortex-A7 tune's armv7ve override (Rust needs +v7/+thumb2).
MACHINEOVERRIDES =. "p2l:v851s:"
MACHINE_FIRMWARE = "p2l-runtime p2l-board-stage"
SERIAL_CONSOLES = ""
P2L_KERNEL_RELEASE ?= "7.2.7-v851s-p5"
P2L_STAGE_DIR ??= ""
# The inherited Clang/LLVM runtime provides libgcc. The upstream armv7ve
# provider override does not match this Cortex-A7 tune's armv7a override.
PREFERRED_PROVIDER_libgcc = "compiler-rt"
PREFERRED_RPROVIDER_libgcc = "compiler-rt"
# Each device creates and persists its own SSH host key; never ship a shared key.
C2A_DROPBEAR_KEY_PREGEN = "0"

# One source for the system AP and the application's applied-config snapshot.
P2L_WIFI_IFACE ?= "wlan0"
P2L_WIFI_SSID ?= "P2L-${P2L_BOARD}"
# Keep access point credentials outside the repository. The renderer rejects an empty key.
include ${P2L_PLATFORM_DIR}/build/wifi.inc
P2L_WIFI_PASSPHRASE ?= ""
P2L_WIFI_CHANNEL ?= "36"
P2L_WIFI_COUNTRY ?= "CA"
P2L_BLUETOOTH_DEVICE ?= "hci0"
P2L_BLUETOOTH_NAME ?= "${P2L_WIFI_SSID}"
P2L_APP_PERSIST_DIR ?= "/persist/p2l"
