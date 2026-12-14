# Reuse the upstream EROFS hints, features, and diagnostic helpers.
inherit image-erofs

IMAGE_TYPES:append = " erofs-zstd"
IMAGE_CMD:erofs-zstd = "oe_mkerofs ${IMGDEPLOYDIR}/${IMAGE_NAME}.erofs-zstd ${IMAGE_ROOTFS} ${EXTRA_IMAGECMD}"

do_image_erofs_zstd[depends] += "erofs-utils-native:do_populate_sysroot"
do_image_erofs_zstd[prefuncs] += "erofs_prepare_mkfs_opts"
do_image_erofs_zstd[vardeps] += "EROFS_COMPRESS_HINTS EROFS_PCLUSTER EROFS_BASE_ALGORITHM EROFS_IMAGE_TYPE EROFS_FEATURES EXTRA_IMAGECMD EROFS_MKFS_OPTS"

EROFS_BASE_ALGORITHM:task-image-erofs-zstd = "zstd,level=22"
EROFS_IMAGE_TYPE:task-image-erofs-zstd = "erofs-zstd"
