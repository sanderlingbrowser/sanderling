"""One pricing screen, four verified binaries, including the actual shipped preview."""
from http.server import HTTPServer
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import shutil
from statistics import mean, median, stdev
import subprocess
import sys
import threading
from zipfile import ZipFile

import bench_engine
from bench_jit import Page
from bench_release_variants import stage_binaries

FIXT = "10fc2b7c6aa5a4ff9ec836329adee49843a5e95c4159e98ab8542c9fce320b90"
F = "606c5f8e2ede180043039f4f366a118f2d3a1db0852992c8597ea93bb985d0cc"
HASHES={"W":"3950059e83441a9f2bad4223b75efb2b973ddc3117cc8ac8a24eca77f0b045c6",
        "X":"fa063c76efcec786626c0007f15f23802084d494ebfb87979bcd65a55f501abb",
        "3":"15c88771a7751cea666f944a4a5e81a75e6630afba2b104617c286f77e4de0d9","F":F}
# Williams order. In each group of four blocks, every build occupies every position once
# and follows each other build once. Rotate the starting row on the three independent VMs.
ORDERS=("WXF3","X3WF","3FXW","FW3X")
METRICS=("load_ms","cold","warm")


def digest(file):
    with Path(file).open("rb") as stream: return hashlib.file_digest(stream,"sha256").hexdigest()


def stage():
    Path("results").mkdir()
    spec=json.loads(Path("tools/linux-pr9-merge33.json").read_text())
    spec["builds"]={k:spec["builds"][k] for k in ("W","3","X")}
    apps={k:Path("engines",k,"sanderling") for k in spec["builds"]}
    stage_binaries(spec,apps)
    with Path("fixed.zip").open("wb") as out:
        subprocess.run(["gh","api","repos/sanderlingbrowser/sanderling/actions/artifacts/18449872041/zip"],stdout=out,check=True)
    assert digest("fixed.zip")=="7a2362f32ef1cf8156a8c99fcaadaaf5a0bcff010b63c2f6f5c2fde52991ab8e"
    with ZipFile("fixed.zip") as z:
        assert z.read("revision.txt").decode().strip()=="1a2a40a1699d8a8e1d2599d49b96869e168baec9"
        assert z.read("builds.sha256").decode().split()==[F,"sanderling"]
        selected = [row.split() for row in z.read("selected-profile.sha256").decode().splitlines()]
        assert ["3dc26160db332153f8a411c10d9668c2c80dbeb7a59b93bbbd2e4069ba0f89e1","packaging/profile/linux.profdata.xz"] in selected
        assert z.read("inputs.sha256")==Path("inputs/X/inputs.sha256").read_bytes()
        assert z.read("selected-profile.sha256")==Path("inputs/X/selected-profile.sha256").read_bytes()
        target=Path("engines/F/sanderling");shutil.copytree(apps["X"].parent,target.parent)
        target.write_bytes(z.read("sanderling"));target.chmod(0o755);apps["F"]=target
    assert {k:digest(v) for k,v in apps.items()}==HASHES


