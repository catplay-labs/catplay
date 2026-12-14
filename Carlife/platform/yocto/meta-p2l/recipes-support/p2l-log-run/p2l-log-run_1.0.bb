SUMMARY = "Bounded service output owned independently from the CarLife application"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"
FILESEXTRAPATHS:prepend := "${P2L_PLATFORM_DIR}/tools/p2l-log-run:"
SRC_URI = "file://p2l_log_run.c"
S = "${UNPACKDIR}"
do_compile() {
    ${CC} ${CFLAGS} -std=c11 -Wall -Wextra -Werror ${S}/p2l_log_run.c -o p2l-log-run ${LDFLAGS}
}
do_install() {
    install -Dm 0755 ${B}/p2l-log-run ${D}${sbindir}/p2l-log-run
}
