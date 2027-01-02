"""Observe each page process's live compiler threads on a four-CPU GitHub runner."""
from collections import defaultdict
import hashlib
from http.server import HTTPServer
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import threading
import time

import bench_engine
from bench_jit import Page
from bench_speedometer import require


OUT = Path("results").resolve()
APPS = {label: Path("engines", label, "sanderling").resolve() for label in ("plain", "limit")}
ROUND_COUNT = 3


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2))


def snapshot(leader):
    """Collect task names per browser PID; follow even children in different sessions."""
    children = defaultdict(list)
    for entry in Path("/proc").iterdir():
        if entry.name.isdecimal():
            try:
                # Executable names can contain spaces or parentheses.
                fields = (entry / "stat").read_text(errors="replace").rsplit(")", 1)[1].split()
                children[int(fields[1])].append(int(entry.name))
            except (FileNotFoundError, ProcessLookupError):
                continue
    todo = [leader]
    rows = {}
    while todo:
        pid = todo.pop()
        todo.extend(children.get(pid, ()))
        tasks = Path("/proc", str(pid), "task")
        machine, script = [], []
        try:
            for task in tasks.iterdir():
                try:
                    name = (task / "comm").read_text(errors="replace").strip()
                except (FileNotFoundError, ProcessLookupError):
                    continue
                if name == "Machine code":
                    machine.append(int(task.name))
                elif name.startswith("Script#"):
                    script.append([int(task.name), name])
            if machine or script:
                rows[pid] = dict(machine=sorted(machine), script=sorted(script),
                                 affinity=sorted(os.sched_getaffinity(pid)))
        except (FileNotFoundError, ProcessLookupError):
            continue
    return rows


def counters(folder):
    observed = {}
    for log in folder.glob("*.log"):
        for line in log.read_text(errors="replace").splitlines():
            require("panicked at" not in line, line)
            marker = "machine code counts: "
            if marker in line:
                record = json.loads(line.split(marker, 1)[1])
                observed[record["pid"]] = record["counts"]
    return observed


def visit(block, label, name, expected, server):
    folder = OUT / "visits" / f"{block}-{label}-{name}"
    folder.mkdir(parents=True)
    url = f"http://127.0.0.1:{server.server_port}/{name}"
    server.requests.clear()
    peaks, scripts = {}, set()
    samples = []
    with tempfile.TemporaryDirectory() as profile, (folder / "stdout.log").open("w") as out, (folder / "stderr.log").open("w") as err:
        env = dict(os.environ, XDG_DATA_HOME=profile + "/data", XDG_CONFIG_HOME=profile + "/config",
                   XDG_CACHE_HOME=profile + "/cache", SANDERLING_MACHINE_CODE_COUNTS="1",
                   SANDERLING_PAGE_ERRORS=str(folder / "page.log"))
        with subprocess.Popen([APPS[label], "--measure", url], stdout=out, stderr=err,
                              env=env, start_new_session=True) as child:
            start = time.monotonic()
            try:
                while child.poll() is None:
                    require(time.monotonic() - start < 50, f"Timeout on {folder}")
                    began = time.monotonic_ns()
                    rows = snapshot(child.pid)
                    if rows:
                        samples.append(dict(begin=began, end=time.monotonic_ns(), processes=rows))
                    for pid, tasks in rows.items():
                        peaks[pid] = max(peaks.get(pid, 0), len(tasks["machine"]))
                        if tasks["script"]:
                            scripts.add(pid)
                    time.sleep(.012)
            finally:
                if child.poll() is None:
                    os.killpg(child.pid, signal.SIGKILL)
            require(child.returncode == 0, f"{label} {name} exited with {child.returncode}")
    write_json(folder / "threads.json", dict(requests=server.requests, samples=samples))
    require(len(server.requests) == 1 and server.requests[0][0] == "/" + name, str(server.requests))
    records = [json.loads(line) for line in (folder / "stdout.log").read_text().splitlines()
               if line.lstrip().startswith("{")]
    require(len(records) == 1 and records[0]["url"] == url, str(records))
    title = records[0]["title"]
    output = title if isinstance(expected, str) else [value for _, value in json.loads(title)]
    require(output == expected, f"{label} {name}: {output}")
    require(bool(scripts), f"No script thread seen on {folder}")
    counts = counters(folder)
    write_json(folder / "counters.json", counts)
    wasm_ns = sum(row.get("wasm_cpu_ns", 0) for row in counts.values())
    page_peak = max(peaks[pid] for pid in scripts)
    if name == "webassembly":
        require(wasm_ns > 0, f"No native WebAssembly compiler work on {folder}")
    if name == "webassembly_forbidden":
        require(wasm_ns == 0, f"Forbidden WebAssembly compiled on {folder}")
    result = dict(block=block, build=label, page=name, result=output, wasm_compiler_cpu_ns=wasm_ns,
                  script_pids=sorted(scripts), per_process_peak=peaks, script_process_peak=page_peak)
    write_json(folder / "summary.json", result)
    print(json.dumps(result), flush=True)
    return result


