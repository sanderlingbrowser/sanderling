from collections import Counter
from pathlib import Path
import json

def values(path):
    data = {"opcodes": Counter(), "dispatches": 0}
    for row in (path / "counts.tsv").read_text().splitlines():
        pc, op, count = row.split()
        data["opcodes"][op] += int(count)
        data["dispatches"] += int(count)
    data["instructions"] = {mode: len((path / (mode + ".tsv")).read_text().splitlines())
                            for mode in ("eager-omit", "lazy-omit", "eager-record", "lazy-record")}
    return data

old, new = Path("baseline"), Path("candidate")
for name in ("input.js", "page.sha256", "title.json", "eager-record.tsv", "eager-record.code", "lazy-record.tsv", "lazy-record.code"):
    assert (old / name).read_bytes() == (new / name).read_bytes(), name
a, b = values(old), values(new)
assert a["instructions"]["eager-omit"] == 113, a
assert b["dispatches"] < a["dispatches"]
for mode in ("eager-omit", "lazy-omit"):
    assert b["instructions"][mode] < a["instructions"][mode]
receipt = {"baseline": a, "candidate": b, "saved": a["dispatches"] - b["dispatches"],
           "per-record": (a["dispatches"] - b["dispatches"]) / 6000,
           "percent": (b["dispatches"] / a["dispatches"] - 1) * 100}
print(json.dumps(receipt, indent=2))
Path("summary.json").write_text(json.dumps(receipt, indent=2) + "\n")
