#!/usr/bin/env python3
"""Clone verified EROFS and assemble a temporary LY2872 RAM runtime. No device access."""
import argparse
from collections import deque
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile
import tomllib

ROOT=Path(__file__).resolve().parents[1]
RUNTIME=ROOT/'yocto/meta-p2l/recipes-bsp/p2l-runtime/files'
CAPACITIES={'zImage':0x3e0000,'board.dtb':0x10000,'rootfs.erofs':0xa80000}
INITRD_START=0x43400000

def digest(path): return hashlib.sha256(Path(path).read_bytes()).hexdigest()

def inside(root,name):
    """Resolve target absolute symlinks within the extracted filesystem, never on the host."""
    pending=deque(Path(name).parts);parts=[];links=0
    while pending:
        part=pending.popleft()
        if part in ('/','.'): continue
        if part=='..':
            if not parts: raise ValueError(f'Filesystem path escapes root: {name}')
            parts.pop();continue
        candidate=root.joinpath(*parts,part)
        if candidate.is_symlink():
            links+=1
            if links>40: raise ValueError(f'Symlink loop in target image: {name}')
            target=candidate.readlink()
            if target.is_absolute(): parts=[]
            pending.extendleft(reversed(target.parts))
        else: parts.append(part)
    return root.joinpath(*parts)

def arm_static(path):
    data=Path(path).read_bytes()
    if len(data)<52 or data[:7]!=b'\x7fELF\x01\x01\x01' or struct.unpack_from('<H',data,18)[0]!=40:
        raise ValueError(f'Expected ARM ELF32 little-endian binary: {path}')
    if not struct.unpack_from('<I',data,36)[0]&0x400:
        raise ValueError(f'Expected ARM hard-float ABI: {path}')
    offset=struct.unpack_from('<I',data,28)[0]
    size,count=struct.unpack_from('<HH',data,42)
    if size<32 or offset+size*count>len(data): raise ValueError(f'Invalid ELF program headers: {path}')
    for index in range(count):
        if struct.unpack_from('<I',data,offset+size*index)[0]==3:
            raise ValueError(f'RAM runtime helper must be statically linked: {path}')

def config_files(directory):
    paths=('p2l/hostapd.conf','p2l/udhcpd.conf','catplay/catplay.conf')
    files={name:(directory/name).read_bytes() for name in paths}
    config=tomllib.loads(files['catplay/catplay.conf'].decode())
    ap=dict(line.split('=',1) for line in files['p2l/hostapd.conf'].decode().splitlines() if line and not line.startswith('#') and '=' in line)
    wifi=config['wifi_network']
    if (ap['interface'],ap['ssid'],ap['wpa_passphrase'],int(ap['channel'])) != (config['wifi']['device'],wifi['ssid'],wifi['password'],wifi['channel']):
        raise ValueError('Generated hostapd and official AppConfig disagree')
    mfi=config['mfi']['i2c']
    if (mfi['bus_offset'],mfi['dev_addr'])!=(3,16): raise ValueError('RAM runtime is only for the measured LY2872 MFi bus3/address16')
    return files,config['wifi']['device']

