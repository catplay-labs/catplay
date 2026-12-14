require p2l-carlife-image.bb
SUMMARY = "CarLife LZMA experiment with an identical-content LZ4HC control image"
# Both image tasks consume the same rootfs. Keep 128 KiB clusters/dictionary
# for the single-core 64 MiB board; the kernel needs EROFS MicroLZMA support.
IMAGE_FSTYPES = "erofs-lz4hc erofs"
IMAGE_EROFS_PCLUSTER = "131072"
IMAGE_EROFS_COMPRESS_HINTS = "131072 lz4hc,12 .*"
IMAGE_CMD:erofs:forcevariable = "mkfs.erofs -T ${SOURCE_DATE_EPOCH} -z lzma,level=6,dictsize=131072 -C 131072 -Ededupe,fragments,force-inode-compact ${EXTRA_IMAGECMD} ${IMGDEPLOYDIR}/${IMAGE_NAME}.erofs ${IMAGE_ROOTFS}"
