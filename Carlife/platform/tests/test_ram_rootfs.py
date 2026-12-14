"""Offline boundaries of temporary RAM runtime assembly; no device or real image writes."""
import importlib.util
import json
from pathlib import Path
import struct
import tempfile
import unittest

ROOT=Path(__file__).resolve().parents[1]
SPEC=importlib.util.spec_from_file_location('p2l_ram_rootfs',ROOT/'scripts/p2l-ram-rootfs.py')
MODULE=importlib.util.module_from_spec(SPEC);SPEC.loader.exec_module(MODULE)

class RamRuntimeTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory(prefix='p2l-ram-runtime-test-');self.addCleanup(self.temp.cleanup)
        self.root=Path(self.temp.name)
    def test_target_absolute_symlink_resolves_inside_image(self):
        (self.root/'usr/sbin').mkdir(parents=True)
        (self.root/'sbin').symlink_to('/usr/sbin')
        (self.root/'usr/sbin/u5a-init').symlink_to('p2l-init')
        self.assertEqual(MODULE.inside(self.root,'/sbin/u5a-init'),self.root/'usr/sbin/p2l-init')
        with self.assertRaisesRegex(ValueError,'escapes root'): MODULE.inside(self.root,'/../../host')
    def test_wrong_or_dynamic_arm_elf_is_rejected(self):
        path=self.root/'helper';path.write_bytes(b'host executable')
        with self.assertRaisesRegex(ValueError,'ARM ELF32'): MODULE.arm_static(path)
        data=bytearray(84);data[:7]=b'\x7fELF\x01\x01\x01'
        struct.pack_into('<H',data,18,40);struct.pack_into('<I',data,28,52)
        struct.pack_into('<I',data,36,0x400);struct.pack_into('<HH',data,42,32,1)
        path.write_bytes(data);MODULE.arm_static(path)
        struct.pack_into('<I',data,52,3);path.write_bytes(data)
        with self.assertRaisesRegex(ValueError,'statically linked'): MODULE.arm_static(path)
    def test_base_mismatch_stops_before_extraction(self):
        manifest={'board':'LY2872','kernel_release':'7.2.7-v851s-p5','images':{}}
        for name in MODULE.CAPACITIES:
            path=self.root/name;path.write_bytes(b'original')
            manifest['images'][name]={'bytes':8,'sha256':MODULE.digest(path)}
        (self.root/'packages.manifest').write_text('old-base-package\n')
        manifest['package_manifest']={'sha256':MODULE.digest(self.root/'packages.manifest')}
        (self.root/'p2l-base-manifest.json').write_text(json.dumps(manifest))
        MODULE.verify_base(self.root)
        (self.root/'rootfs.erofs').write_bytes(b'changed!')
        with self.assertRaisesRegex(ValueError,'differs from its manifest'): MODULE.verify_base(self.root)
    def test_generated_network_snapshot_must_match_ap(self):
        (self.root/'p2l').mkdir();(self.root/'catplay').mkdir()
        (self.root/'p2l/hostapd.conf').write_text('interface=wlan0\nssid=P2L-ly2872\nwpa_passphrase=change-me-before-use\nchannel=36\n')
        (self.root/'p2l/udhcpd.conf').write_text('interface wlan0\n')
        (self.root/'catplay/catplay.conf').write_text('[wifi]\ndevice="wlan0"\n[wifi_network]\nssid="P2L-ly2872"\npassword="change-me-before-use"\nchannel=36\n[mfi.i2c]\nbus_offset=3\ndev_addr=16\n')
        _,iface=MODULE.config_files(self.root);self.assertEqual(iface,'wlan0')
        path=self.root/'p2l/hostapd.conf';path.write_text(path.read_text().replace('channel=36','channel=6'))
        with self.assertRaisesRegex(ValueError,'disagree'): MODULE.config_files(self.root)

if __name__=='__main__':unittest.main()
