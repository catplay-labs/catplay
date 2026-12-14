#!/usr/bin/env python3
"""Snapshot application source, excluding platform/cache trees; never modify the source checkout."""
import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tomllib

EXCLUDED_PARTS = {'.git', 'target', 'build', 'out', 'node_modules', '__pycache__', '.cache'}

def included(name):
    path=Path(name)
    return not (path.is_absolute() or '..' in path.parts or EXCLUDED_PARTS.intersection(path.parts)
                or path.parts[:2]==('Carlife','platform'))

def git_output(root,*args):
    return subprocess.check_output(['git','-C',str(root),*args])

def source_paths(root,working_tree):
    if working_tree:
        actual=Path(git_output(root,'rev-parse','--show-toplevel').decode().strip()).resolve()
        if actual!=root: raise ValueError(f'Application source must be the Git root: {root}')
        workspace=tomllib.loads((root/'Cargo.toml').read_text())['workspace']['members']
        # Tracked assets/notices remain included; new source files are restricted to workspace members.
        tracked=git_output(root,'ls-files','-z','--cached').split(b'\0')
        untracked=git_output(root,'ls-files','-z','--others','--exclude-standard','--',*workspace,'Carlife').split(b'\0')
        deleted=set(git_output(root,'ls-files','-z','--deleted').split(b'\0'))
        paths={item.decode() for item in tracked+untracked if item and item not in deleted}
        revision=git_output(root,'rev-parse','HEAD').decode().strip()
    else:
        paths={str(path.relative_to(root)) for path in root.rglob('*') if path.is_symlink() or path.is_file()}
        revision=None
    selected=sorted(path for path in paths if included(path))
    for required in ('Cargo.toml','Cargo.lock'):
        if required not in selected: raise ValueError(f'{required} is required in source snapshot: {root}')
    return selected,revision

def snapshot(root,output,manifest,working_tree):
    root=Path(root).resolve();output=Path(output);manifest=Path(manifest)
    names,revision=source_paths(root,working_tree)
    output.parent.mkdir(parents=True,exist_ok=True);manifest.parent.mkdir(parents=True,exist_ok=True)
    temporary=output.with_name(output.name+'.new')
    files=[]
    with temporary.open('wb') as raw, gzip.GzipFile(filename='',mode='wb',fileobj=raw,mtime=0) as compressed, tarfile.open(fileobj=compressed,mode='w|',format=tarfile.PAX_FORMAT) as archive:
        for name in names:
            path=root/name
            info=tarfile.TarInfo(name);info.mtime=0;info.uid=info.gid=0
            if path.is_symlink():
                target=path.readlink()
                resolved=path.resolve(strict=True)
                if target.is_absolute() or not resolved.is_relative_to(root) or not included(str(resolved.relative_to(root))):
                    raise ValueError(f'Source symlink escapes allowed tree: {name} -> {target}')
                data=str(target).encode();info.type=tarfile.SYMTYPE;info.linkname=str(target);info.mode=0o777
                archive.addfile(info)
                kind='symlink'
            else:
                if not path.is_file(): raise ValueError(f'Source file missing or unsupported submodule: {name}')
                data=path.read_bytes();info.size=len(data);info.mode=0o755 if path.stat().st_mode&0o111 else 0o644
                archive.addfile(info,io.BytesIO(data));kind='file'
            files.append({'path':name,'kind':kind,'mode':info.mode,'sha256':hashlib.sha256(data).hexdigest()})
    temporary.replace(output)
    fingerprint=hashlib.sha256(json.dumps(files,sort_keys=True,separators=(',',':')).encode()).hexdigest()
    record={'snapshot_kind':'git-working-tree' if working_tree else 'verified-upstream-archive',
            'git_head':revision,'source_fingerprint_sha256':fingerprint,'files':files,
            'archive_sha256':hashlib.sha256(output.read_bytes()).hexdigest()}
    manifest.write_text(json.dumps(record,indent=2)+'\n')
    return record

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    source=parser.add_mutually_exclusive_group(required=True)
    source.add_argument('--git-root',type=Path);source.add_argument('--archive-root',type=Path)
    parser.add_argument('--output',type=Path,required=True);parser.add_argument('--manifest',type=Path,required=True)
    args=parser.parse_args()
    record=snapshot(args.git_root or args.archive_root,args.output,args.manifest,args.git_root is not None)
    print(f"Source snapshot {record['source_fingerprint_sha256']} ({len(record['files'])} files) -> {args.output}")

if __name__=='__main__': main()
