"""Print mean user CPU milliseconds per launch in each interval from the hosted navigation receipt ZIP."""
from bisect import bisect_right
from collections import Counter
import csv
import gzip
import hashlib
import json
from pathlib import Path
import re
import sys
from zipfile import ZipFile


def main(path):
    archive = Path(path)
    with archive.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != "4cc883020237cae7f8b322bfd9fe16d99053e7ae140f5515e81715cbcb4ec3b1":
            raise ValueError("different measurement receipt")
    sample = re.compile(r"^\s*(.+?)\s+\d+\s*/\s*\d+\s+(\d+)\.(\d{9}):\s+(?:0x)?[0-9a-fA-F]+\s+.+ \(.*\)$")
    spans = ("before response", "0-40 ms", "40-100 ms", "100-250 ms", "250-750 ms", "after 750 ms")
    counts, visits = Counter(), Counter()
    with ZipFile(archive) as data:
        for path in sorted(data.namelist()):
            if not path.endswith("/visit.json"):
                continue
            meta = json.loads(data.read(path))
            page, label = meta["page"], meta["label"]
            visits[page,label] += 1
            leaves = data.read(path.replace("visit.json","samples.txt.gz"))
            for line in gzip.decompress(leaves).decode(errors="replace").splitlines():
                row = sample.match(line)
                if row:
                    stamp = int(row[2]) * 10**9 + int(row[3]) - meta["response"]
                    span = spans[bisect_right((0,40_000_000,100_000_000,250_000_000,750_000_000), stamp)]
                    counts[page,label,span,row[1].strip()] += 1
        for page, label in visits:
            if visits[page,label] != 6:
                raise ValueError("incomplete schedule")
        period = json.loads(data.read("sampling.json"))["period_ns"] / 1e6
        writer = csv.writer(sys.stdout, lineterminator="\n")
        writer.writerow(("page","response window","thread","PR W CPU ms","merge X CPU ms","X minus W ms"))
        for page in ("pricing", "reports"):
            for span in spans:
                for thread in ("Machine code", "Script#1", "sanderling"):
                    w, x = (counts[page,label,span,thread] * period / visits[page,label] for label in "WX")
                    writer.writerow((page,span,thread,f"{w:.2f}",f"{x:.2f}",f"{x-w:.2f}"))


if __name__ == "__main__":
    main(sys.argv[1])
