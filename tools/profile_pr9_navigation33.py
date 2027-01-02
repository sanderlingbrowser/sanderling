"""Process-tree CPU samples on unmodified business pages. Replay with 'review' beside results/."""
from bisect import bisect_right
from collections import Counter, defaultdict
import gzip
import hashlib
from http.server import HTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
import zipfile

import bench_engine
from bench_jit import Page
from bench_release_variants import stage_binaries
from profile_business27 import LOSS, resolve
from wait_release_build import wait


OUT = Path("results")
SPEC = Path(__file__).with_name("linux-pr9-merge33.json")
PERIOD = 250001
# The page response is the only outside timestamp in the original fixture.
WINDOWS = ("before response", "first 250 ms", "250 to 750 ms", "after 750 ms")
SAMPLE = re.compile(r"^\s*(.+?)\s+(\d+)\s*/\s*(\d+)\s+(\d+)\.(\d{9}):\s+(?:0x)?([0-9a-fA-F]+)\s+(.+) \((.*)\)$")
MAP = re.compile(r"PERF_RECORD_MMAP2?\s+(\d+)/\d+:\s*\[(0x[0-9a-f]+)\((0x[0-9a-f]+)\)\s+@\s+(0x[0-9a-f]+|0)\b.*?\]:\s*(?:[-rwxps]+\s+)?(.*)")


def check(ok, message):
    if not ok:
        raise ValueError(message)


def save(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n")


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def stage(symbols_archive=None):
    OUT.mkdir()
    spec = json.loads(SPEC.read_text())
    spec["builds"] = {k: spec["builds"][k] for k in ("W", "3", "X")}
    build = spec["builds"]["X"]
    artifact = build["artifact"] + "-symbols"
    if symbols_archive is None:
        wait({**build, "artifact": artifact}, "artifact", time.monotonic() + 95 * 60)
    apps = {k: Path("engines", k, "sanderling") for k in spec["builds"]}
    stage_binaries(spec, apps)
    repo = "repos/sanderlingbrowser/sanderling/actions/"
    listing = json.loads(subprocess.check_output(["gh", "api", repo + f"runs/{build['run']}/artifacts?per_page=100"]))
    item, = (a for a in listing["artifacts"] if a["name"] == artifact and not a["expired"])
    check(item["workflow_run"]["id"] == build["run"], "wrong symbol workflow")
    if symbols_archive is not None:
        check(item["id"] == symbols_archive[0] and item["digest"] == "sha256:"+symbols_archive[1], "different archived symbols")
    save(OUT / "symbol-artifact.json", item)
    archive = Path("symbols.zip")
    with archive.open("wb") as out:
        subprocess.run(["gh", "api", repo + f"artifacts/{item['id']}/zip"], stdout=out, check=True)
    check("sha256:" + digest(archive) == item["digest"], "symbol archive digest")
    dest = OUT / "symbols"
    dest.mkdir()
    with zipfile.ZipFile(archive) as data:
        for name in ("identity.json", "nm.txt.xz"):
            (dest / name).write_bytes(data.read(name))
    identity = json.loads((dest / "identity.json").read_text())
    exe = apps["X"]
    check(identity["executable_sha256"] == digest(exe) and identity["revision"] == build["revision"], "symbol identity")
    sections = subprocess.check_output(["objdump", "-h", exe], text=True).splitlines()
    row, = (r for r in map(str.split, sections) if len(r) >= 6 and r[1] == ".text")
    size, vma, offset = (int(row[i], 16) for i in (2, 3, 5))
    with exe.open("rb") as binary:
        binary.seek(offset)
        check(identity["text"] == dict(vma=vma, size=size, sha256=hashlib.sha256(binary.read(size)).hexdigest()), "ELF text section")
    save(dest / "layout.json", dict(offset=offset, size=size, vma=vma, symbols_sha256=digest(dest / "nm.txt.xz")))
    save(OUT / "host.json", {k: os.environ[k] for k in ("GITHUB_SHA", "GITHUB_RUN_ID", "RUNNER_NAME", "ImageVersion")})


def schedule():
    for block in range(6):
        for page in (("pricing", "reports") if block % 2 == 0 else ("reports", "pricing")):
            for label in (("W", "X") if (block + (page == "reports")) % 2 == 0 else ("X", "W")):
                yield block, page, label


def record():
    perf = os.environ["PERF"]
    issued = []
    class Served(Page):
        def do_GET(self):
            if self.path == "/suite":
                issued.append(time.monotonic_ns())
            super().do_GET()

    with HTTPServer(("127.0.0.1", 0), Served) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}/suite"
        for block, page, label in schedule():
            folder = OUT / f"{block}-{page}-{label}"
            folder.mkdir()
            html, names, answers = bench_engine.workload(page)
            server.pages = {"/suite": html}
            issued.clear()
            app = Path("engines", label, "sanderling").resolve()
            # Only perf runs as root. The browser inherits the same display and user identity as the normal driver.
            env = [f"{key}={os.environ[key]}" for key in (
                "PATH", "HOME", "USER", "LOGNAME", "DISPLAY", "XAUTHORITY", "LANG", "XDG_RUNTIME_DIR",
                "DBUS_SESSION_BUS_ADDRESS") if key in os.environ]
            with tempfile.TemporaryDirectory() as temp:
                raw = Path(temp) / "perf.data"
                cmd = ["sudo", "-n", perf, "record", "--clockid", "mono", "-e", "cpu-clock:u", "-c", str(PERIOD),
                       "-o", str(raw), "--", "setpriv", f"--reuid={os.getuid()}", f"--regid={os.getgid()}", "--init-groups",
                       "env", "-i", *env, str(app), "--measure", url]
                with (folder / "record.log").open("wb") as errors:
                    measured = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=errors, timeout=60, check=True)
                measurement = json.loads(measured.stdout)
                times = json.loads(measurement["title"])
                check([value for _, value in times] == answers and len(times) == len(names), f"{page} page answer")
                check(len(issued) == 1 and measurement["url"] == url, "navigation identity")
                check("panicked at" not in (folder / "record.log").read_text(errors="replace"), "browser panic")
                save(folder / "visit.json", dict(block=block, page=page, label=label, response=issued[0],
                     sha256=digest(app), fixture=hashlib.sha256(html).hexdigest(), measurement=measurement, exe=str(app)))
                with (folder / "script.log").open("wb") as errors:
                    script = subprocess.check_output(["sudo", "-n", perf, "script", "--ns", "--no-inline",
                        "--show-mmap-events", "-i", str(raw), "-F", "comm,pid,tid,time,ip,sym,dso"], stderr=errors)
                with gzip.open(folder / "samples.txt.gz", "wb") as out:
                    out.write(script)
            print(folder, len(script), flush=True)
        server.shutdown()


