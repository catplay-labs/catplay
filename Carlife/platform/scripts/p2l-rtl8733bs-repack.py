#!/usr/bin/env python3
"""Measure an offline RTL-only candidate against a verified full P2L EROFS."""

import argparse
import hashlib
import json
import logging
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile

CAPACITY = 0xA80000
MKFS_OPTIONS = ["-T", "1302044400", "-z", "lz4hc,12", "-C131072", "-Ededupe,fragments,force-inode-compact"]


def run(*args):
    logging.info("Running %s", " ".join(map(str, args)))
    subprocess.run(list(map(str, args)), check=True)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def artifact(path):
    return {"bytes": path.stat().st_size, "sha256": digest(path)}


def inventory(root):
    entries = {}
    for path in sorted(root.rglob("*")):
        metadata = path.lstat()
        entry = {"mode": metadata.st_mode, "uid": metadata.st_uid, "gid": metadata.st_gid,
                 "xattrs": {name: os.getxattr(path, name, follow_symlinks=False).hex()
                            for name in os.listxattr(path, follow_symlinks=False)}}
        if stat.S_ISREG(metadata.st_mode):
            entry["sha256"] = digest(path)
        elif stat.S_ISLNK(metadata.st_mode):
            entry["target"] = str(path.readlink())
        elif stat.S_ISCHR(metadata.st_mode) or stat.S_ISBLK(metadata.st_mode):
            entry["rdev"] = metadata.st_rdev
        entries[path.relative_to(root).as_posix()] = entry
    return entries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-rootfs", type=Path, required=True)
    parser.add_argument("--base-sha256", required=True)
    parser.add_argument("--module", type=Path, required=True, help="Already stripped candidate KO")
    parser.add_argument("--erofs-tools", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="New directory; existing output is refused")
    args = parser.parse_args()
    if os.geteuid() != 0:
        raise ValueError("Run as container root to preserve ownership, permissions and xattrs")
    if digest(args.base_rootfs) != args.base_sha256:
        raise ValueError("Base EROFS checksum does not match the selected reference")
    args.output.mkdir(parents=True, exist_ok=False)
    info = lambda field, path: subprocess.check_output(["modinfo", "-F", field, str(path)], text=True).strip()
    vermagic = info("vermagic", args.module)
    release = vermagic.split()[0]
    module_path = Path("lib/modules") / release / "updates/8733bs.ko"
    # Use the container Linux filesystem so host bind-mount metadata cannot alter EROFS layout.
    with tempfile.TemporaryDirectory(prefix="rtl-repack-") as temporary:
        tree = Path(temporary) / "root"
        run(args.erofs_tools / "fsck.erofs", "--preserve", "--xattrs", "--extract=" + str(tree), args.base_rootfs)
        old_module = tree / module_path
        if info("vermagic", old_module) != vermagic:
            raise ValueError("Candidate vermagic differs from the full reference root")
        before = inventory(tree)
        old_artifact = artifact(old_module)
        old_version = info("version", old_module)
        hints = args.output / "compress-hints"
        hints.write_text("131072 0 .*\n")
        mkfs_options = [*MKFS_OPTIONS, "--compress-hints=" + str(hints)]
        baseline = args.output / "baseline-repacked.erofs"
        run(args.erofs_tools / "mkfs.erofs", *mkfs_options, baseline, tree)
        if baseline.stat().st_size != args.base_rootfs.stat().st_size:
            raise ValueError("Same-parameter baseline size differs; do not attribute the layout delta to RTL")
        shutil.copyfile(args.module, old_module)
        run("depmod", "-b", tree, release)
        after = inventory(tree)
        changes = sorted(name for name in before.keys() | after.keys() if before.get(name) != after.get(name))
        index_dir = module_path.parent.parent
        for name in changes:
            path = Path(name)
            if path != module_path and not (path.parent == index_dir and path.name.startswith("modules.")):
                raise ValueError(f"Unexpected root filesystem change: {name}")
        candidate = args.output / "rootfs.erofs"
        run(args.erofs_tools / "mkfs.erofs", *mkfs_options, candidate, tree)
        run(args.erofs_tools / "fsck.erofs", candidate)
        decoded = Path(temporary) / "decoded"
        run(args.erofs_tools / "fsck.erofs", "--preserve", "--xattrs", "--extract=" + str(decoded), candidate)
        if inventory(decoded) != after:
            raise ValueError("Repacked candidate content or metadata differs after EROFS round trip")
        report = {"kind": "Offline RTL-only repack; not a Yocto product build", "device_accessed": False,
                  "embedded_manifests": "Unchanged historical baseline; this report describes the candidate",
                  "mkfs_version": subprocess.check_output([str(args.erofs_tools / "mkfs.erofs"), "--version"], text=True).strip(),
                  "mkfs_options": mkfs_options, "base": artifact(args.base_rootfs), "baseline_repacked": artifact(baseline),
                  "old_module": {**old_artifact, "version": old_version},
                  "candidate_module": {**artifact(args.module), "version": info("version", args.module), "vermagic": vermagic},
                  "candidate_rootfs": artifact(candidate), "capacity": CAPACITY,
                  "remaining_bytes": CAPACITY - candidate.stat().st_size,
                  "delta_bytes": candidate.stat().st_size - baseline.stat().st_size,
                  "changed_paths": changes, "all_other_content_permissions_ownership_xattrs_unchanged": True,
                  "erofs_full_decode_and_round_trip": "passed"}
        (args.output / "measurement.json").write_text(json.dumps(report, indent=2) + "\n")
        if candidate.stat().st_size > CAPACITY:
            raise ValueError("Candidate exceeds the existing rootfs slot; see measurement.json")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError):
        logging.exception("Offline RTL-only image measurement failed")
        raise
