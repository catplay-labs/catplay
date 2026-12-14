SUMMARY = "AOA START switching with independent ACM/ADB and no application heartbeat"
LICENSE = "GPL-3.0-only"
LIC_FILES_CHKSUM = "file://COPYING;md5=1ebbd3e34237af26da5dc08a4e440464"
FILESEXTRAPATHS:prepend := "${P2L_PLATFORM_DIR}/tools/p2l-usb-manager:"
SRC_URI = "file://usb_manager.c file://COPYING file://source.json"
S = "${UNPACKDIR}"
do_compile() {
    ${CC} ${CFLAGS} -std=c11 -Wall -Wextra ${S}/usb_manager.c -o usb-manager ${LDFLAGS}
}
do_install() {
    install -Dm 0755 ${B}/usb-manager ${D}${sbindir}/usb-manager
}
