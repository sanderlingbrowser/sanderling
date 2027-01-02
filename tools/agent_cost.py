"""Linux cold-start smoke benchmark. Run python3 tools/agent_cost.py BROWSER.

BROWSER must support --read URL and write visible text to stdout. Each run
uses a new process. Redirect JSONL to a file. Include the release build ID
with --build. This measures the whole command, including startup and teardown.
Peak PSS is sampled across the new session and can miss brief peaks. CPU
includes descendants reaped by the command. Detached children are out of
scope. Do not compare different output contracts or failed runs as wins.
"""
import argparse
import contextlib
import json
import os
from pathlib import Path
import platform
import resource
import signal
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MARKERS = [f"Item{i:03d}Z" for i in range(200)]
CASES = {
    "static": ("<p>StaticReady</p>", ["StaticReady"]),
    "styles": ("<style>.card{color:#123;padding:1px}</style>" +
               "".join(f'<div class="card">{m}</div>' for m in MARKERS), MARKERS),
    "frames": ("""<p id="result">Waiting</p><script>
        let n = 0;
        requestAnimationFrame(function step() {
            if (++n < 12) requestAnimationFrame(step);
            else document.getElementById('result').textContent = 'Frames' + n + 'Ready';
        });
        </script>""", ["Frames12Ready"]),
}


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        case = CASES.get(self.path[1:])
        if case is None:
            self.send_error(404)
            return
        data = ('<!doctype html><meta charset="utf-8"><title>Test</title>'
                '<body><div hidden>HiddenMarker</div>' + case[0]).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


def sample(session):
    total = count = denied = 0
    for path in Path("/proc").iterdir():
        if not path.name.isdecimal():
            continue
        try:
            if os.getsid(int(path.name)) != session:
                continue
            with (path / "smaps_rollup").open() as src:
                for line in src:
                    if line.startswith("Pss:"):
                        total += int(line.split()[1])
                        count += 1
                        break
        except PermissionError:
            denied += 1
        except (FileNotFoundError, ProcessLookupError):
            continue
    return total if count else None, denied


def cpu():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def run(command, expected, timeout):
    peak = None
    denied = samples = 0
    expired = False
    with tempfile.TemporaryFile() as out:
        before = cpu()
        start = time.monotonic()
        with subprocess.Popen(command, stdout=out, start_new_session=True) as proc:
            try:
                while proc.poll() is None:
                    if time.monotonic() - start >= timeout:
                        expired = True
                        break
                    size, errors = sample(proc.pid)
                    denied += errors
                    if size is not None:
                        samples += 1
                        peak = max(peak or 0, size)
                    time.sleep(0.025)
            finally:
                if proc.poll() is None:
                    with contextlib.suppress(ProcessLookupError):
                        os.killpg(proc.pid, signal.SIGKILL)
                    proc.wait()
        elapsed = time.monotonic() - start
        used = cpu() - before
        out.seek(0)
        data = out.read()
    missing = [m for m in expected if m.encode() not in data]
    leak = b"HiddenMarker" in data
    return dict(ok=not (expired or proc.returncode or missing or leak),
                exit_code=proc.returncode, timeout=expired, missing=missing,
                hidden_text=leak, stdout_bytes=len(data), cpu_s=used,
                wall_s=elapsed, peak_pss_kib=peak, samples=samples,
                denied_reads=denied)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("browser")
    parser.add_argument("--build", required=True)
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    if platform.system() != "Linux" or args.runs < 1:
        parser.error("Requires Linux and at least one run")
    results = []
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            for run_id in range(args.runs):
                for name, (_, expected) in CASES.items():
                    url = f"http://127.0.0.1:{server.server_port}/{name}"
                    row = run([args.browser, "--read", url], expected, 30)
                    row.update(case=name, iteration=run_id, build=args.build,
                               mode="cold-read", platform=platform.platform())
                    results.append(row)
                    print(json.dumps(row), flush=True)
        finally:
            server.shutdown()
            worker.join()
    passed = sum(r["ok"] for r in results)
    total = sum(r["cpu_s"] for r in results)
    print(json.dumps(dict(attempts=len(results), successes=passed,
                          cpu_s_per_success=total / passed if passed else None)))
    return int(passed != len(results))


if __name__ == "__main__":
    raise SystemExit(main())
