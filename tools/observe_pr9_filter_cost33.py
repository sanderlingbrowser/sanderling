"""Bound filter work by turning off the existing option on the unchanged, ad-free pages."""
import hashlib
from http.server import HTTPServer
import json
import math
import os
from pathlib import Path
import shutil
from statistics import mean, median, stdev
import subprocess
import sys
import threading
import time
from zipfile import ZipFile

import bench_engine
from bench_jit import Page
from bench_release_variants import stage_binaries
from bench_speedometer import Browser, require
from bench_targeted import rgb_frame


OUT = Path("results")
APPS = {k: Path("engines", k, "sanderling").resolve() for k in ("W", "3", "P")}
HASHES = {"W": "3950059e83441a9f2bad4223b75efb2b973ddc3117cc8ac8a24eca77f0b045c6",
          "3": "15c88771a7751cea666f944a4a5e81a75e6630afba2b104617c286f77e4de0d9",
          "P": "2f9ca132b4b0d8952b9ba31e3785de5b12d93ea0cfafba3fff8d053e75925c59"}
FIXTURES = {"pricing": "10fc2b7c6aa5a4ff9ec836329adee49843a5e95c4159e98ab8542c9fce320b90",
            "reports": "f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb"}
CASES = ["W-default", "W-allow", "3-default", "3-allow", "P-default", "P-allow"]
BASE_ORDER = (0, 1, 5, 2, 4, 3)
BLOCKS = 12


def sha(file):
    with Path(file).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def save(path, obj):
    path.write_text(json.dumps(obj, indent=2))


def stage():
    OUT.mkdir()
    spec = json.loads(Path("harness/tools/linux-pr9-merge33.json").read_text())
    spec["builds"] = {k: spec["builds"][k] for k in ("W", "3")}
    stage_binaries(spec, {k: APPS[k] for k in spec["builds"]})
    with Path("plain.zip").open("wb") as archive:
        subprocess.run(["gh", "api", "repos/sanderlingbrowser/sanderling/actions/artifacts/18452111205/zip"],
                       stdout=archive, check=True)
    require(sha("plain.zip") == "ad3b4188592b065ecd536d8689a8b8c66372be9b2f3daf9c7f9e9c19655ddc92", "Plain package digest")
    parent = APPS["P"].parent
    parent.mkdir(parents=True)
    with ZipFile("plain.zip") as archive:
        require(archive.read("revision.txt").decode().strip() == "4718ab0cd35b6c95b354b792460b8c771018e6a8", "Plain revision")
        require(archive.read("builds.sha256").decode().split() == [HASHES["P"], "sanderling"], "Plain binary manifest")
        for name in ("revision.txt", "resource-tree.txt", "inputs.sha256", "builds.sha256"):
            (OUT / ("P-" + name)).write_bytes(archive.read(name))
        with archive.open("sanderling") as src, APPS["P"].open("wb") as dest:
            shutil.copyfileobj(src, dest)
    APPS["P"].chmod(0o755)
    shutil.copytree("base/lists", parent / "lists")
    (parent / "extensions").mkdir()
    shutil.copyfile("base/packaging/extensions.txt", parent / "extensions/README.txt")
    require({k: sha(p) for k, p in APPS.items()} == HASHES, "Binary digest mismatch")
    resources = {}
    for k, app in APPS.items():
        resources[k] = {str(p.relative_to(app.parent)): sha(p)
                        for folder in ("lists", "extensions") for p in (app.parent / folder).rglob("*") if p.is_file()}
        require(bool(resources[k]), f"Missing runtime resources for {k}")
    save(OUT / "resource-digests.json", resources)


def args(case):
    label, choice = case.split("-")
    return APPS[label], (["--allow-ads"] if choice == "allow" else [])


def measure(case, url, page, expected):
    exe, options = args(case)
    start = time.perf_counter_ns()
    visit = subprocess.run([exe, "--measure", *options, url], capture_output=True, text=True,
                           timeout=55, check=True)
    wall = (time.perf_counter_ns() - start) / 1e6
    require("panicked at" not in visit.stderr, visit.stderr[-1000:])
    lines = [json.loads(s) for s in visit.stdout.splitlines() if s.lstrip().startswith("{")]
    require(len(lines) == 1 and lines[0]["url"] == url, str(lines))
    title = json.loads(lines[0]["title"])
    require([value for _, value in title] == expected and all(t > 0 for t, _ in title), str(title))
    result = dict(load=lines[0]["load_ms"], wall=wall)
    if page == "pricing":
        result.update(cold=title[0][0], warm=title[1][0])
    else:
        result["aggregation"] = title[0][0]
    return dict(case=case, metrics=result, result=[v for _, v in title], measurement=lines[0])


