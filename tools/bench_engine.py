"""Time local browser workloads in randomized blocks, checking every result.

Run with the preview 11 executable first, then one or more release candidates.
Older diagnostic builds accepted J8_TRACE_JIT and J8_ADAPTIVE_JIT.
Use the default options for release builds.
"""

import argparse
from http.server import HTTPServer
import json
import os
from pathlib import Path
import random
import re
import statistics
import subprocess
import threading

from bench_jit import Page, page

# Feed entries of different kinds put the same fields in different slots.
FEED = """
const feed = Array.from({length:512}, (_, i) => {
  const price = i % 87, qty = 1 + i % 5;
  switch(i % 4) {
    case 0: return {price, qty};
    case 1: return {id:i, qty, price};
    case 2: return {ad:true, price, region:i%3, qty};
    default: return {qty, price, offer:i};
  }
});
"""
# Keep one validation pass per rule below the threshold for hot code.
RULE = """
function check@ (row) { return row.qty > @ % 4 && row.price >= @; }
function adjust@ (row, fee) { return row.price * row.qty + fee; }
function quote@ (row) { return check@(row) ? adjust@(row, @) : 0; }
function run@(rows) {
  let total=0;
  for(let i=0; i<rows.length; ++i) total+=quote@(rows[i]);
  return total;
}
"""
FIELDS = """
function run@(rows) {
  let total=0;
  for(let i=0; i<rows.length; ++i) {
    const row=rows[i];
    total+=(row.price + @) * row.qty - (row.price >> 2);
  }
  return total;
}
"""
BURST = """
function run@(n) {
  let x=@+1;
  for(let i=0; i<n; ++i) x = ((x << 5) - x + i) | 0;
  return x;
}
"""


def modules(body, count, data):
    functions = [body.replace("@", str(i)) for i in range(count)]
    calls = [f"sum=(sum+run{i}({data}))|0;" for i in range(count)]
    return "\n".join(functions + ["let sum=0;"] + calls + ["return sum;"])


DASHBOARD = """
const rows = JSON.parse(JSON.stringify(feed));
const table = document.createElement("table");
document.body.appendChild(table);
let digest=0;
for(let day=0; day<50; day++){
  const bins = new Array(10).fill(0);
  const active = rows.filter(row => row.price >= (day & 15));
  for(const row of active){
    const key = (row.price / 10) | 0;
    bins[key] += row.price * row.qty;
  }
  table.innerHTML = bins.map((v,k) => '<tr><td>'+k+'</td><td>'+v+'</td></tr>').join('');
  digest += bins.reduce((a,b)=>a+b,0) + Number(table.firstChild.firstChild.lastChild.textContent);
}
return digest;
"""
CHECK = (
    "return (\n"
    + (Path(__file__).resolve().parents[1] / "tests/j8-fast-paths.js").read_text(encoding="utf8")
    + "\n);"
)


REPORT_TOTALS = [6000, 1000, 2000, 600]
EXPECTED = [
    "app ready",
    3230600,
    29035600,
    1771685,
    746839398,
    REPORT_TOTALS,
    748149579,
    [98800, 4701, 2000, 12000],
]


def metrics():
    # Exercise the project's actual validator and aggregation code offline.
    source = Path(__file__).resolve().parents[1] / "metrics/counts.js"
    return (
        source.read_text(encoding="utf8").replace("export function ", "function ")
        + """
const inputs = Array.from({length:120}, (_,i)=>JSON.stringify({
    daily:true, monthly:i%6===0, new:false, day7:false, day30:false,
    platform:SYSTEMS[i%3], version:"0.1.0-preview."+(i%10)
}));
const totals=emptyDay();
for(let i=0;i<6000;i++){
    const report=read(inputs[i%120]);
    if(report!==null) add(totals,report);
}
return [totals.daily,totals.monthly,totals.platforms.linux,totals.versions["0.1.0-preview.7"]];
"""
    )


WARMUP = """
function steady(n) {
  let x=11;
  for(let i=0; i<n; ++i) x=((x<<5)-x+i)|0;
  return x;
}
steady(500000);
"""


