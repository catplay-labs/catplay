# Inherit the pinned CatPlay U-Boot source, patches and v851s_defconfig.
# Only LY2872 substitutes NOR for the V851S3 NAND targets.
FILESEXTRAPATHS:prepend:ly2872 := "${P2L_PLATFORM_DIR}/boot:"
SRC_URI:append:ly2872 = " file://board/board.config file://board/nor.config file://spl-nor/0002-ly2872-spl-nor.patch"

do_compile:ly2872() {
    for mode in nor fel; do
        out="${B}/ly2872-$mode"
        rm -rf "$out"
        mkdir -p "$out"
        oe_runmake -C "${S}" O="$out" CROSS_COMPILE="${TARGET_PREFIX}" v851s_defconfig
        set -- "${UNPACKDIR}/board/board.config" "${UNPACKDIR}/board/nor.config"
        if [ "$mode" = fel ]; then
            set -- "$@" "${UNPACKDIR}/v851s_defconfig_fel"
        fi
        "${S}/scripts/kconfig/merge_config.sh" -m -O "$out" "$out/.config" "$@"
        oe_runmake -C "${S}" O="$out" CROSS_COMPILE="${TARGET_PREFIX}" olddefconfig
        for opt in SUNXI_DRAM_TYPE_DDR2=y DRAM_CLK=528 SUNXI_MINIMUM_DRAM_MB=64 \
            SUNXI_DRAM_MAX_SIZE=0x04000000 TEXT_BASE=0x42000000 \
            SUNXI_FEL_RECOVERY=y SPL_FIT_HASH_VERIFY=y SPL_OS_BOOT=y \
            SPL_SPI_SUNXI=y SPL_SUNXI_LY2872_NOR=y SPL_SUNXI_DCACHE=y SYS_SPI_U_BOOT_OFFS=0x80000; do
            grep -Fxq "CONFIG_$opt" "$out/.config" || bbfatal "LY2872 $mode requires CONFIG_$opt"
        done
        if [ "$mode" = fel ]; then
            grep -Fxq CONFIG_SPL_SUNXI_FORCE_BOOT_DEVICE_BOARD=y "$out/.config" || bbfatal "SPL must return to FEL"
            oe_runmake -C "${S}" O="$out" CROSS_COMPILE="${TARGET_PREFIX}" \
                KCFLAGS=-Oz LTO_FINAL_LDFLAGS="-fuse-linker-plugin -flto=2 -no-pie" u-boot.bin
        fi
        oe_runmake -C "${S}" O="$out" CROSS_COMPILE="${TARGET_PREFIX}" \
            KCFLAGS=-O3 LTO_FINAL_LDFLAGS="-fuse-linker-plugin -flto=2 -no-pie" spl/sunxi-spl.bin
    done
}

# Boot artifacts live outside the read-only root filesystem.
do_install:ly2872() {
    :
}
do_deploy:ly2872() {
    out="${DEPLOYDIR}/p2l-boot"
    install -Dm0644 "${B}/ly2872-nor/spl/sunxi-spl.bin" "$out/ly2872-u-boot-spl.egon.bin"
    install -Dm0644 "${B}/ly2872-fel/spl/sunxi-spl.bin" "$out/ly2872-u-boot-fel.egon.bin"
    install -Dm0644 "${B}/ly2872-fel/u-boot.bin" "$out/ly2872-u-boot-proper.bin"
    printf '%s\n' '${SRCREV}' > "$out/uboot-revision"
}
