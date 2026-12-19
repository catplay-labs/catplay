# linux-sunxi supplies the V853 SoC, RTL8733BS H5, SDIO, USB PHY and
# direct EROFS initrd patches. Append only the P2L changes to its queue.
FILESEXTRAPATHS:prepend := "${P2L_PLATFORM_DIR}/kernel:${P2L_PLATFORM_DIR}/boot:"
SRC_URI:append = " \
    file://linux-7.2.7-v851s.config \
    file://p2l-usb.fragment \
    file://ly2872-led.fragment \
    file://dts/sun8i-v851s-ly2872.dts \
    file://ly2872-led/ly2872-led.c \
    file://ly2872-led/ly2872-led-frame.h \
    file://patches-linux-7.2.7/0016-usb-musb-preserve-buffered-OUT-data.patch \
    file://patches-p2l-accessory/0001-usb-gadget-port-AOSP-accessory.patch \
    file://patches-p2l-accessory/0002-usb-accessory-coordinate-io-and-unbind.patch \
    file://patches-p2l-diagnostics/0001-serial-add-SRAM-console-for-FEL-RAM-tests.patch \
    file://patches-p2l-led/0001-spi-add-LY2872-board-status-LED.patch \
    file://board/recovery.dtsi \
    file://ly2872-reboot.fragment \
"

# The upstream extra-config class writes Kconfig values verbatim.
C2A_KERNEL_EXTRA_CONFIG[CONFIG_LOCALVERSION] = '"-c2a"'

# Firmware is loaded from the rootfs. Do not stage linux-firmware in the
# kernel tree or recommend a second copy of the NOR kernel in the rootfs.
C2A_KERNEL_BUILD_FIRMWARE_STAGE = ""
RRECOMMENDS:${KERNEL_PACKAGE_NAME}-base = ""

# kernel-yocto needs a named defconfig before do_kernel_metadata. Reuse
# the shared V851S baseline without changing the LY8952 build.
KBUILD_DEFCONFIG = "ly2872_defconfig"
do_kernel_checkout:append() {
    KCONFIG_CONFIG="${S}/arch/arm/configs/${KBUILD_DEFCONFIG}" \
        "${S}/scripts/kconfig/merge_config.sh" -m \
        "${UNPACKDIR}/linux-7.2.7-v851s.config" \
        "${UNPACKDIR}/p2l-usb.fragment" \
        "${UNPACKDIR}/ly2872-led.fragment" \
        "${UNPACKDIR}/ly2872-reboot.fragment"
}

do_install_v853_dtsi:append() {
    install -m 0644 "${UNPACKDIR}/dts/sun8i-v851s-ly2872.dts" \
        "${S}/arch/arm/boot/dts/allwinner/"
    install -m 0644 "${UNPACKDIR}/board/recovery.dtsi" "${S}/arch/arm/boot/dts/allwinner/"
    echo '#include "recovery.dtsi"' >> "${S}/arch/arm/boot/dts/allwinner/sun8i-v851s-ly2872.dts"
    install -m 0644 "${UNPACKDIR}/ly2872-led/ly2872-led.c" \
        "${UNPACKDIR}/ly2872-led/ly2872-led-frame.h" "${S}/drivers/spi/"
}

# Upstream disables kernel_configcheck. Enforce the board constraints
# that the common p2l-check.py export checks do not cover.
do_compile:prepend() {
    for option in KERNEL_GZIP THUMB2_KERNEL BLK_DEV_RAM EROFS_FS_ZIP_ZSTD \
        SPI_SUN6I SPI_LY2872_LED SERIAL_EARLYCON USB_MUSB_SUNXI BT_HCIUART_3WIRE; do
        grep -Fxq "CONFIG_$option=y" "${B}/.config" || bbfatal "LY2872 requires CONFIG_$option=y"
    done
    grep -Fxq "# CONFIG_WATCHDOG_HANDLE_BOOT_ENABLED is not set" "${B}/.config" || \
        bbfatal "LY2872 requires CONFIG_WATCHDOG_HANDLE_BOOT_ENABLED=n"
}

# Export one coherent kernel build, including the DTB compiled against its headers.
do_deploy:append() {
    out=${DEPLOYDIR}/p2l-kernel
    install -d "$out"
    printf 'spl\n' > "$out/boot-chain"
    install -m 0644 ${B}/arch/arm/boot/zImage "$out/zImage"
    install -m 0644 ${B}/arch/arm/boot/dts/${KERNEL_DEVICETREE} "$out/board.dtb"
    install -m 0644 ${B}/.config "$out/kernel.config"
    install -m 0644 ${B}/include/config/kernel.release "$out/kernel.release"
    printf '%s\n' '${SRCREV}' > "$out/linux-revision"
}
