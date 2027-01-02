"""Report streams for checking how much a timing result depends on repeated input."""
import json
from pathlib import Path

import bench_engine


def batch_pages():
    original, _, expected = bench_engine.workload("reports")
    pages = {"original": original}
    counts = Path(bench_engine.__file__).resolve().parents[1] / "metrics" / "counts.js"
    library = counts.read_text(encoding="utf8").replace("export function ", "function ")
    platforms = ("windows", "macos", "linux")
    for sample in ("repeated", "distinct-spelling", "varied-versions"):
        lines = []
        versions = {}
        for i in range(6000):
            version = f"0.1.0-preview.{i % 10}"
            if sample == "varied-versions" and i % 10 != 7:
                version = f"1.{i // 100}.{i % 100}-preview.1"
            bucket = version if version in versions or len(versions) < 40 else "other"
            versions[bucket] = versions.get(bucket, 0) + 1
            row = dict(daily=True, monthly=i % 6 == 0, new=False, day7=False,
                       day30=False, platform=platforms[i % 3], version=version)
            # Equal-length prefixes distinguish byte reuse from repeated business values.
            prefix = " " * 13
            if sample == "distinct-spelling":
                prefix = "".join("\t" if (i >> bit) & 1 else " " for bit in range(13))
            lines.append(prefix + json.dumps(row, separators=(",", ":")))
        cardinality = len(set(lines))
        assert cardinality == {"repeated":30, "distinct-spelling":6000, "varied-versions":5403}[sample]
        assert versions["0.1.0-preview.7"] == 600
        program = """<!doctype html><meta charset=utf-8><script id=rows type=text/plain>ROWS</script><script>
LIBRARY
const inputs = document.getElementById("rows").textContent.split("\\n");
const started = performance.now();
const totals = emptyDay();
for (const line of inputs) {
    const row = read(line);
    if (row !== null) add(totals, row);
}
const ended = performance.now();
const wanted = VERSIONS;
if (Object.keys(totals.versions).length !== Object.keys(wanted).length ||
    Object.keys(wanted).some(v => totals.versions[v] !== wanted[v]) ||
    totals.new !== 0 || totals.day7 !== 0 || totals.day30 !== 0 ||
    totals.platforms.windows !== 2000 || totals.platforms.macos !== 2000)
    throw Error("incorrect aggregation");
const result = [totals.daily, totals.monthly, totals.platforms.linux, totals.versions["0.1.0-preview.7"]];
document.title = JSON.stringify([[ended-started, result]]);</script>"""
        pages[sample] = (program.replace("const wanted = VERSIONS;", "const wanted = " + json.dumps(versions) + ";")
                         .replace("ROWS", "\n".join(lines)).replace("LIBRARY", library).encode())
    return pages, expected
