"""Disposable same-input compiler diagnostic. No part of this overlay goes in the timed product."""
from collections import Counter
from http.server import HTTPServer
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import threading

import bench_engine
from bench_jit import Page

PARENT = "1ad955cee212ed056e0666e54e1c7f52713c2bf2"
CANDIDATE = "1a92267a4cb2fba8fd3f2c3474270c7162df8622"
FILE = "js/crates/j8cranelift/src/lib.rs"
HEADER = "    fn script(&mut self, isa: &OwnedTargetIsa, job: &MachineJob) -> Option<(Vec<u8>, Box<[u32]>)> {"
NEXT = "    /// As that, only to be kept:"
OBSERVER = """
    fn script(&mut self, isa: &OwnedTargetIsa, job: &MachineJob) -> Option<(Vec<u8>, Box<[u32]>)> {
        let reused = self.script_context.is_some();
        self.reference_first = !self.reference_first;
        let clock = stats::thread_time;
        let timed = |work: &mut dyn FnMut() -> Option<(Vec<u8>, Box<[u32]>)>| {
            let start = clock();
            let result = work();
            (result, clock().saturating_sub(start).as_nanos())
        };
        let (old, new);
        if self.reference_first {
            old = timed(&mut || Self::reference_script(&mut self.reference_frontend, isa, job));
            new = timed(&mut || self.reused_script(isa, job));
        } else {
            new = timed(&mut || self.reused_script(isa, job));
            old = timed(&mut || Self::reference_script(&mut self.reference_frontend, isa, job));
        }
        let (bytes, entries) = new.0.as_ref().map_or((0,0), |(b,e)| (b.len(),e.len()));
        let equal = old.0 == new.0;
        eprintln!("J8_CONTEXT33 {} {} {} {} {} {} {} {} {}",
            std::process::id(), u8::from(reused), u8::from(self.reference_first),
            u8::from(equal), u8::from(new.0.is_some()), bytes, entries, old.1, new.1);
        assert!(equal, "compiler outputs differ on the same job");
        new.0
    }
"""


def require(ok, message):
    if not ok:
        raise ValueError(message)


def overlay():
    def git(*args):
        return subprocess.check_output(["git","-C","source",*args], text=True)
    require(git("rev-parse","HEAD").strip() == CANDIDATE and git("rev-parse","HEAD^").strip() == PARENT, "source graph")
    parent = git("show", f"{PARENT}:{FILE}")
    path = Path("source") / FILE
    text = path.read_text()
    require(parent.count(HEADER) == text.count(HEADER) == 1 and parent.count(NEXT) == text.count(NEXT) == 1, "method boundaries")
    reference = parent[parent.index(HEADER):parent.index(NEXT)]
    reference = reference.replace(HEADER, HEADER.replace("script(&mut self,", "reference_script(frontend: &mut FunctionBuilderContext,"))
    reference = reference.replace("self.frontend", "*frontend")
    require("Context::new()" in reference and "self." not in reference, "fresh compilation reference")
    require(text.count("    script_context: Option<Box<Context>>,") == 1, "candidate compiler struct")
    text = text.replace("    script_context: Option<Box<Context>>,",
        "    script_context: Option<Box<Context>>,\n    reference_frontend: FunctionBuilderContext,\n    reference_first: bool,")
    text = text.replace(HEADER, reference + OBSERVER + HEADER.replace("fn script(", "fn reused_script("))
    path.write_text(text)


def verify():
    app = Path("source/target/preview/sanderling").resolve()
    summary = {}
    with HTTPServer(("127.0.0.1",0),Page) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        for page in ("pricing","reports"):
            html, _, answers = bench_engine.workload(page)
            server.pages = {"/suite":html}
            url = f"http://127.0.0.1:{server.server_port}/suite"
            totals = Counter()
            for trial in range(3):
                folder = Path("results",f"{page}-{trial}")
                folder.mkdir()
                env = dict(os.environ,SANDERLING_PAGE_ERRORS=str((folder/"pages.log").resolve()))
                with (folder/"browser.log").open("w") as errors:
                    proc = subprocess.run([app,"--measure",url],env=env,stdout=subprocess.PIPE,
                                          stderr=errors,text=True,timeout=50,check=True)
                measurement = json.loads(proc.stdout)
                require([v for _,v in json.loads(measurement["title"])] == answers, "incorrect page result")
                (folder/"measure.json").write_text(proc.stdout)
                per_run = Counter()
                for path in folder.glob("*.log"):
                    for line in path.read_text(errors="replace").splitlines():
                        require("panicked at" not in line, "compiler or browser panic")
                        if not line.startswith("J8_CONTEXT33 "):
                            continue
                        pid,reused,old_first,equal,emitted,size,entries,old_ns,new_ns = map(int,line.split()[1:])
                        require(pid > 0 and equal == 1 and reused in (0,1) and old_first in (0,1), line)
                        require((emitted == 1 and size > 0 and entries >= 0) or (emitted == size == entries == 0), line)
                        per_run.update(jobs=1, reused=reused, emitted=emitted, bytes=size, entries=entries)
                        if reused:
                            per_run.update({f"old_first_{old_first}":1,"fresh_cpu_ns":old_ns,"reuse_cpu_ns":new_ns})
                require(per_run["reused"] > 0 and per_run["bytes"] > 0, "missing reuse or code")
                totals.update(per_run)
                (folder/"stats.json").write_text(json.dumps(per_run,indent=2))
            require(min(totals["old_first_0"],totals["old_first_1"]) > 0, "missing alternate order")
            summary[page] = dict(fixture=hashlib.sha256(html).hexdigest(),**totals)
        server.shutdown()
    Path("results/summary.json").write_text(json.dumps(summary,indent=2))
    print(json.dumps(summary),flush=True)


if __name__ == "__main__":
    require(os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted", "GitHub VM only")
    {"overlay":overlay,"verify":verify}[sys.argv[1]]()
