# Use the upstream source, cfg80211 compatibility patches and feature set.
# module-extra.inc places 8733bs.ko directly in FILES:${PN}; disable split RDEPENDS.
KERNEL_SPLIT_MODULES:ly2872 = "0"
FILESEXTRAPATHS:prepend:ly2872 := "${P2L_PLATFORM_DIR}/kernel/patches-rtl8733bs:"
SRC_URI:append:ly2872 = " \
    file://0003-rtl8733bs-use-lockdep-for-association-lock-assertions.patch \
    file://0004-rtl8733bs-expose-validated-permanent-mac-address.patch \
"