def groups(name):
    lower = name.lower()
    for key, matches in (
        ("JSON", ("::json::", "::json_", "::stringify", "::parse_json")),
        ("regular expression", ("regexp", "regex_", "::regex::", "regress::")),
        ("JIT compiler", ("cranelift_", "j8cranelift::", "regalloc2::", "j8ir::")),
        ("JS frontend", ("j8compiler::", "oxc_")),
        ("JS interpreter", ("j8executor::interp::",)),
        ("JS runtime", ("j8framework::", "j8executor::", "j8builtins::")),
        ("allocator or collector", ("jemalloc", "malloc", "alloc::alloc", "j8gc::", "::gc::")),
        ("layout or graphics", ("layout_", "::layout::", "webrender", "style::", "compositor")),
        ("browser shell", ("sanderling::browser", "sanderling::window")),
    ):
        if any(fragment in lower for fragment in matches):
            return key
    return "other native"


def review():
    symbols = OUT / "symbols"
    layout = json.loads((symbols / "layout.json").read_text())
    check(digest(symbols / "nm.txt.xz") == layout["symbols_sha256"], "native symbol integrity")
    builds = json.loads((OUT / "builds.json").read_text())["hashes"]
    rows, addresses = [], set()
    for block, page, label in schedule():
        folder = OUT / f"{block}-{page}-{label}"
        meta = json.loads((folder / "visit.json").read_text())
        html, _, answers = bench_engine.workload(page)
        check(meta["sha256"] == builds[label] and meta["fixture"] == hashlib.sha256(html).hexdigest()
              and [v for _,v in json.loads(meta["measurement"]["title"])] == answers, "replay input or answer")
        for log in ("record.log", "script.log"):
            check(not LOSS.search((folder / log).read_text(errors="replace")), f"lost samples: {folder}/{log}")
        per_pid = defaultdict(list)
        sampled = 0
        with gzip.open(folder / "samples.txt.gz", "rt", errors="replace") as stream:
            for line in stream:
                if "PERF_RECORD_MMAP" in line:
                    mapped = MAP.search(line.rstrip())
                    if mapped and mapped[5].strip() == meta["exe"]:
                        pid, start, size, offset = [int(mapped[1])] + [int(mapped[i], 16) for i in (2,3,4)]
                        per_pid[pid].append((start, start+size, offset))
                    continue
                m = SAMPLE.match(line.rstrip())
                if not m:
                    continue
                comm, pid, _, sec, nanos, ip, _, dso = m.groups()
                if comm.strip() in ("sudo", "setpriv", "env", "perf"):
                    continue
                diff = int(sec) * 10**9 + int(nanos) - meta["response"]
                window = WINDOWS[bisect_right((0, 250_000_000, 750_000_000), diff)]
                address = None
                ip = int(ip, 16)
                if label == "X" and Path(dso).name == "sanderling":
                    for start, end, offset in reversed(per_pid[int(pid)]):
                        delta = offset + ip - start - layout["offset"]
                        if start <= ip < end and 0 <= delta < layout["size"]:
                            address = layout["vma"] + delta
                            addresses.add(address)
                            break
                rows.append((page, label, block, window, comm.strip(), Path(dso).name, address))
                sampled += 1
        check(sampled > 50, f"insufficient samples: {folder}")
    names = resolve(symbols, addresses, True) if addresses else {}
    totals = Counter()
    funcs = Counter()
    visits = Counter()
    for page, label, block, window, comm, dso, address in rows:
        name = names.get(address, ("",""))[1]
        group = groups(name) if name else ("unresolved executable" if dso == "sanderling" else dso)
        totals[page,label,window,comm,group] += 1
        visits[page,label,block,window,comm] += 1
        if name:
            funcs[page,window,comm,name] += 1
    import csv
    for filename, header, counter in (
        ("threads.csv", ("page","label","block","window","thread","samples"), visits),
        ("groups.csv", ("page","label","window","thread","category","samples"), totals),
        ("functions-X.csv", ("page","window","thread","function","samples"), funcs),
    ):
        with (OUT / filename).open("w", newline="") as stream:
            writer = csv.writer(stream)
            writer.writerow(header)
            writer.writerows((*key, n) for key, n in counter.most_common())
    save(OUT / "sampling.json", dict(period_ns=PERIOD, launches=24, samples=len(rows), resolved_X=sum(funcs.values()),
                                      distinct_X_addresses=len(addresses)))
    print((OUT / "sampling.json").read_text(), flush=True)


if __name__ == "__main__":
    action, = sys.argv[1:]
    if action != "review":
        check(sys.platform == "linux" and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted", "GitHub VM only")
    {"stage": stage, "record": record, "review": review}[action]()
