#!/usr/bin/env python3
"""Standalone entry point; importing the CLI does not open USB."""
from carlife_host.cli import main

if __name__ == "__main__":
    raise SystemExit(main())
