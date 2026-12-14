SUMMARY = "Independent LynxAir system console and on-demand diagnostics"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"
inherit catplay-src-bundle-local c2a-rust-app p2l-cargo-offline
FILESEXTRAPATHS:prepend := "${P2L_CATPLAY_BUNDLE_DIR}:"
CATPLAY_SRC_BUNDLE = "${P2L_CATPLAY_BUNDLE_DIR}/catplay.tar.gz"
S = "${UNPACKDIR}"
CARGO_SRC_DIR = "Carlife/system-web"
CARGO_LOCK_PATH = "${S}/Cargo.lock"
CARGO_BUILD_FLAGS:append = " --bin p2l-system-web"
DEBUG_BUILD = "0"
RUSTFLAGS:append = " -C panic=abort -C link-arg=-Wl,--gc-sections"
export CARGO_PROFILE_RELEASE_PANIC = "abort"
export CARGO_PROFILE_RELEASE_STRIP = "true"
# Host-prepared minification is bound to this exact readable source snapshot.
P2L_WEB_ASSETS_DIR = "${P2L_PLATFORM_DIR}/build/web-assets"
do_install[file-checksums] = "${P2L_WEB_ASSETS_DIR}:True"
python p2l_check_web_assets() {
    import hashlib
    import json
    from pathlib import Path
    directory = Path(d.getVar('P2L_WEB_ASSETS_DIR'))
    manifest = json.loads((directory / 'manifest.json').read_text())
    expected = {'system.html', 'carlife.html', 'diagnostics.html', 'common.css', 'common.js'}
    if manifest['esbuild'] != '0.28.1' or {f['file'] for f in manifest['files']} != expected or len(manifest['files']) != 5:
        bb.fatal('Prepare the five Web assets with the pinned offline pack-assets.cjs script')
    for entry in manifest['files']:
        source = Path(d.getVar('S')) / 'Carlife/system-web/assets' / entry['file']
        packed = directory / 'assets' / entry['file']
        if hashlib.sha256(source.read_bytes()).hexdigest() != entry['source_sha256'] or hashlib.sha256(packed.read_bytes()).hexdigest() != entry['sha256']:
            bb.fatal('Web assets are stale or corrupt: %s' % entry['file'])
}
do_install[prefuncs] += "p2l_check_web_assets"
do_install() {
    install -Dm 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/p2l-system-web ${D}${bindir}/p2l-system-web
    install -d ${D}${datadir}/p2l/web
    for asset in ${P2L_WEB_ASSETS_DIR}/assets/*; do
        install -m 0644 "$asset" ${D}${datadir}/p2l/web/
    done
}
FILES:${PN}:append = " ${datadir}/p2l/web"
RDEPENDS:${PN} = "p2l-app p2l-device"
