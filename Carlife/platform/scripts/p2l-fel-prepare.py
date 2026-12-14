#!/usr/bin/env python3
"""Prepare a RAM DDR initializer from xfel and this board's saved Boot0.

No device is accessed. xfel's V851 payload stores its 32 DRAM parameters at
offset 0x38; use the matching Boot0 values rather than an assumed DDR profile.
"""

import argparse
import hashlib
import json
from pathlib import Path
import re
import struct

XFEL_REVISION = "e6d70013823c4c625fd8acc6b2756872f88b7c1e"
XFEL_CHIP_SHA256 = "9964be0a6c1d9428145710e5da50c52d417ffa44c38f4dde417bbddf3db411cf"


def prepare(factory, expected_factory_sha256, chip_source, output):
    flash = factory.read_bytes()
    if len(flash) != 0x1000000:
        raise ValueError(f"{factory}: expected a complete 16 MiB backup")
    if hashlib.sha256(flash).hexdigest() != expected_factory_sha256:
        raise ValueError(f"{factory}: factory SHA256 does not match")
    if flash[4:12] != b"eGON.BT0" or struct.unpack_from("<I", flash, 16)[0] != 0x9000:
        raise ValueError(f"{factory}: expected the measured V851S Boot0 format")
    boot0 = bytearray(flash[:0x9000])
    stored = struct.unpack_from("<I", boot0, 12)[0]
    struct.pack_into("<I", boot0, 12, 0x5F0A6C39)
    if sum(struct.unpack("<9216I", boot0)) & 0xFFFFFFFF != stored:
        raise ValueError(f"{factory}: invalid Boot0 checksum")
    parameters = flash[0x38:0xB8]
    values = struct.unpack("<32I", parameters)
    if values[0] != 528 or values[1] != 2 or values[5] >> 16 != 64:
        raise ValueError("This RAM initializer is validated only for the saved 528 MHz / DDR2 / 64 MiB parameter format")
    source = chip_source.read_bytes()
    if hashlib.sha256(source).hexdigest() != XFEL_CHIP_SHA256:
        raise ValueError(f"{chip_source}: expected unmodified xfel {XFEL_REVISION} chips/v851_v853.c")
    match = re.search(rb"static const uint8_t ddr_payload\[\] = \{(.*?)\n\s*\};", source, re.S)
    if match is None:
        raise ValueError(f"{chip_source}: V851 DDR payload was not found")
    payload = bytearray(int(byte, 16) for byte in re.findall(rb"0x([0-9a-fA-F]{2})\b", match[1]))
    if not 0xB8 < len(payload) < 0x18000:
        raise ValueError(f"Unexpected DDR payload size {len(payload)}")
    payload[0x38:0xB8] = parameters
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_bytes(payload)
    metadata = {
        "xfel_revision": XFEL_REVISION,
        "xfel_chip_sha256": XFEL_CHIP_SHA256,
        "factory_sha256": expected_factory_sha256,
        "ddr_payload_sha256": hashlib.sha256(payload).hexdigest(),
        "dram_clock_mhz": values[0],
        "dram_type": values[1],
        "dram_size_mib": values[5] >> 16,
        "load_address": "0x28000",
        "device_accessed": False,
    }
    output.with_suffix(".json").write_text(json.dumps(metadata, indent=2) + "\n")
    return metadata


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--factory", type=Path, required=True)
    parser.add_argument("--factory-sha256", required=True)
    parser.add_argument("--xfel-chip-source", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(prepare(args.factory, args.factory_sha256, args.xfel_chip_source, args.output), indent=2))


if __name__ == "__main__":
    main()
