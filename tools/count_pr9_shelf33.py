"""Use the installed JIT counters on the ordinary binary, including repeated page visits in one browser."""
from http.server import HTTPServer
import hashlib
import json
import os
from pathlib import Path
import subprocess
import threading
import time

import bench_engine
from bench_jit import Page
from bench_speedometer import Browser
from preview33_release import PREVIEW33_INPUTS


def counters(folder):
    rows = []
    for log in folder.glob("*.log"):
        for line in log.read_text(errors="replace").splitlines():
            if "panicked at" in line:
                raise RuntimeError(line)
            if "machine code counts: " in line:
                row = json.loads(line.split("machine code counts: ", 1)[1])
                if row["counts"]["functions_ran"] > 0:
                    rows.append(row)
    return rows


def save(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def checked_title(title, expected):
    values = json.loads(title)
    if [v for _, v in values] != expected:
        raise ValueError(f"unexpected title {title}")
    return values


def main():
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("GitHub VM only")
    out = Path("counts")
    out.mkdir()
    exe = Path("app/sanderling").resolve()
    for name, sha in PREVIEW33_INPUTS["resources"].items():
        if hashlib.sha256((exe.parent / name).read_bytes()).hexdigest() != sha:
            raise ValueError(name)
    save(out / "host.json", dict(run=os.environ["GITHUB_RUN_ID"], revision=os.environ["GITHUB_SHA"],
         binary=hashlib.sha256(exe.read_bytes()).hexdigest()))
    with HTTPServer(("127.0.0.1", 0), Page) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        for page in ("pricing", "reports"):
            html, _, expected = bench_engine.workload(page)
            server.pages = {"/suite": html, "/away": b"<!doctype html><title>away</title>"}
            url = f"http://127.0.0.1:{server.server_port}/suite"
            away = f"http://localhost:{server.server_port}/away"
            for trial in range(3):
                for mode in ("measure", "revisit"):
                    folder = out / f"{page}-{mode}-{trial}"
                    folder.mkdir()
                    env = dict(os.environ, SANDERLING_MACHINE_CODE_COUNTS="1",
                               SANDERLING_PAGE_ERRORS=str((folder / "pages.log").resolve()))
                    answers = []
                    snapshots = []
                    with (folder / "browser.log").open("w") as log:
                        if mode == "measure":
                            proc = subprocess.run([exe, "--measure", url], env=env, stdout=subprocess.PIPE,
                                                  stderr=log, text=True, check=True, timeout=45)
                            observed = json.loads(proc.stdout)
                            answers.append(checked_title(observed["title"], expected))
                            save(folder / "measure.json", observed)
                        else:
                            with subprocess.Popen([exe, "--mcp", "--show"], env=env, stdin=subprocess.PIPE,
                                                  stdout=subprocess.PIPE, stderr=log, text=True) as proc:
                                try:
                                    browser = Browser(proc)
                                    for _ in range(3):
                                        browser.call("open", url=url)
                                        answers.append(checked_title(browser.evaluate("document.title"), expected))
                                        time.sleep(.9)
                                        browser.call("open", url=away)
                                        if browser.evaluate("document.title") != "away":
                                            raise ValueError("wrong intermediate page")
                                        time.sleep(.15)
                                        snapshots.append(counters(folder))
                                finally:
                                    proc.stdin.close()
                                    proc.wait(timeout=30)
                                    if proc.returncode != 0:
                                        raise RuntimeError(f"browser exited {proc.returncode}")
                    rows = counters(folder)
                    save(folder / "counts.json", dict(fixture=hashlib.sha256(html).hexdigest(), answers=answers,
                                                       snapshots=snapshots, final=rows))
                    print(page, trial, mode, len(rows), flush=True)
        server.shutdown()
    if not any(counters(folder) for folder in out.iterdir() if folder.is_dir()):
        raise RuntimeError("no script-thread machine-code reports")


if __name__ == "__main__":
    main()
