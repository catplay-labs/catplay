SUMMARY = "Machine-specific external kernel modules, native firmware and radio initialization"
# Native firmware licensing is supplied with the private staging inventory.
LICENSE = "CLOSED"
PACKAGE_ARCH = "${MACHINE_ARCH}"
COMPATIBLE_MACHINE = "(ly2872|ly8952)"
# These externally built artifacts are installed only for the selected machine.
# Avoid local-file SRC_URI entries: Wrynose requires those files during parsing,
# but LY8952 intentionally has configuration only until its native payload exists.
SRC_URI = ""
S = "${UNPACKDIR}"
python p2l_validate_stage() {
    import os
    stage = d.getVar('P2L_STAGE_DIR')
    if not stage:
        bb.fatal('Set P2L_STAGE_DIR to the selected board staging directory before building p2l-board-stage')
    for relative in ('modules/' + d.getVar('P2L_KERNEL_RELEASE'), 'firmware'):
        path = os.path.join(stage, relative)
        if not os.path.isdir(path):
            bb.fatal('Missing %s native staging directory: %s' % (d.getVar('MACHINE'), path))
    start = os.path.join(stage, 'radio-start')
    if not os.path.isfile(start) or not os.access(start, os.X_OK):
        bb.fatal('Missing executable %s native radio initialization: %s' % (d.getVar('MACHINE'), start))
}
# The complete staging inventory participates in the task signature; changes to
# modules, firmware or startup invalidate packaging without requiring a clean.
do_install[file-checksums] = "${@d.getVar('P2L_STAGE_DIR') + ':' + str(os.path.exists(d.getVar('P2L_STAGE_DIR'))) if d.getVar('P2L_STAGE_DIR') else ''}"
do_install[prefuncs] += "p2l_validate_stage"
do_install() {
    install -d ${D}${nonarch_base_libdir}/modules ${D}${nonarch_base_libdir}/firmware
    cp -R --no-preserve=ownership ${P2L_STAGE_DIR}/modules/${P2L_KERNEL_RELEASE} ${D}${nonarch_base_libdir}/modules/
    cp -R --no-preserve=ownership ${P2L_STAGE_DIR}/firmware/. ${D}${nonarch_base_libdir}/firmware/
    install -Dm 0755 ${P2L_STAGE_DIR}/radio-start ${D}${libexecdir}/p2l/radio-start
}
FILES:${PN} = "${nonarch_base_libdir}/modules ${nonarch_base_libdir}/firmware ${libexecdir}/p2l/radio-start"
INSANE_SKIP:${PN} += "arch already-stripped"