def measure(worker):
    fixture,_,answers=bench_engine.workload("pricing")
    assert hashlib.sha256(fixture).hexdigest()==FIXT
    host=dict(worker=worker,hostname=platform.node(),image=os.environ["ImageVersion"],
              cpu=subprocess.check_output(["lscpu"],text=True),run=os.environ["GITHUB_RUN_ID"],hashes=HASHES,fixture=FIXT)
    rows=[]
    with HTTPServer(("127.0.0.1",0),Page) as server:
        server.pages={"/pricing":fixture}
        threading.Thread(target=server.serve_forever,daemon=True).start()
        url=f"http://127.0.0.1:{server.server_port}/pricing"
        for block in range(-1,12):
            order=ORDERS[(worker-1+block)%4]
            for idx,key in enumerate(order):
                exe=Path("engines",key,"sanderling").resolve()
                env=dict(os.environ,SANDERLING_PAGE_ERRORS=str(Path("results/page-errors.log").resolve()))
                run=subprocess.run([exe,"--measure",url],env=env,capture_output=True,text=True,timeout=50,check=True)
                out=[json.loads(line) for line in run.stdout.splitlines() if line.lstrip().startswith("{")]
                assert len(out)==1 and out[0]["url"]==url and "panicked at" not in run.stderr,out
                title=json.loads(out[0]["title"])
                assert [value for _,value in title]==answers and all(t>0 for t,_ in title),title
                rows.append(dict(block=block,position=idx,build=key,load_ms=out[0]["load_ms"],
                                 cold=title[0][0],warm=title[1][0],measurement=out[0]))
        server.shutdown()
    logs=Path("results/page-errors.log")
    assert not logs.exists() or "panicked at" not in logs.read_text(errors="replace")
    Path("results",f"worker-{worker}.json").write_text(json.dumps(dict(host=host,rows=rows)))


def summarize():
    workers=[json.loads(Path("receipts",f"worker-{w}.json").read_text()) for w in (1,2,3)]
    runs={w["host"]["run"] for w in workers}
    assert len(runs)==1
    repo="repos/sanderlingbrowser/sanderling/actions/"
    jobs=json.loads(subprocess.check_output(["gh","api",repo+"runs/"+runs.pop()+"/jobs?per_page=100"]))["jobs"]
    identities=[]
    for index in (1,2,3):
        job,=(j for j in jobs if j["name"]==f"price ({index})" and j["conclusion"]=="success")
        logs=subprocess.check_output(["gh","api","--allow-escape-sequences",repo+f"jobs/{job['id']}/logs"]).decode(errors="replace")
        guid,=re.findall(r"Worker ID: \{([a-f0-9-]{36})\}",logs)
        identities.append(dict(worker=index,job=job["id"],provisioner=guid,start=job["started_at"],end=job["completed_at"]))
    assert len({j["provisioner"] for j in identities})==3
    assert max(j["start"] for j in identities)<min(j["end"] for j in identities)
    Path("receipts/workers.json").write_text(json.dumps(identities,indent=2))
    groups=[]
    for w,worker in enumerate(workers,1):
        assert worker["host"]["fixture"]==FIXT and worker["host"]["hashes"]==HASHES and worker["host"]["worker"]==w
        rows=worker["rows"]
        assert len(rows)==52
        blocks=[]
        for b in range(12):
            ordered=[r for r in rows if r["block"]==b]
            assert "".join(r["build"] for r in ordered)==ORDERS[(w-1+b)%4] and [r["position"] for r in ordered]==list(range(4))
            blocks.append({r["build"]:r for r in ordered})
        groups.append(blocks)
    result={}
    for metric in METRICS:
        result[metric]={}
        for ref in ("W","3","X"):
            # Pair F with each reference within its balanced block. Use one median log ratio
            # per VM and the three independent host estimates for the t interval.
            effects=[median(math.log(b["F"][metric]/b[ref][metric]) for b in blocks) for blocks in groups]
            avg=mean(effects); half=4.30265273*stdev(effects)/math.sqrt(3)
            pct=lambda a: 100*math.expm1(a)
            result[metric][ref]=dict(effect=pct(avg),ci95=[pct(avg-half),pct(avg+half)],
                workers=list(map(pct,effects)),faster_blocks=sum(b["F"][metric]<b[ref][metric] for blocks in groups for b in blocks),
                milliseconds={k:median(b[k][metric] for blocks in groups for b in blocks) for k in (ref,"F")})
    Path("receipts/summary.json").write_text(json.dumps(result,indent=2)); print(json.dumps(result))


if __name__=="__main__":
    assert os.environ.get("RUNNER_ENVIRONMENT")=="github-hosted"
    if sys.argv[1]=="measure": measure(int(sys.argv[2]))
    else: {"stage":stage,"summarize":summarize}[sys.argv[1]]()
