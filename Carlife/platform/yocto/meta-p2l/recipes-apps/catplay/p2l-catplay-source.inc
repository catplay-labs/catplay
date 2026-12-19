# Official bundle-local class runs its checksum hook after recipe appends.
# Override its location as well as file lookup, keeping the checkout read-only.
FILESEXTRAPATHS:prepend:p2l := "${P2L_CATPLAY_BUNDLE_DIR}:"
CATPLAY_SRC_BUNDLE_NAME:p2l = "catplay.tar.gz"
CATPLAY_SRC_BUNDLE:p2l = "${P2L_CATPLAY_BUNDLE_DIR}/catplay.tar.gz"