def cases():
    return {
        "dashboard": FEED + DASHBOARD,
        "fields": FEED + modules(FIELDS, 160, "feed"),
        "calls": "const rows = Array.from({length:256}, (_,i)=>({price:i%87,qty:i%5+1}));"
        + modules(RULE, 128, "rows"),
        "burst": modules(BURST, 60, 12000),
        "metrics": metrics(),
        "warm": "return steady(10000000);",
        "checks": CHECK,
    }


CASES = cases()


def suite():
    html = page("app") + "<script>window.timings=[window.result];</script>"
    for name, body in CASES.items():
        html += (
            "<script>(function(){"
            + (WARMUP if name == "warm" else "")
            + """
const t=performance.now();
const value=(function(){
"""
            + body
            + """
})();
window.timings.push([performance.now()-t,value]);
})();</script>"""
        )
    return (html + "<script>document.title=JSON.stringify(window.timings);</script>").encode()


def layout():
    """Mark the existing synchronous reads without introducing any new ones."""
    path = Path(__file__).resolve().parents[1] / "pages/app.html"
    html = path.read_text(encoding="utf8")
    for text, marked, count in (
        ("<script>", "<script>const stages=[], mark=()=>stages.push(performance.now());mark();", 1),
        ("grid.replaceChildren(cards);", "mark();grid.replaceChildren(cards);mark();", 1),
        ("grid.offsetHeight;", "grid.offsetHeight;mark();", 1),
        ("grid.offsetHeight);", "grid.offsetHeight);mark();", 2),
        ("a.score - b.score);", "a.score - b.score);mark();", 1),
        ("round % 2));", "round % 2));mark();", 1),
    ):
        if html.count(text) != count:
            raise ValueError(f"Update layout markers for {text!r} in {path}")
        html = html.replace(text, marked)
    html += """<script>
mark();
if (stages.length !== 19) throw Error("unexpected layout phases");
const t = stages.map((v,i) => +(i ? v-stages[i-1] : v).toFixed(3));
let changes=0, restyle=0;
for (let i=8; i<18; i+=2) { changes+=t[i]; restyle+=t[i+1]; }
const phases=[t[1]+t[5], t[2]+t[6], t[3], t[4], t[7], changes, restyle];
document.title=JSON.stringify(phases.map(ms => [ms, document.title]));
</script>"""
    keys = ["prepare", "replace", "first_layout", "sort", "redraw_layout", "class_changes", "restyle"]
    return html.encode(), keys, ["app ready"] * len(keys)


def workload(name):
    """Serve each page separately so load_ms covers one navigation."""
    if name == "suite":
        return suite(), ["app", *CASES], EXPECTED
    if name == "reports":
        # Same input and totals as the suite, without preceding compiler jobs.
        html = (
            "<!doctype html><script>const t=performance.now();const value=(function(){"
            + CASES["metrics"]
            + "})();document.title=JSON.stringify([[performance.now()-t,value]]);</script>"
        )
        return html.encode(), ["metrics"], [REPORT_TOTALS]
    if name == "layout":
        return layout()
    html = page("app")
    if name == "article":
        path = Path(__file__).resolve().parents[1] / "pages/article.html"
        html = path.read_text(encoding="utf8").replace("<script>", "<script>const start=performance.now();", 1)
        html = html.replace("</script>", "window.result=[performance.now()-start,document.title];</script>", 1)
    elif name == "components":
        # Same draw, layout and class changes, with a populated registry and
        # a real custom element for each card. Include registration in the time.
        html = html.replace(
            "const COUNT",
            """for (let i=0; i<96; ++i) customElements.define('x-card-'+i, class extends HTMLElement {});
  const COUNT""",
        ).replace('const card = document.createElement("div")', 'const card = document.createElement("x-card-"+(id%96))')
        html = html.replace("if (sorted &&", "if (grid.firstChild instanceof customElements.get('x-card-0') && sorted &&")
    elif name == "pricing":
        html = (
            "<!doctype html><script>function pricing(){"
            + CASES["calls"]
            + """
}
const start=performance.now();
const first=pricing();
const cold=performance.now()-start;
let digest=0;
for(let i=0;i<12;i++) digest+=pricing();
const began=performance.now();
for(let i=0;i<8;i++) digest+=pricing();
document.title=JSON.stringify([[cold,first],[performance.now()-began,digest]]);
</script>"""
        )
        return html.encode(), ["calls", "repeated"], [1771685, 1771685 * 20]
    html += "<script>document.title=JSON.stringify([window.result]);</script>"
    return html.encode(), [name], ["article ready" if name == "article" else "app ready"]


