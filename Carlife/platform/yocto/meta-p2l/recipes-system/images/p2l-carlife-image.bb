require p2l-base-image.bb
inherit image-erofs-zstd

SUMMARY = "V851S system foundation with full CatPlay CarLife output application"
PACKAGE_INSTALL:append = " catplay-p2l"
IMAGE_FSTYPES = "erofs-zstd"
# Apply Zstd level 22 to every file with a 64 KiB physical cluster limit.
# Keep the erofs-utils default window; the kernel must enable EROFS Zstd.
IMAGE_EROFS_PCLUSTER = "65536"
IMAGE_EROFS_COMPRESS_HINTS = "${IMAGE_EROFS_PCLUSTER} zstd,level=22 .*"
# Match the released image. Fragment sharing corrupted Web assets on this rootfs.
IMAGE_EROFS_FEATURES = "force-inode-compact"
# Like the official V851S image, retain EROFS and do not use UPX.
# The business package enables persistent-state setup and p2l-app cold-boot autostart.
