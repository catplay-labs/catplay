#!/usr/bin/env python3
"""Decode the SRAM page read at 0x3c000 after a RAM-test watchdog reset."""

import argparse
from pathlib import Path
import struct


def decode(data):
    if len(data) != 4096:
        raise ValueError(f"Expected one 4096-byte SRAM page, got {len(data)}")
    magic, position, total, version = struct.unpack_from("<4I", data)
    if magic != 0x4C325053 or version != 1:
        raise ValueError(f"SRAM console was not initialized: magic={magic:#x}, version={version}")
    payload = data[16:]
    if position >= len(payload):
        raise ValueError(f"Invalid SRAM console write position {position}")
    if total < len(payload):
        if position != total:
            raise ValueError("Inconsistent SRAM console counters")
        text = payload[:total]
    else:
        text = payload[position:] + payload[:position]
    return text.decode("utf-8", errors="replace")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    text = decode(args.input.read_bytes())
    if args.output:
        args.output.write_text(text)
    print(text)


if __name__ == "__main__":
    main()