def parity(case, url, expected, page):
    exe, options = args(case)
    path = OUT / f"geometry-{case}-{page}.json"
    with (OUT / f"{case}-{page}.log").open("w") as err, subprocess.Popen(
            [exe, "--mcp", "--show", *options], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=err, text=True, encoding="utf8") as child:
        try:
            browser = Browser(child)
            browser.call("open", url=url)
            browser.viewport = browser.evaluate("[innerWidth, innerHeight, devicePixelRatio]")
            require(browser.viewport == [1280, 900, 1], str(browser.viewport))
            browser.check_focus()
            state = browser.evaluate("""(() => ({values:JSON.parse(document.title).map(x=>x[1]),
              geometry:Array.from(document.querySelectorAll('*'), el => {
                const r=el.getBoundingClientRect();return [el.localName,r.x,r.y,r.width,r.height]
              })}))()""")
            require(state["values"] == expected, str(state))
            require(any(el[0] == "html" and el[3] == 1280 for el in state["geometry"]), str(state))
            time.sleep(.6)
            pixels = rgb_frame(1280, 900)
            time.sleep(.3)
            require(pixels == rgb_frame(1280, 900) and len(pixels) == 1280 * 900 * 3, "Frame changed")
            state["rgb_sha256"] = hashlib.sha256(pixels).hexdigest()
            save(path, state)
            return state
        finally:
            child.stdin.close()
            require(child.wait(timeout=30) == 0, "MCP browser failed")


def collect(worker, phase):
    fixtures = {name: bench_engine.workload(name) for name in FIXTURES}
    require({name: hashlib.sha256(row[0]).hexdigest() for name,row in fixtures.items()} == FIXTURES, "Original page digest")
    orders = []
    with HTTPServer(("127.0.0.1", 0), Page) as server:
        server.pages = {"/" + name: row[0] for name, row in fixtures.items()}
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            if phase == "parity":
                for page, (_, _, expected) in fixtures.items():
                    url = f"http://127.0.0.1:{server.server_port}/{page}"
                    states = [parity(case, url, expected, page) for case in CASES]
                    require(all(s == states[0] for s in states), f"Geometry or full frame differs on {page}")
                return
            for block in range(BLOCKS):
                rows = []
                for index in range(6):
                    for page_index, page in enumerate(("pricing", "reports") if (worker + block + index) % 2
                                                       else ("reports", "pricing")):
                        # Independent balanced orders for each page.
                        shift = (block + 3 * (worker - 1) + 2 * (page == "reports")) % 6
                        case = CASES[(BASE_ORDER[index] + shift) % 6]
                        url = f"http://127.0.0.1:{server.server_port}/{page}"
                        result = measure(case, url, page, fixtures[page][2])
                        rows.append(dict(block=block, index=index, page=page, **result))
                orders.extend(rows)
                print(f"Host {worker}: {block+1}/{BLOCKS} complete", flush=True)
        finally:
            server.shutdown()
    save(OUT / f"filter-worker-{worker}.json", dict(worker=worker, run=os.environ["GITHUB_RUN_ID"],
         host=os.uname().nodename, hashes=HASHES, fixtures=FIXTURES, visits=orders))


def review(directory):
    paths = sorted(Path(directory).rglob("filter-worker-*.json"))
    workers = [json.loads(p.read_text()) for p in paths]
    require([w["worker"] for w in workers] == [1, 2] and len({w["run"] for w in workers}) == 1, "Missing workers")
    for w in workers:
        require(len(w["visits"]) == len(CASES)*2*BLOCKS and w["hashes"] == HASHES, "Incomplete visits or wrong build")
    rows = []
    pairs = [(k+"-allow", k+"-default") for k in APPS]
    pairs += [(a, b) for b in ("W-default", "3-default") for a in ("P-default", "P-allow")]
    for page, metrics in (("pricing", ("load", "cold", "warm", "wall")), ("reports", ("load", "aggregation", "wall"))):
        for metric in metrics:
            for test, control in pairs:
                host_summaries = []
                for worker in workers:
                    paired, left, right = [], [], []
                    for b in range(BLOCKS):
                        visit = {v["case"]:v["metrics"][metric] for v in worker["visits"] if v["page"]==page and v["block"]==b}
                        require(set(visit) == set(CASES), "Unbalanced block")
                        left.append(visit[test]); right.append(visit[control])
                        paired.append(math.log(visit[test] / visit[control]))
                    host_summaries.append(dict(worker=worker["worker"], test_ms=median(left), control_ms=median(right),
                                               delta_pct=math.expm1(mean(paired))*100, log_ratio=mean(paired)))
                ratios = [host["log_ratio"] for host in host_summaries]
                center = mean(ratios)
                radius = 12.706204736 * stdev(ratios) / math.sqrt(len(ratios))
                rows.append(dict(page=page, metric=metric, test=test, control=control, hosts=host_summaries,
                                 delta_pct=100*math.expm1(center), low_pct=100*math.expm1(center-radius),
                                 high_pct=100*math.expm1(center+radius)))
    save(Path(directory) / "filter-cost.json", rows)


if __name__ == "__main__":
    require(os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted", "Hosted Linux only.")
    if sys.argv[1] == "stage":
        stage()
    elif sys.argv[1] == "review":
        review(sys.argv[2])
    else:
        collect(int(sys.argv[2]), sys.argv[1])
