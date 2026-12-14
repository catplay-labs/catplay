COMPATIBLE_MACHINE = "^(ly2872|ly8952)$"
SUMMARY = "CatPlay with full CarLife output, UI, Web and diagnostics"
LICENSE = "GPL-2.0-only & GPL-3.0-only & GPL-3.0-or-later & OFL-1.1"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6 file://Carlife/carplay-rcs/LICENSE-GPL-3.0;md5=1ebbd3e34237af26da5dc08a4e440464 file://Carlife/app/assets/OFL.txt;md5=55719faa0112708e946b820b24b14097"

# Use the same source-bundle and Cargo/Clang/sysroot classes as the pinned official app.
inherit catplay-src-bundle-local c2a-rust-app p2l-cargo-offline
FILESEXTRAPATHS:prepend := "${P2L_APPLICATION_BUNDLE_DIR}:"
CATPLAY_SRC_BUNDLE = "${P2L_APPLICATION_BUNDLE_DIR}/catplay.tar.gz"
SRC_URI:append = " file://application-manifest.json"
S = "${UNPACKDIR}"
CARGO_SRC_DIR = "c2a/catplay_c2a"
CARGO_LOCK_PATH = "${S}/Cargo.lock"
CARGO_BUILD_FLAGS:append = " --no-default-features --features output-carlife,ui --bin catplay_c2a"
DEBUG_BUILD = "0"
INHIBIT_PACKAGE_STRIP = "0"
# Keep OE's standard-library/sysroot search paths from the inherited Rust class.
RUSTFLAGS:append = " -C panic=abort -C link-arg=-Wl,--gc-sections "
# Scope the measured non-PIE configuration to the actual ARMv7 P2L machine.
RUSTFLAGS:append:ly2872 = " -C relocation-model=static -C link-arg=-no-pie"
export CARGO_PROFILE_RELEASE_PANIC = "abort"
CARGO_PROFILE_RELEASE_OPT_LEVEL:ly2872 = "z"
CARGO_PROFILE_RELEASE_STRIP:ly2872 = "true"
export CARGO_PROFILE_RELEASE_OPT_LEVEL
export CARGO_PROFILE_RELEASE_STRIP

# Match the upstream native build dependencies; do not trim product features to fit a slot.
DEPENDS += "upx-native ffmpeg-mini libsdl2 alsa-lib libusb1 x264 libopus libopusenc libfdk-aac pixman libyuv dbus openssl-slim libjpeg-turbo"
require recipes-apps/ffmpeg-hack.inc

python () {
    import os
    bundle = d.getVar('CATPLAY_SRC_BUNDLE')
    manifest = d.getVar('P2L_APPLICATION_BUNDLE_DIR') + '/application-manifest.json'
    bb.parse.mark_dependency(d, bundle)
    bb.parse.mark_dependency(d, manifest)
    if not os.path.isfile(bundle) or not os.path.isfile(manifest):
        # Base-only configuration can parse without a business snapshot. Fetch must reject its build.
        d.setVar('SRC_URI', '')
}

python p2l_require_application_snapshot() {
    import os
    directory = d.getVar('P2L_APPLICATION_BUNDLE_DIR')
    for name in ('catplay.tar.gz', 'application-manifest.json'):
        if not os.path.isfile(directory + '/' + name):
            bb.fatal('Configure P2L_IMAGE=p2l-carlife-image with the application Git source before building: %s' % (directory + '/' + name))
}
do_fetch[prefuncs] += "p2l_require_application_snapshot"

do_install() {
    install -Dm 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/catplay_c2a ${D}${bindir}/catplay_c2a
    install -Dm 0644 ${S}/application-manifest.json ${D}${datadir}/p2l/application-source.json
    install -Dm 0644 ${S}/Carlife/app/assets/OFL.txt ${D}${datadir}/licenses/catplay-p2l/connection-ui/OFL.txt
    install -Dm 0644 ${S}/Carlife/app/assets/NOTICE ${D}${datadir}/licenses/catplay-p2l/connection-ui/NOTICE
    install -Dm 0644 ${S}/Carlife/provenance/NOTICE ${D}${datadir}/licenses/catplay-p2l/NOTICE
    install -Dm 0644 ${S}/Carlife/carplay-rcs/NOTICE.md ${D}${datadir}/licenses/catplay-p2l/RCS.md
    install -Dm 0644 ${S}/Carlife/carplay-rcs/LICENSE-GPL-3.0 ${D}${datadir}/licenses/catplay-p2l/GPL-3.0
    # This package requires persistent pairing state and starts under p2l-app.
    install -d ${D}${sysconfdir}/p2l
    touch ${D}${sysconfdir}/p2l/business
}
# No upstream init.d startup or g-iphone package: the system app owner/USB manager owns this output.
RDEPENDS:${PN} += "p2l-app"
FILES:${PN}:append = " ${datadir}/p2l/application-source.json ${sysconfdir}/p2l/business ${datadir}/licenses/catplay-p2l"
