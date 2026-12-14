#!/usr/bin/env python3
"""Prepare the pinned upstream Yocto layers through the host gh CLI."""

import argparse
import hashlib
import json
import logging
from pathlib import Path
import subprocess
import tempfile
import urllib.request

ROOT = Path(__file__).resolve().parents[1]


def prepare(spec, destination, verify_only):
    archive = ROOT / "build/yocto-bootstrap" / f"{spec['name']}-{spec['revision']}.tar.gz"
    if not archive.exists():
        if verify_only:
            raise FileNotFoundError(archive)
        archive.parent.mkdir(parents=True, exist_ok=True)
        partial = archive.with_suffix(".part")
        with partial.open("wb") as output:
            subprocess.run(["gh", "api", f"repos/{spec['repository']}/tarball/{spec['revision']}"], stdout=output, check=True)
        if hashlib.sha256(partial.read_bytes()).hexdigest() != spec["sha256"]:
            raise ValueError(f"Downloaded archive checksum mismatch: {partial}")
        partial.replace(archive)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != spec["sha256"]:
        raise ValueError(f"Archive checksum mismatch: {archive}")
    if not destination.exists() or not any(destination.iterdir()):
        if verify_only:
            raise FileNotFoundError(f"Extracted layer missing: {destination}")
        destination.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=destination.parent, prefix="yocto-source-") as temporary:
            extracted = Path(temporary) / "source"
            extracted.mkdir()
            subprocess.run(["tar", "-xzf", str(archive), "-C", str(extracted), "--strip-components=1"], check=True)
            if destination.exists():
                destination.rmdir()
            extracted.rename(destination)
    logging.info("Verified %s at %s", spec["revision"], destination)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify-only", action="store_true")
    args = parser.parse_args()
    lock = json.loads((ROOT / "yocto/p2l-sources.lock.json").read_text())
    firmware = ROOT / "build/src/catplay-firmware"
    prepare(lock["firmware"], firmware, args.verify_only)
    for spec in lock["layers"]:
        prepare(spec, firmware / spec["name"], args.verify_only)
    prepare(lock["catplay"], ROOT / "build/src/catplay-upstream", args.verify_only)
    for spec in lock["external"]:
        path = ROOT / spec["path"]
        if not path.exists():
            if args.verify_only:
                raise FileNotFoundError(path)
            path.parent.mkdir(parents=True, exist_ok=True)
            partial = path.with_suffix(path.suffix + ".part")
            with partial.open("wb") as output:
                if "github_repository" in spec:
                    subprocess.run(["gh", "api", f"repos/{spec['github_repository']}/tarball/{spec['revision']}"], stdout=output, check=True)
                else:
                    with urllib.request.urlopen(spec["url"], timeout=120) as response:
                        while chunk := response.read(1024 * 1024):
                            output.write(chunk)
            if hashlib.sha256(partial.read_bytes()).hexdigest() != spec["sha256"]:
                raise ValueError(f"Downloaded archive checksum mismatch: {partial}")
            partial.replace(path)
        if hashlib.sha256(path.read_bytes()).hexdigest() != spec["sha256"]:
            raise ValueError(f"External kernel/driver archive checksum mismatch: {path}")


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError):
        logging.exception("Preparing the pinned Yocto source tree failed")
        raise