def verify_base(directory):
    manifest=json.loads((directory/'p2l-base-manifest.json').read_text())
    if 'LY2872' not in manifest['board']: raise ValueError('Expected the measured LY2872 base image')
    if manifest['kernel_release']!='7.2.7-v851s-p5': raise ValueError('Expected the verified p5 LY2872 kernel')
    for name in CAPACITIES:
        entry=manifest['images'][name];path=directory/name
        if path.stat().st_size!=entry['bytes'] or digest(path)!=entry['sha256']:
            raise ValueError(f'Base artifact differs from its manifest: {path}')
    if digest(directory/'packages.manifest')!=manifest['package_manifest']['sha256']:
        raise ValueError('Base package inventory differs from its manifest')
    return manifest

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--base-artifacts',type=Path,required=True)
    parser.add_argument('--generated-config',type=Path,required=True)
    parser.add_argument('--usb-manager',type=Path,required=True)
    parser.add_argument('--app-owner',type=Path,required=True)
    parser.add_argument('--system-web',type=Path,required=True)
    parser.add_argument('--erofs-tools',type=Path,required=True)
    parser.add_argument('--dtc',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True,help='New directory; cannot overwrite an existing export')
    args=parser.parse_args()
    if os.geteuid()!=0:
        raise ValueError('Run offline assembly as container root to preserve image ownership, permissions and xattrs; no device access is used')
    base=verify_base(args.base_artifacts)
    binaries={'/usr/sbin/usb-manager':args.usb_manager,'/usr/sbin/p2l-app':args.app_owner,'/usr/bin/p2l-system-web':args.system_web}
    for path in binaries.values(): arm_static(path)
    configs,iface=config_files(args.generated_config)
    args.output.mkdir(parents=True,exist_ok=False)
    installed={}
    with tempfile.TemporaryDirectory(prefix='p2l-runtime-root-') as temporary:
        tree=Path(temporary)/'root'
        subprocess.run([str(args.erofs_tools/'fsck.erofs'),'--preserve','--xattrs','--extract='+str(tree),str(args.base_artifacts/'rootfs.erofs')],check=True)
        def install(name,source=None,data=None,mode=0o755):
            destination=inside(tree,name);destination.parent.mkdir(parents=True,exist_ok=True)
            content=Path(source).read_bytes() if source is not None else data
            destination.write_bytes(content);destination.chmod(mode)
            installed[name]={'sha256':hashlib.sha256(content).hexdigest(),'mode':oct(mode)}
        install('/sbin/p2l-init',RUNTIME/'p2l-init')
        if inside(tree,'/sbin/u5a-init')!=inside(tree,'/sbin/p2l-init'):
            raise ValueError('Verified loader init alias must resolve to p2l-init')
        for name in ('p2l-adb','p2l-usb-console','p2l-boot-ready','p2l-service'):
            install('/usr/sbin/'+name,RUNTIME/name)
        install('/usr/lib/p2l/usb.sh',RUNTIME/'usb.sh',mode=0o644)
        install('/etc/p2l/bluetooth-main.conf',RUNTIME/'bluetooth-main.conf',mode=0o644)
        install('/etc/inittab',ROOT/'yocto/meta-p2l/recipes-core/busybox/files/inittab',mode=0o644)
        install('/etc/p2l/board.conf',data=f'P2L_BOARD=LY2872\nP2L_RADIO=RTL8733BS\nP2L_WIFI_IFACE={iface}\n'.encode(),mode=0o644)
        for name,content in configs.items(): install('/etc/'+name,data=content,mode=0o600)
        for name,source in binaries.items(): install(name,source)
        # Replace the old executable only inside the cloned image; PID1 now starts the new owner.
        old=inside(tree,'/usr/sbin/usb-guard')
        if old.exists(): old.unlink()
        # Application payload remains on tmpfs, outside this temporary runtime image.
        app=inside(tree,'/usr/bin')/'catplay_c2a'
        if app.exists() or app.is_symlink(): raise ValueError('Expected an app-free verified base image')
        app.symlink_to('/tmp/catplay_c2a')
        installed['/usr/bin/catplay_c2a']={'symlink':'/tmp/catplay_c2a'}
        image=args.output/'rootfs.erofs'
        subprocess.run([str(args.erofs_tools/'mkfs.erofs'),'-z','lz4hc,12','-Ededupe,fragments,force-inode-compact',str(image),str(tree)],check=True)
        subprocess.run([str(args.erofs_tools/'fsck.erofs'),str(image)],check=True)
    if not 0<image.stat().st_size<=CAPACITIES['rootfs.erofs'] or image.stat().st_size%4096:
        raise ValueError('Temporary rootfs must fit the existing aligned initrd/NOR window')
    flat=subprocess.check_output([str(args.dtc),'-q','-I','dtb','-O','dts',str(args.base_artifacts/'board.dtb')],text=True)
    flat,count=re.subn(r'linux,initrd-end\s*=\s*<0x[0-9a-fA-F]+>;',f'linux,initrd-end = <0x{INITRD_START+image.stat().st_size:x}>;',flat)
    if count!=1: raise ValueError('Expected exactly one initrd-end in the verified DTB')
    (args.output/'board.dts').write_text(flat)
    subprocess.run([str(args.dtc),'-q','-I','dts','-O','dtb','-o',str(args.output/'board.dtb'),str(args.output/'board.dts')],check=True)
    shutil.copyfile(args.base_artifacts/'zImage',args.output/'zImage')
    shutil.copyfile(args.base_artifacts/'packages.manifest',args.output/'base-packages.manifest')
    overlay={**base,'build_system':'Temporary offline RAM runtime overlay; not a Yocto product build',
             'temporary_ram_runtime':True,'business_application':None,'device_written':False,'whole_nor_image':False,
             'base_artifact_images':base['images'],'runtime_files':installed,
             'application_payload':'Separately stage /tmp/catplay_c2a after RAM boot; start through p2l-app',
             'package_manifest':{'file':'base-packages.manifest','sha256':digest(args.output/'base-packages.manifest'),
                                 'bytes':(args.output/'base-packages.manifest').stat().st_size,'applies_to':'Historical base only; not a new Yocto package inventory'},
             'initrd_start':hex(INITRD_START),'initrd_end':hex(INITRD_START+image.stat().st_size),'images':{}}
    for name,capacity in CAPACITIES.items():
        path=args.output/name
        if not 0<path.stat().st_size<=capacity: raise ValueError(f'RAM artifact exceeds its slot: {name}')
        overlay['images'][name]={'bytes':path.stat().st_size,'capacity':capacity,'sha256':digest(path)}
    (args.output/'p2l-base-manifest.json').write_text(json.dumps(overlay,indent=2)+'\n')
    print(json.dumps({'output':str(args.output),'images':overlay['images'],'initrd_end':overlay['initrd_end'],'device_written':False},indent=2))

if __name__=='__main__':main()
