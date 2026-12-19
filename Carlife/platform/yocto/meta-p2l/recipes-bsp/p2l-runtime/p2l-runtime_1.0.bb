SUMMARY = "Read-only boot with business persistence and independent recovery services"
LICENSE = "GPL-2.0-only"
LIC_FILES_CHKSUM = "file://${COMMON_LICENSE_DIR}/GPL-2.0-only;md5=801f80980d171dd6425610833a22dbe6"
PACKAGE_ARCH = "${MACHINE_ARCH}"
P2L_BOOT_READY = "p2l-boot-ready"
SRC_URI = "file://p2l-init file://p2l-persist-init file://p2l-adb file://p2l-usb-console file://${P2L_BOOT_READY} file://p2l-service file://usb.sh file://hostapd.conf.in file://render_config.py file://udhcpd.conf.in file://bluetooth-main.conf file://source.json"
S = "${UNPACKDIR}"
do_install() {
    install -Dm 0755 ${S}/p2l-init ${D}${base_sbindir}/p2l-init
    install -Dm 0755 ${S}/${P2L_BOOT_READY} ${D}${sbindir}/p2l-boot-ready
    for script in p2l-persist-init p2l-adb p2l-usb-console p2l-service; do
        install -Dm 0755 ${S}/$script ${D}${sbindir}/$script
    done
    install -Dm 0644 ${S}/usb.sh ${D}${libdir}/p2l/usb.sh
    for config in bluetooth-main.conf; do
        install -Dm 0644 ${S}/$config ${D}${sysconfdir}/p2l/$config
    done
    printf 'P2L_BOARD=%s\nP2L_RADIO=%s\n' '${P2L_BOARD}' '${P2L_RADIO}' > ${D}${sysconfdir}/p2l/board.conf
    install -d ${D}/persist
}
RDEPENDS:${PN} = "base-files busybox busybox-udhcpd busybox-inittab dbus bluez5 hostapd iw wireless-regdb-static dropbear android-tools-adbd p2l-usb-manager p2l-app p2l-device p2l-log-run p2l-system-web"
FILES:${PN} = "${base_sbindir}/p2l-init ${sbindir}/p2l-* ${libdir}/p2l ${sysconfdir}/p2l /persist"

python p2l_generate_configs() {
    import importlib.util
    import os
    from pathlib import Path
    source = Path(d.getVar('S'))
    spec = importlib.util.spec_from_file_location('p2l_render_config', source / 'render_config.py')
    renderer = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(renderer)
    settings = {name: d.getVar(name) for name in renderer.REQUIRED_SETTINGS}
    settings['P2L_MFI_I2C_BUS'] = d.getVar('P2L_MFI_I2C_BUS') or ''
    settings['P2L_MFI_I2C_ADDR'] = d.getVar('P2L_MFI_I2C_ADDR') or ''
    files = renderer.render(settings, (source / 'hostapd.conf.in').read_text(), (source / 'udhcpd.conf.in').read_text())
    templates = renderer.runtime_templates(files)
    for relative, content in templates.items():
        path = Path(d.getVar('D') + d.getVar('datadir')) / 'p2l' / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)
        os.chmod(path, 0o600)
    for relative in ('p2l/hostapd.conf', 'catplay/catplay.conf'):
        path = Path(d.getVar('D') + d.getVar('sysconfdir')) / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.symlink_to('/run/p2l/' + path.name)
    for relative, content in files.items():
        if relative in ('p2l/hostapd.conf', 'catplay/catplay.conf'):
            continue
        path = Path(d.getVar('D') + d.getVar('sysconfdir')) / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)
        os.chmod(path, 0o600)
    board = Path(d.getVar('D') + d.getVar('sysconfdir')) / 'p2l/board.conf'
    board.write_text(board.read_text() + 'P2L_WIFI_IFACE=' + settings['P2L_WIFI_IFACE'] + '\n')
}
# The renderer looks these up by name, outside BitBake's dependency scanner.
do_install[vardeps] += "P2L_WIFI_IFACE P2L_WIFI_SSID P2L_WIFI_PASSPHRASE P2L_WIFI_CHANNEL P2L_WIFI_COUNTRY P2L_BLUETOOTH_DEVICE P2L_BLUETOOTH_NAME P2L_APP_PERSIST_DIR"
do_install[postfuncs] += "p2l_generate_configs"
FILES:${PN}:append = " ${sysconfdir}/catplay/catplay.conf ${datadir}/p2l"

FILESEXTRAPATHS:prepend:ly2872 := "${P2L_PLATFORM_DIR}/yocto/boards/ly2872:"
P2L_BOOT_READY:ly2872 = "p2l-boot-ready-spl"
SRC_URI:append:ly2872 = " file://radio-start file://p2l-reboot-fel.c"
do_compile:ly2872() {
    ${CC} ${CFLAGS} -std=c11 -Wall -Wextra ${S}/p2l-reboot-fel.c -o p2l-reboot-fel ${LDFLAGS}
}
do_install:append:ly2872() {
    install -Dm 0755 ${UNPACKDIR}/radio-start ${D}${libexecdir}/p2l/radio-start
    install -Dm 0755 ${B}/p2l-reboot-fel ${D}${sbindir}/p2l-reboot-fel
}
FILES:${PN}:append:ly2872 = " ${libexecdir}/p2l/radio-start"
