SUMMARY = "Single application process owner with local recovery control and bounded RAM logs"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"
FILESEXTRAPATHS:prepend := "${P2L_PLATFORM_DIR}/tools/p2l-app:"
SRC_URI = "file://p2l_app.c"
S = "${UNPACKDIR}"
do_compile() {
    ${CC} ${CFLAGS} -std=c11 -Wall -Wextra ${S}/p2l_app.c -o p2l-app ${LDFLAGS}
}
do_install() {
    install -Dm 0755 ${B}/p2l-app ${D}${sbindir}/p2l-app
}
