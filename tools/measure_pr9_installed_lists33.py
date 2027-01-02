"""Measure one installed browser while adding and removing its own filter index."""
import hashlib
from http.server import HTTPServer
import json
import math
import os
from pathlib import Path
from statistics import mean, median, stdev
import subprocess
import sys
import threading
import time

import bench_engine
from bench_jit import Page
from bench_speedometer import require
from observe_pr9_filter_cost33 import FIXTURES
import verify_pr9_filter_image33 as blocking


ELF = "44f7b9f54f038fdd0998c0cccb664a4c1ac49f3bb114f5e5938d813193539cf6"
IMAGE = "89cc579e2df2425cc6da7d765515d55cdabf1f23bf6d1cf1dcf0a61f6b2fb081"
APP = Path("package/sanderling").resolve()
INDEX = APP.parent / "lists/compiled-v1.bin"
SHELF = APP.parent.parent / "held-index"
OUT = Path("results")
BLOCKS = 12
MODES = ("indexed", "raw")


def fingerprint(file):
    with file.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def select(mode):
    # The binary, directory, raw resources and invocation stay identical on every visit.
    if mode == "indexed" and not INDEX.exists():
        SHELF.rename(INDEX)
    if mode == "raw" and INDEX.exists():
        INDEX.rename(SHELF)
    require(INDEX.exists() == (mode == "indexed") and INDEX.exists() != SHELF.exists(), "Index install state")


def run(url, args=None):
    start = time.perf_counter_ns()
    result = subprocess.run(args or [APP, "--measure", url], capture_output=True, text=True, check=True, timeout=60)
    wall = (time.perf_counter_ns() - start) / 1e6
    require("panicked at" not in result.stderr, result.stderr[-1500:])
    rows = [json.loads(line) for line in result.stdout.splitlines() if line.lstrip().startswith("{")]
    require(len(rows) == 1 and rows[0]["url"] == url, str(rows))
    return rows[0], wall


def visit(page, url, expected):
    report, wall = run(url)
    title = json.loads(report["title"])
    values = [value for _, value in title]
    require(values == expected and all(t > 0 for t, _ in title), str(title))
    metrics = dict(load=report["load_ms"], startup=report["startup_ms"],
                   startup_and_load=report["startup_ms"] + report["load_ms"], wall=wall)
    if page == "pricing":
        metrics.update(cold=title[0][0], warm=title[1][0])
    else:
        metrics["aggregation"] = title[0][0]
    require(all(t > 0 for t in metrics.values()), str(metrics))
    return dict(metrics=metrics, answer=values, outcome_sha256=hashlib.sha256(
        json.dumps(values, separators=(",", ":")).encode()).hexdigest(), record=report)


def confirm_blocking():
    checks = []
    with HTTPServer((blocking.HOST, 0), blocking.Page) as server:
        server.hits = []
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            url = f"http://{blocking.HOST}:{server.server_port}/fixture"
            for mode in MODES:
                select(mode)
                server.hits.clear()
                traced = blocking.trace(Path(mode), [APP, "--measure", url])
                row, _ = run(url, traced)
                require(json.loads(row["title"]) == blocking.ANSWERS["bundled"], "Blocked page result")
                blocking.check_hits(server, "bundled")
                checks.append(dict(mode=mode, answer=row["title"], requests=list(server.hits), reader=blocking.reader(mode)))
        finally:
            server.shutdown()
    return checks


def collect(host):
    require(fingerprint(APP) == ELF and fingerprint(INDEX) == IMAGE, "Installed file digest")
    pages = {name: bench_engine.workload(name) for name in FIXTURES}
    require({name: hashlib.sha256(row[0]).hexdigest() for name,row in pages.items()} == FIXTURES, "Page digest")
    rows = []
    with HTTPServer(("127.0.0.1",0),Page) as server:
        server.pages = {"/" + name: row[0] for name,row in pages.items()}
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            # Equalise page-cache conditions. Every measured visit below is a new browser.
            for mode in MODES:
                select(mode)
                for page in pages:
                    visit(page, f"http://127.0.0.1:{server.server_port}/{page}", pages[page][2])
            for block in range(BLOCKS):
                order = ("pricing","reports") if (host+block)%2 else ("reports","pricing")
                for page in order:
                    modes = MODES if (block+host+(page=="pricing"))%2 else tuple(reversed(MODES))
                    for position, mode in enumerate(modes):
                        select(mode)
                        observation = visit(page, f"http://127.0.0.1:{server.server_port}/{page}", pages[page][2])
                        rows.append(dict(block=block, position=position, page=page, mode=mode, **observation))
            select("indexed")
        finally:
            server.shutdown()
    checks = confirm_blocking()
    select("indexed")
    require(fingerprint(APP) == ELF and fingerprint(INDEX) == IMAGE, "Final installed file digest")
    receipt = dict(worker=host, runner=os.uname().nodename, run=os.environ["GITHUB_RUN_ID"],
                   executable=ELF, image=IMAGE, pages=FIXTURES, visits=rows, filtering=checks)
    (OUT/f"paired-worker-{host}.json").write_text(json.dumps(receipt, indent=2))


def review(folder):
    workers = [json.loads(path.read_text()) for path in sorted(folder.rglob("paired-worker-*.json"))]
    require([w["worker"] for w in workers] == [1,2,3] and len({w["run"] for w in workers}) == 1, "Three matched hosts")
    for w in workers:
        require(len(w["visits"]) == 4*BLOCKS and w["executable"] == ELF and w["image"] == IMAGE, "Completeness")
        for page in FIXTURES:
            rows = [row for row in w["visits"] if row["page"] == page]
            require(len({row["outcome_sha256"] for row in rows}) == 1, "Outcome changed between modes")
            require(sum(row["mode"] == "indexed" and row["position"] == 0 for row in rows) == BLOCKS // 2, "Order balance")
    summary=[]
    for page, extras in (("pricing", ("cold","warm")), ("reports", ("aggregation",))):
        for metric in ("load","startup","startup_and_load","wall",*extras):
            hosts=[]
            for w in workers:
                pairs=[]
                for b in range(BLOCKS):
                    select_rows = {row["mode"]:row["metrics"][metric] for row in w["visits"] if row["page"] == page and row["block"] == b}
                    pairs.append([select_rows["indexed"],select_rows["raw"]])
                logratio = mean(math.log(i/r) for i,r in pairs)
                hosts.append(dict(worker=w["worker"], indexed_ms=median(i for i,_ in pairs), raw_ms=median(r for _,r in pairs),
                                  log_ratio=logratio, paired_pct=100*math.expm1(logratio), faster_pairs=sum(i<r for i,r in pairs)))
            estimates = [h["log_ratio"] for h in hosts]
            center=mean(estimates)
            radius=4.30265273*stdev(estimates)/math.sqrt(len(estimates))
            summary.append(dict(page=page,metric=metric,hosts=hosts,paired_pct=100*math.expm1(center),
                                low_pct=100*math.expm1(center-radius),high_pct=100*math.expm1(center+radius)))
    (folder/"paired-index-summary.json").write_text(json.dumps(summary,indent=2))


if __name__=="__main__":
    require(os.environ.get("RUNNER_ENVIRONMENT")=="github-hosted","Hosted GitHub Linux only")
    if sys.argv[1]=="review":
        review(Path(sys.argv[2]))
    else:
        collect(int(sys.argv[1]))
