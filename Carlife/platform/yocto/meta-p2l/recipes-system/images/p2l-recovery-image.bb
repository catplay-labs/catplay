inherit c2a-x-ro

SUMMARY = "V851S RAM recovery with the upstream Carlinkit USB gadget"
COMPATIBLE_MACHINE = "^(ly2872|ly8952)$"
IMAGE_FSTYPES = "erofs-lz4hc"
IMAGE_UPX_TARGETS:forcevariable = ""

# c2a-x-ro installs packagegroup-core-c2a, kernel-modules and MACHINE_FIRMWARE.
# Replace the board's runtime and radio packages only in this USB rescue image.
MACHINE_FIRMWARE = "carlinkit-otalib"
# RecoveryGadget starts /usr/sbin/udhcpd directly on usb0.
PACKAGE_INSTALL:append = " busybox-udhcpd"

do_image_complete[depends] += "virtual/kernel:do_deploy virtual/bootloader:do_deploy sunxi-flasher:do_deploy"
