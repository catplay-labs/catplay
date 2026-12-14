#!/usr/bin/env python3
"""Regenerate the single-weight connection font using fonttools 4.60.2."""
import argparse
import hashlib
from pathlib import Path
from fontTools import subset
from fontTools.ttLib import TTFont

SOURCE_SHA256 = "2c76254f6fc379fddfce0a7e84fb5385bb135d3e399294f6eeb6680d0365b74b"
root = Path(__file__).resolve().parents[1]
p = argparse.ArgumentParser()
p.add_argument("source", type=Path)
p.add_argument("--name", action="append", default=[], help="additional real Bluetooth broadcast name")
a = p.parse_args()
if hashlib.sha256(a.source.read_bytes()).hexdigest() != SOURCE_SHA256:
    p.error("Unexpected source font revision")
corpus = (root / "tests/connection_copy.txt").read_text(encoding="utf-8")
characters = set("".join(corpus.splitlines()) + "…" + "".join(map(chr, range(32, 127))))
for name in a.name:
    characters.update(name)
font = TTFont(a.source, recalcTimestamp=False)
missing = characters - set(map(chr, font.getBestCmap()))
if missing:
    p.error(f"Source font lacks {missing}")
options = subset.Options()
options.recalc_timestamp = False
options.name_IDs = [0, 1, 2, 3, 4, 5, 6, 13, 14]
subsetter = subset.Subsetter(options=options)
subsetter.populate(unicodes=sorted(map(ord, characters)))
subsetter.subset(font)
# Modified font gets its own family/PostScript names under the OFL.
replacements = {
    1: "P2L Connection UI",
    3: "P2LConnectionUI-v12-Regular",
    4: "P2L Connection UI Regular",
    6: "P2LConnectionUI-Regular",
}
for record in font["name"].names:
    if record.nameID in replacements:
        record.string = replacements[record.nameID].encode(record.getEncoding())
cff = font["CFF "].cff
cff.fontNames = [replacements[6]]
cff.topDictIndex[0].FullName = replacements[4]
cff.topDictIndex[0].FamilyName = replacements[1]
font.save(root / "assets/ConnectionUI-Regular.otf")
(root / "assets/characters.txt").write_text("".join(sorted(characters)) + "\n", encoding="utf-8")
print(f"{len(characters)} characters, {(root / 'assets/ConnectionUI-Regular.otf').stat().st_size} bytes")
