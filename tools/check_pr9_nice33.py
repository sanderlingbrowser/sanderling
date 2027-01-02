"""Verify that the product changes only the compiler's priority in both page workloads."""
from collections import Counter
import json
from pathlib import Path
import sys

rows = [json.loads(line) for line in Path(sys.argv[1]).read_text().splitlines()]
visits = Counter()
for row in rows:
    label = row["label"]
    primary = set()
    compilers = set()
    for sample in row["samples"]:
        for name, cpu, wait, slices, nice in sample["threads"].values():
            if name == "Machine code":
                compilers.add(nice)
            elif name.startswith("Script#"):
                primary.add(nice)
    if len(primary) != 1 or compilers != {min(next(iter(primary)) + (3 if label=="r" else 0),19)}:
        raise ValueError((row["page"],label,primary,compilers))
    visits[row["page"],label] += 1
if visits != {(page,label):6 for page in ("pricing","reports") for label in ("p","r")}:
    raise ValueError(visits)
print("Verified thread priorities on all 24 checked navigations.")
