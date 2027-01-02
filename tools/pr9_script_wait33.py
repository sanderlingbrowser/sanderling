"""Read Linux scheduler counters for the script thread during an ordinary navigation."""
from http.server import HTTPServer
from pathlib import Path
import json
import os
import subprocess
import sys
import threading
import time

import bench_engine
from bench_jit import Page
from bench_release_variants import stage_binaries


def snapshot(leader):
    started = time.monotonic_ns()
    listing = subprocess.check_output(["ps","-eL","-o","pid=,ppid=,lwp=,comm="], text=True)
    threads = [line.strip().split(None,3) for line in listing.splitlines() if line.strip()]
    group = {str(leader)}
    while True:
        before = len(group)
        group.update(pid for pid, ppid, tid, name in threads if ppid in group)
        if len(group) == before:
            break
    records = {}
    for pid, ppid, tid, name in threads:
        if pid in group and (name.startswith("Script#") or name == "Machine code"):
            try:
                stats = (Path("/proc")/pid/"task"/tid/"schedstat").read_text()
                records[tid] = [name, *map(int, stats.split()), os.getpriority(os.PRIO_PROCESS,int(tid))]
            except (FileNotFoundError, ProcessLookupError):
                pass
    return {"begin":started,"end":time.monotonic_ns(),"threads":records}


def collect(study, labels):
    output = Path("results")
    output.mkdir()
    spec = json.loads(Path(study).read_text())
    spec["builds"] = {k:spec["builds"][k] for k in dict.fromkeys(("3", *labels))}
    exes = {k:Path("engines")/k/"sanderling" for k in spec["builds"]}
    stage_binaries(spec, exes)
    sent = threading.Event()
    marks = []
    class Marked(Page):
        def do_GET(self):
            if self.path == "/suite":
                marks.append(time.monotonic_ns())
                sent.set()
            super().do_GET()

    with HTTPServer(("127.0.0.1",0), Marked) as server, (output/"scheduler.jsonl").open("w") as raw:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        for block in range(6):
            for page in (("pricing","reports") if block % 2 else ("reports","pricing")):
                html, names, expected = bench_engine.workload(page)
                server.pages = {"/suite":html}
                for label in (labels if (block + (page=="reports"))%2 else reversed(labels)):
                    sent.clear()
                    marks.clear()
                    app = exes[label].resolve()
                    url = f"http://127.0.0.1:{server.server_port}/suite"
                    with subprocess.Popen([app,"--measure",url], stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True) as proc:
                        if not sent.wait(15):
                            proc.kill()
                            raise ValueError("Missing HTTP request")
                        states = []
                        for elapsed in (0,.080,.300):
                            time.sleep(max(0,(marks[0]/1e9+elapsed)-time.monotonic()))
                            states.append(snapshot(proc.pid))
                        stdout, stderr = proc.communicate(timeout=45)
                    if proc.returncode or "panicked at" in stderr or len(marks)!=1:
                        raise ValueError(stderr[-2000:])
                    measure = json.loads(stdout)
                    if [v for _,v in json.loads(measure["title"])] != expected:
                        raise ValueError("Page result mismatch")
                    if not any(x[0]=="Script#1" for x in states[-1]["threads"].values()):
                        raise ValueError(f"No primary script thread: {states}")
                    raw.write(json.dumps(dict(block=block, page=page, label=label, measurement=measure, response=marks[0], samples=states))+"\n")
                    raw.flush()
        server.shutdown()


if __name__=="__main__":
    if os.environ.get("RUNNER_ENVIRONMENT")!="github-hosted":
        sys.exit("Use GitHub-hosted Linux.")
    if len(sys.argv)==1:
        collect("base/tools/linux-pr9-merge33.json", ("W","3"))
    else:
        study, reference, candidate = sys.argv[1:]
        collect(study, (reference,candidate))
