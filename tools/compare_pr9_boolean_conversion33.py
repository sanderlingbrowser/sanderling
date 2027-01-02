"""Estimate headroom for the validated boolean conversion; neither fixture is a candidate binary."""

import hashlib
from http.server import HTTPServer
import itertools
import json
import os
from pathlib import Path
import statistics
import subprocess
import threading

import bench_engine
from bench_jit import Page


def main():
    original, _, answer = bench_engine.workload("reports")
    assert hashlib.sha256(original).hexdigest() == "f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb"
    assert original.count(b"Number(report[flag])") == 1
    diagnostic = original.replace(b"Number(report[flag])", b"(+report[flag])")
    inputs = {"original": original, "unary": diagnostic}
    targets = list(itertools.product(("W", "3", "X"), inputs))
    # Each pair occupies both consecutive positions equally often in each six-block cycle.
    pairs = list(itertools.permutations(("W", "3", "X")))
    rows = []
    host = int(os.environ["HOST_ORDINAL"])
    with HTTPServer(("127.0.0.1",0),Page) as server:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        url=f"http://127.0.0.1:{server.server_port}/suite"
        for block in range(18):
            for position,label in enumerate(pairs[(block+host) % len(pairs)]):
                for variant in (("original","unary") if (block+position+host)%2 == 0 else ("unary","original")):
                    server.pages={"/suite":inputs[variant]}
                    exe=Path("engines",label,"sanderling").resolve()
                    p=subprocess.run([exe,"--measure",url],capture_output=True,timeout=60,check=True)
                    measured=json.loads(p.stdout)
                    (duration,value), = json.loads(measured["title"])
                    assert [value] == answer and measured["url"] == url and duration > 0
                    rows.append(dict(block=block,label=label,variant=variant,ms=duration,load=measured["load_ms"]))
        server.shutdown()
    summary={}
    for label in ("W","3","X"):
        times={(r["block"],r["variant"]):r["ms"] for r in rows if r["label"] == label}
        change=[times[i,"unary"]-times[i,"original"] for i in range(18)]
        percent=[100*(times[i,"unary"]/times[i,"original"]-1) for i in range(18)]
        summary[label]=dict(original=statistics.median(times[i,"original"] for i in range(18)),
                            unary=statistics.median(times[i,"unary"] for i in range(18)),
                            paired_ms=statistics.median(change),paired_pct=statistics.median(percent))
    record=dict(host=host,hashes={k: hashlib.sha256(v).hexdigest() for k,v in inputs.items()},rows=rows,summary=summary)
    Path("results/number-headroom.json").write_text(json.dumps(record,indent=2))
    print(json.dumps(summary,indent=2))


if __name__=="__main__":
    main()