def run(exe, url, env, trace, names):
    child = os.environ.copy()
    for key in ("J8_ADAPTIVE_JIT", "J8_TRACE_JIT"):
        child.pop(key, None)
    child.update(env)
    if trace:
        child["J8_TRACE_JIT"] = "1"
    p = subprocess.run(
        [str(exe.resolve()), "--measure", url],
        env=child,
        text=True,
        encoding="utf8",
        capture_output=True,
        timeout=45,
        check=True,
    )
    if "panicked at" in p.stderr:
        raise RuntimeError(p.stderr[-3000:])
    try:
        result = json.loads(p.stdout)
        times = json.loads(result["title"])
        checks = [v for _, v in times]
        ms = {key: t for key, (t, _) in zip(names, times, strict=True)}
        ms.pop("checks", None)
    except (KeyError, ValueError, TypeError):
        raise RuntimeError(p.stdout + p.stderr[-1000:])
    out = dict(
        ms=ms, results=checks, load_ms=result["load_ms"], private_bytes=result["memory"]["private_bytes"]
    )
    if trace:
        out["jobs"] = [
            list(map(int, m))
            for m in re.findall(
                r"j8-compile insns=(\d+) queue_us=(\d+) compile_us=(\d+) publish_us=(\d+) bytes=(\d+)",
                p.stderr,
            )
        ]
        out["events"] = {
            k: p.stderr.count("j8-jit " + k + " ")
            for k in ("request", "install", "cache_hit", "defer", "batch", "failed", "recompile")
        }
    return out


def compare(builds, rounds, output, trace=False, page_name="suite"):
    rng = random.Random(11)
    names = list(builds)
    samples = {k: [] for k in builds}
    with HTTPServer(("127.0.0.1", 0), Page) as server, output.open("x", encoding="utf8") as f:
        html, cases, expected = workload(page_name)
        server.pages = {"/suite": html}
        url = f"http://127.0.0.1:{server.server_port}/suite"
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for r in range(rounds):
                if r % 2 == 0:
                    rng.shuffle(names)
                else:
                    names.reverse()
                for name in names:
                    exe, env = builds[name]
                    sample = run(exe, url, env, trace, cases)
                    if sample["results"] != expected:
                        raise ValueError(name, sample["results"], expected)
                    samples[name].append(sample)
                    print(json.dumps(dict(round=r, build=name, **sample)), file=f, flush=True)
                print("completed round", r + 1, flush=True)
        finally:
            server.shutdown()
    if trace:
        return
    ratios = {name: [] for name in builds}
    for case in [*samples[names[0]][0]["ms"], "load_ms"]:
        medians = [
            statistics.median(row["load_ms"] if case == "load_ms" else row["ms"][case] for row in group)
            for group in samples.values()
        ]
        if page_name == "suite" and case in CASES:
            for name, t in zip(builds, medians):
                ratios[name].append(medians[0] / t)
        print(
            case,
            *[f"{name} {t:.2f} ms ({(t / medians[0] - 1) * 100:+.1f}%)" for name, t in zip(builds, medians)],
        )
    for name, group in ratios.items():
        if group:
            print(f"{name} JS speed {statistics.geometric_mean(group):.3f}x")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("builds", nargs="+", type=Path)
    parser.add_argument("--rounds", type=int, default=12)
    parser.add_argument("--page", choices=("suite", "layout", "reports", "app", "article", "components", "pricing"), default="suite")
    parser.add_argument("--trace", action="store_true", help="Read J8_TRACE_JIT output from older diagnostic builds")
    parser.add_argument("--legacy", action="store_true", help="Set J8_ADAPTIVE_JIT=0 for older diagnostic builds")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    builds = {path.stem: (path, {}) for path in args.builds}
    if args.rounds < 1 or len(builds) != len(args.builds):
        parser.error("Use a positive round count and unique executable names")
    if args.legacy:
        for _, env in builds.values():
            env["J8_ADAPTIVE_JIT"] = "0"
    compare(builds, args.rounds, args.output, args.trace, args.page)
