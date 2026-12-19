SUMMARY = "V851S upstream system foundation with independent ADB, ACM and AOA START switching"
LICENSE = "MIT"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/MIT;md5=0835ade698e0bcf8506ecda2f7b4f302"
inherit c2a-x-ro
IMAGE_FSTYPES = "erofs-lz4hc"
IMAGE_UPX_TARGETS:forcevariable = ""
PACKAGE_INSTALL:remove:ly8952 = "kernel-modules"
PACKAGE_INSTALL:append = " android-tools-adbd"
# Keep the upstream D-Bus, BlueZ, hostapd, BusyBox udhcpd and Dropbear stack.
# There is no application package or business autostart in this image.
C2A_SYSTEM_PACKAGES:remove = "wpa-supplicant carlinkit-otalib"

# read-only-rootfs runs populate-volatile.sh, which links /tmp to /var/tmp.
# PID 1 mounts /tmp independently before replacing /var with bounded tmpfs.
ROOTFS_POSTPROCESS_COMMAND:append = " p2l_make_tmp_mountpoint; "
python p2l_make_tmp_mountpoint() {
    import os
    path = os.path.join(d.getVar('IMAGE_ROOTFS'), 'tmp')
    if os.path.islink(path):
        os.unlink(path)
    os.makedirs(path, mode=0o1777, exist_ok=True)
    os.chmod(path, 0o1777)
}
do_image_complete[depends] += "${@'virtual/kernel:do_deploy virtual/bootloader:do_deploy sunxi-flasher:do_deploy' if d.getVar('MACHINE') == 'ly2872' else ''}"
