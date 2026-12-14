# Only adbd is needed on the target; the P2L manager owns configfs setup.
TOOLS:p2l:class-target = "adbd"
RDEPENDS:${PN}-adbd:remove:p2l = "${PN}-conf"
SYSTEMD_AUTO_ENABLE:${PN}-adbd:p2l = "disable"
FILESEXTRAPATHS:prepend := "${THISDIR}/files:"
SRC_URI:append:p2l = " file://0001-adbd-retain-FunctionFS-control-on-reconnect.patch;patchdir=system/core"