class Marked(Page):
    def do_GET(self):
        if self.path in self.server.pages:
            self.server.requests.append((self.path, time.monotonic_ns()))
        super().do_GET()


def main():
    require(os.environ["RUNNER_ENVIRONMENT"] == "github-hosted", "Hosted Linux only")
    cpus = sorted(os.sched_getaffinity(0))
    quota = Path("/sys/fs/cgroup/cpu.max")
    allowance = quota.read_text().strip().split() if quota.exists() else []
    write_json(OUT / "host.json", dict(affinity=cpus, cpu_max=allowance,
                                      cpu=subprocess.check_output(["lscpu"], text=True)))
    require(len(cpus) == 4, f"Expected four logical CPUs, saw {cpus}")
    if allowance and allowance[0] != "max":
        require(int(allowance[0]) >= 4 * int(allowance[1]), f"Insufficient CPU quota: {allowance}")
    pages = {}
    for key in ("pricing", "reports"):
        page, _, expected = bench_engine.workload(key)
        pages[key] = page, expected
    for key, title in (("webassembly", "webassembly ready"), ("webassembly_forbidden", "webassembly forbidden")):
        pages[key] = ((Path("base/tests/pages") / (key + ".html")).read_bytes(), title)
    hashes = {key: hashlib.sha256(page).hexdigest() for key, (page, _) in pages.items()}
    write_json(OUT / "fixtures.json", hashes)
    require(hashes["pricing"] == "10fc2b7c6aa5a4ff9ec836329adee49843a5e95c4159e98ab8542c9fce320b90", "Pricing fixture changed")
    require(hashes["reports"] == "f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb", "Reports fixture changed")
    visits = []
    with HTTPServer(("127.0.0.1", 0), Marked) as server:
        server.pages = {"/" + key: page for key, (page, _) in pages.items()}
        server.requests = []
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            for block in range(ROUND_COUNT):
                for pos, (name, (_, expected)) in enumerate(pages.items()):
                    order = tuple(APPS) if (block + pos) % 2 == 0 else tuple(reversed(APPS))
                    for label in order:
                        visits.append(visit(block, label, name, expected, server))
        finally:
            server.shutdown()
            thread.join()
    write_json(OUT / "all-visits.json", visits)
    for label, ceiling in (("plain", 2), ("limit", 1)):
        relevant = [v for v in visits if v["build"] == label]
        require(all(max(v["per_process_peak"].values()) <= ceiling for v in relevant), f"{label} exceeded {ceiling}")
        for name in ("pricing", "reports"):
            rows = [v for v in relevant if v["page"] == name]
            require(max(v["script_process_peak"] for v in rows) == ceiling,
                    f"{label} never reached {ceiling} page compiler threads on {name}")


if __name__ == "__main__":
    main()
