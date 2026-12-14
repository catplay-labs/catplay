SUMMARY = "Stable hardware identity and next-boot unified device name"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"
FILESEXTRAPATHS:prepend := "${P2L_PLATFORM_DIR}/tools/p2l-device:"
SRC_URI = "file://p2l_device.c"
S = "${UNPACKDIR}"
do_compile() {
    ${CC} ${CFLAGS} -std=c11 -Wall -Wextra -Werror ${S}/p2l_device.c -o p2l-device ${LDFLAGS}
}
do_install() {
    install -Dm 0755 ${B}/p2l-device ${D}${sbindir}/p2l-device
}
RDEPENDS:${PN} = "p2l-app"
