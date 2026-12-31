"""Compare two release builds with fresh browser processes and local pages only."""

import argparse
import json
import os
from pathlib import Path
import random
import statistics
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

# Generate independent functions so each site starts with fresh feedback.
KERNELS = {
    "short": (120, 200, "x = (x + i) | 0;"),
    "numbers": (48, 12000, "x = ((x << 5) - x + i) | 0;"),
    "properties": (36, 8000, "const o = rows[i & 63]; x = (x + o.a * o.b - i) | 0;"),
    "typed": (40, 9000, "x = (x ^ (values[i & 255] + i)) | 0; values[i & 255] = x;"),
    "warm": (1, 4000000, "x = ((x << 5) - x + i) | 0;"),
}
SETUP = """
const rows = Array.from({length:64}, (_,i) => ({a:i, b:63-i}));
const values = new Int32Array(256);
"""
CHECKS = """
function verify(n) {
  let sum = 0, caught = 0, obj = {v:1};
  for(let i=0; i<n; i++) {
    if(i===1800) obj = Object.create({v:2});
    if(i===4200) obj = {get v(){return 3;}};
    try { if(i%997===0) throw i; sum += obj.v; }
    catch(e) { caught += e; }
  }
  return [sum,caught,Object.is(-0,0),Number.isNaN(0/0),(1n<<65n).toString()];
}
"""


def page(name):
    if name == "app":
        html = (Path(__file__).resolve().parents[1] / "pages/app.html").read_text(encoding="utf8")
        return html.replace("<script>", "<script>const start=performance.now();", 1).replace(
            "</script>", "window.result=[performance.now()-start,document.title];</script>", 1
        )
    if name == "semantics":
        return "<script>" + CHECKS + "window.result=[0,verify(12000)];</script>"
    count, size, body = KERNELS[name]
    code = [SETUP]
    for k in range(count):
        code.append(f"function run{k}(n) {{ let x={k + 1}; for(let i=0;i<n;i++){{ {body} }} return x; }}")
    if name == "warm":
        code.append("run0(200000);")
    code.append("const start=performance.now(); let checksum=0;")
    for k in range(count):
        code.append(f"checksum=(checksum+run{k}({size}))|0;")
    code.append("window.result=[performance.now()-start,checksum];")
    return "<!doctype html><script>" + "\n".join(code) + "</script>"


class Page(BaseHTTPRequestHandler):
    def do_GET(self):
        data = self.server.pages.get(self.path)
        if not data:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


def measure(exe, url, trace, legacy):
    env = os.environ.copy()
    env.pop("J8_TRACE_JIT", None)
    env.pop("J8_ADAPTIVE_JIT", None)
    if legacy:
        env["J8_ADAPTIVE_JIT"] = "0"
    if trace:
        env["J8_TRACE_JIT"] = "1"
    p = subprocess.run(
        [str(exe), "--measure", url],
        text=True,
        encoding="utf8",
        capture_output=True,
        timeout=45,
        env=env,
        check=True,
    )
    if trace:
        for line in p.stderr.splitlines():
            if "j8-jit " in line:
                print(line, file=sys.stderr)
    measurement = json.loads(p.stdout)
    try:
        ms, result = json.loads(measurement["title"])
    except (TypeError, ValueError):
        raise RuntimeError(p.stdout + p.stderr[-500:])
    return ms, result, measurement["load_ms"], measurement["memory"]["private_bytes"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--pairs", type=int, default=10)
    parser.add_argument("--trace", action="store_true", help="Read J8_TRACE_JIT output from older diagnostic builds")
    parser.add_argument(
        "--legacy-before", action="store_true", help="Set J8_ADAPTIVE_JIT=0 for the first build if supported"
    )
    parser.add_argument("--cases", nargs="+", choices=[*KERNELS, "app", "semantics"])
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.pairs < 1:
        parser.error("pairs must be positive")
    cases = args.cases or [*KERNELS, "app", "semantics"]
    reference = {"app": "app ready", "semantics": [29968, 77766, False, True, "36893488147419103232"]}
    bins = [args.before.resolve(), args.after.resolve()]
    samples = {name: [[], []] for name in cases}
    rng = random.Random(11)
    with HTTPServer(("127.0.0.1", 0), Page) as server, args.output.open("x", encoding="utf8") as out:
        server.pages = {
            "/" + name: (
                page(name) + "<script>document.title=JSON.stringify(window.result)</script>"
            ).encode()
            for name in cases
        }
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for pair in range(args.pairs):
                rng.shuffle(cases)
                for name in cases:
                    if name == "semantics" and pair:
                        continue
                    for idx in (pair % 2, 1 - pair % 2):
                        url = f"http://127.0.0.1:{server.server_port}/{name}"
                        if args.trace:
                            print(name, idx, file=sys.stderr, flush=True)
                        ms, result, load, private = measure(
                            bins[idx], url, args.trace, args.legacy_before and not idx
                        )
                        if reference.setdefault(name, result) != result:
                            raise ValueError((name, result, reference[name]))
                        print(
                            json.dumps(
                                dict(
                                    pair=pair,
                                    case=name,
                                    build=idx,
                                    ms=ms,
                                    result=result,
                                    load_ms=load,
                                    private_bytes=private,
                                )
                            ),
                            file=out,
                            flush=True,
                        )
                        samples[name][idx].append(ms)
                print("completed pair", pair + 1, flush=True)
        finally:
            server.shutdown()
    if args.trace:
        return
    for name, groups in samples.items():
        if name == "semantics":
            continue
        a, b = map(statistics.median, groups)
        print(
            f"{name:12} {a:9.3f} {b:9.3f} ms {(b / a - 1) * 100:+6.1f}%"
            if a
            else f"{name}: below timer resolution"
        )


if __name__ == "__main__":
    main()
