"""Count hypothetical queue decisions while running the original selection policy."""
from http.server import HTTPServer
from pathlib import Path
import hashlib
import json
import os
import subprocess
import sys
import threading

import bench_engine
from bench_jit import Page


def overlay():
    lib = Path("source/js/crates/j8cranelift/src/lib.rs")
    text = lib.read_text()
    edits = [
        ("let better = job.again;", """let alternative = if self.behind || job.again || job.shelf.is_some() {
            work
        } else {
            job.source.code.insns.len()
        };
        if alternative != work {
            stats::add(&stats::RERANK_ELIGIBLE, 1);
        }
        let better = job.again;"""),
        ("let accepted = Workers::take(Waiting::new(key, work, job));", """let mut waiting = Waiting::new(key, work, job);
        waiting.alternative = alternative;
        let accepted = Workers::take(waiting);"""),
        ("    work: usize,\n    since: Instant,", "    work: usize,\n    alternative: usize,\n    since: Instant,"),
        ("Self { key, work, since: Instant::now(), job }", "Self { key, work, alternative: work, since: Instant::now(), job }"),
        ("job.work /= 4;", "job.work /= 4;\n            job.alternative /= 4;"),
        ("fn rank(&self, now: Instant) -> i64", "fn rank(&self, now: Instant, work: usize) -> i64"),
        ("i64::try_from(self.work).unwrap_or(i64::MAX).saturating_sub", "i64::try_from(work).unwrap_or(i64::MAX).saturating_sub"),
        ("let (i, _) = self.jobs.iter().enumerate().min_by_key(|(_, job)| job.rank(now))?;", """let (i, _) = self.jobs.iter().enumerate().min_by_key(|(_, job)| job.rank(now, job.work))?;
        stats::add(&stats::RERANK_CHOICES, 1);
        if self.jobs.len() > 1 {
            stats::add(&stats::RERANK_CONTESTED, 1);
            let (alternate, _) = self.jobs.iter().enumerate().min_by_key(|(_, job)| job.rank(now, job.alternative)).unwrap();
            if alternate != i {
                stats::add(&stats::RERANK_CHANGED, 1);
            }
        }"""),
    ]
    for old, new in edits:
        if text.count(old) != 1:
            raise ValueError(old)
        text = text.replace(old, new)
    lib.write_text(text)
    stats = lib.with_name("stats.rs")
    text = stats.read_text()
    old = "    QUEUE_MOST QUEUE_WAIT_NS"
    if text.count(old) != 1:
        raise ValueError(old)
    stats.write_text(text.replace(old, old+"\n    RERANK_ELIGIBLE RERANK_CHOICES RERANK_CONTESTED RERANK_CHANGED"))


def observe():
    exe = Path("source/target/preview/sanderling").resolve()
    summary = {}
    with HTTPServer(("127.0.0.1", 0), Page) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        for page in ("pricing", "reports"):
            html, _, expected = bench_engine.workload(page)
            server.pages = {"/suite": html}
            url = f"http://127.0.0.1:{server.server_port}/suite"
            summary[page] = {"fixture_sha256": hashlib.sha256(html).hexdigest(), "runs": []}
            for rep in range(6):
                folder = Path("results") / f"{page}-{rep}"
                folder.mkdir()
                env = dict(os.environ, SANDERLING_MACHINE_CODE_COUNTS="1",
                           SANDERLING_PAGE_ERRORS=str((folder / "page.log").resolve()))
                with (folder / "browser.log").open("w") as stderr:
                    run = subprocess.run([exe, "--measure", url], capture_output=False, stdout=subprocess.PIPE,
                                         stderr=stderr, env=env, timeout=120, check=True, text=True)
                (folder/"answer.json").write_text(run.stdout)
                answer = json.loads(run.stdout)
                if [value for _, value in json.loads(answer["title"])] != expected:
                    raise ValueError(f"{page}: wrong answer")
                snapshots = []
                for path in folder.glob("*.log"):
                    for line in path.read_text(errors="replace").splitlines():
                        if "panicked at" in line:
                            raise ValueError(line)
                        if "machine code counts: " in line:
                            hit = json.loads(line.split("machine code counts: ", 1)[1])["counts"]
                            if hit["rerank_choices"] > 0:
                                snapshots.append(hit)
                if not snapshots:
                    raise ValueError(f"{page}: no queue activity recorded")
                # A fresh --measure visit has one active page. Snapshots are process cumulative.
                hit = max(snapshots, key=lambda row: row["rerank_choices"])
                summary[page]["runs"].append({k:hit[k] for k in ("rerank_choices", "rerank_eligible", "rerank_contested", "rerank_changed")})
        server.shutdown()
    output = json.dumps(summary, indent=2)
    Path("results/summary.json").write_text(output+"\n")
    print(output)


if __name__ == "__main__":
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise SystemExit("Run on the GitHub-hosted diagnostic VM.")
    {"overlay": overlay, "observe": observe}[sys.argv[1]]()
