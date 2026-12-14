# Extend the pinned official Web; build only the entry point without boot/Flash/OTA dispatch.
FILESEXTRAPATHS:prepend:p2l := "${THISDIR}/files:"
SRC_URI:append:p2l = " file://0001-web-add-independent-system-entry-and-CarLife-Unix-bridge.patch"
CARGO_BUILD_FLAGS:append:p2l = " --bin p2l-system-web"
RDEPENDS:${PN}:append:p2l = " p2l-app"

do_install:p2l() {
    install -Dm 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/p2l-system-web ${D}${bindir}/p2l-system-web
}

inherit ${@'p2l-cargo-offline' if 'p2l' in d.getVar('OVERRIDES').split(':') else ''}
