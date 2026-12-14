#!/usr/bin/env python3
"""Stage LY2872's native RTL firmware from its verified factory customer backup."""

import argparse
import hashlib
import json
import logging
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--factory-customer", type=Path, required=True)
    parser.add_argument("--sha256", required=True)
    args = parser.parse_args()
    digest = hashlib.sha256(args.factory_customer.read_bytes()).hexdigest()
    if digest != args.sha256:
        raise ValueError(f"Factory customer checksum mismatch: {digest}, expected {args.sha256}")
    stage = ROOT / "build/yocto-stage/ly2872"
    destination = stage / "firmware/rtl_bt"
    destination.mkdir(parents=True, exist_ok=True)
    manifest = {"board": "LY2872", "factory_customer_sha256": digest, "files": {}}
    with tempfile.TemporaryDirectory(prefix="p2l-native-firmware-") as temporary:
        extracted = Path(temporary) / "customer"
        subprocess.run(["unsquashfs", "-no-progress", "-d", str(extracted), str(args.factory_customer), "firmware/rtlbt"], check=True)
        for name in ("rtl8723fs_fw", "rtl8723fs_config"):
            source = extracted / "firmware/rtlbt" / name
            target = destination / (name + ".bin")
            content = source.read_bytes()
            if not content:
                raise ValueError(f"Empty native firmware file: {source}")
            shutil.copyfile(source, target)
            manifest["files"][str(target.relative_to(stage))] = {"bytes": len(content), "sha256": hashlib.sha256(content).hexdigest()}
    shutil.copyfile(ROOT / "yocto/boards/ly2872/radio-start", stage / "radio-start")
    (stage / "radio-start").chmod(0o755)
    (stage / "native-firmware.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO, format="%(levelname)s: %(message)s")
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError):
        logging.exception("Staging native LY2872 firmware failed")
        raise
