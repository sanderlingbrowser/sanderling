"""Compare original and fresh-input report streams on matched browser packages."""
from http.server import HTTPServer
from itertools import permutations, product
from pathlib import Path
import hashlib
import json
import math
import os
from statistics import mean, median, stdev
import subprocess
import sys
import threading

DIGESTS = {
    "original": "f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb",
    "repeated": "a70bee1448219114429bff9a39116ce3abc923dce6f9c80d3ac35c92d3dbb983",
    "distinct-spelling": "025765475c4efcac58ab0af87be189dce764af0731df995efce2a2b1a8a982eb",
    "varied-versions": "77ad946ea3060cf932f2e5018183a380467c81110e246b79acce44d315bb7c86",
}
BLOCKS = 12
if os.environ.get("REPORT_STUDY") == "forof":
    builds = ("parent", "forof", "w")
    comparisons = (("forof", "parent"), ("forof", "w"))
    semantics = ("j8-for-of.js", "for of steps ok")
else:
    builds = ("parent", "template", "jit")
    comparisons = (("template", "parent"), ("jit", "parent"))
    semantics = ("j8-json-records.js", "json records ok")
ENGINES = {key: Path("engines", key, "sanderling").resolve() for key in builds}
ORDERS = list(permutations(ENGINES))


def save(file, data):
    file.write_text(json.dumps(data, indent=2))


def normal(host):
    sys.path.insert(0, str(Path("base/tools").resolve()))
    from bench_engine import run
    from bench_jit import Page
    from pr9_report_batches33 import batch_pages

    out = Path("results")
    fixtures, correct = batch_pages()
    assert {name:hashlib.sha256(html).hexdigest() for name,html in fixtures.items()} == DIGESTS
    names = list(fixtures)
    hashes = {key:hashlib.file_digest(path.open("rb"), "sha256").hexdigest() for key,path in ENGINES.items()}
    with HTTPServer(("127.0.0.1",0),Page) as server, (out/"stream-visits.jsonl").open("w") as log:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url=f"http://127.0.0.1:{server.server_port}/suite"
        try:
            fixture, expected = semantics
            js=(Path("product/tests") / fixture).read_bytes()
            server.pages={"/suite":b"<!doctype html><body><script>document.title=("+js+b")</script>"}
            for key,exe in ENGINES.items():
                proc=subprocess.run([exe,"--measure",url], capture_output=True, text=True, check=True, timeout=60)
                rows=[json.loads(line) for line in proc.stdout.splitlines() if line.lstrip().startswith("{")]
                assert len(rows)==1 and rows[0]["title"]==expected, (key,rows,proc.stderr[-900:])
                save(out/(key+"-semantics.json"),rows[0])
            for b in range(BLOCKS):
                shift=(b+host)%len(names)
                for page in names[shift:]+names[:shift]:
                    server.pages={"/suite":fixtures[page]}
                    order=ORDERS[(b+2*host+names.index(page))%len(ORDERS)]
                    for pos,key in enumerate(order):
                        row=run(ENGINES[key],url,{},False,["script"])
                        assert row["results"]==correct and row["ms"]["script"]>0 and row["load_ms"]>0, (page,row)
                        log.write(json.dumps(dict(host=host,block=b,page=page,position=pos,build=key,**row))+"\n")
                    log.flush()
        finally:
            server.shutdown()
    save(out/"cohort.json",dict(host=host,run=os.environ["GITHUB_RUN_ID"],digests=hashes,pages=DIGESTS))


def summary():
    root=Path("receipts")
    groups=sorted(root.rglob("cohort.json"))
    assert len(groups)==3
    workers=[json.loads(path.read_text()) for path in groups]
    assert [w["host"] for w in workers]==[0,1,2]
    assert all(w["pages"]==DIGESTS and w["digests"]==workers[0]["digests"] and w["run"]==workers[0]["run"] for w in workers)
    records=[[json.loads(line) for line in (path.parent/"stream-visits.jsonl").read_text().splitlines()] for path in groups]
    assert all(len(rows)==len(ENGINES)*BLOCKS*len(DIGESTS) for rows in records)
    results=[]
    for page in DIGESTS:
        for metric, (test, reference) in product(("aggregation","page_load"), comparisons):
            hosts=[]
            for host,rows in enumerate(records):
                paired=[]
                for b in range(BLOCKS):
                    pair={r["build"]:r for r in rows if r["page"]==page and r["block"]==b}
                    assert set(pair)==set(ENGINES) and {r["position"] for r in pair.values()}=={0,1,2}
                    def elapsed(k):
                        return pair[k]["ms"]["script"] if metric=="aggregation" else pair[k]["load_ms"]
                    paired.append((elapsed(test),elapsed(reference)))
                avg=mean(math.log(t/p) for t,p in paired)
                hosts.append(dict(host=host,log_ratio=avg,paired_pct=100*math.expm1(avg),
                                  candidate_median_ms=median(t for t,p in paired),parent_median_ms=median(p for t,p in paired)))
            local=[r["log_ratio"] for r in hosts]
            avg=mean(local)
            half=4.30265273*stdev(local)/math.sqrt(3)
            results.append(dict(page=page,metric=metric,test=test,reference=reference,paired_pct=100*math.expm1(avg),low_pct=100*math.expm1(avg-half),
                                high_pct=100*math.expm1(avg+half),hosts=hosts))
    save(root/"paired-streams.json",results)


if __name__=="__main__":
    assert os.environ.get("RUNNER_ENVIRONMENT")=="github-hosted"
    if sys.argv[1]=="summary":
        summary()
    else:
        normal(int(sys.argv[1]))
