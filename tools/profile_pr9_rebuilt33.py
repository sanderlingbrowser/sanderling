"""Sample the measured PR, its separately labelled reconstruction, and the current merge on one VM."""
from collections import Counter, defaultdict
import csv
import gzip
import hashlib
import json
import lzma
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import sys
from zipfile import ZipFile

import profile_pr9_navigation33 as nav
from review_pr9_native_leaves33 import group, matches

B = "076e12343fe09b5886f1808b3344d1ca71e522d52e39df71a7481216bbdac9d6"


def stage():
    # The two measured archives still exist after the original build workflow's later
    # integration step failed. Replay the exact artifacts identified in the CPU study.
    def recorded(data,mode,deadline):
        assert data["run"]==53248145570 and data["artifact"]=="linux-pr9-merge33-symbols" and mode=="artifact"
        repo="repos/sanderlingbrowser/sanderling/actions/runs/53248145570/artifacts"
        listed=json.loads(subprocess.check_output(["gh","api",repo]))["artifacts"]
        pins = {18446875419:"sha256:87c1ea832ed90e5d727411a66f7c21061ffc6ded7d72ce817c283c2dae8b2243",
                18445917677:"sha256:38f0d554809cc22af18550052de3cd2b175cb87c72d15264d6d2799775fc4cc7"}
        assert {d["id"]:d["digest"] for d in listed if d["id"] in pins and not d["expired"]}==pins
    nav.wait = recorded
    nav.stage()
    assert nav.digest(Path("engines/X/sanderling"))=="fa063c76efcec786626c0007f15f23802084d494ebfb87979bcd65a55f501abb"
    with Path("recovered.zip").open("wb") as out:
        subprocess.run(["gh","api","repos/sanderlingbrowser/sanderling/actions/artifacts/18448795510/zip"],stdout=out,check=True)
    assert nav.digest(Path("recovered.zip")) == "8f1bb5f40377299045641182af3ea2d9b355cdb34fe8b2875ee0f2f3f10dfdda"
    symbols = Path("results/rebuilt")
    symbols.mkdir()
    with ZipFile("recovered.zip") as data:
        for name in ("identity.json","nm.txt.xz"):
            (symbols/name).write_bytes(data.read(name))
        Path("prestrip").write_bytes(lzma.decompress(data.read("rebuilt-with-symbols.elf.xz")))
    identity = json.loads((symbols/"identity.json").read_text())
    assert identity["whole_text_match"] is False and identity["stripped"]["executable_sha256"] == B
    assert nav.digest(Path("prestrip")) == identity["rebuilt"]["executable_sha256"]
    new = Path("engines/B/sanderling")
    shutil.copytree("engines/W",new.parent)
    strip = shutil.which("llvm-strip") or shutil.which("strip")
    subprocess.run([strip,"--strip-all","-o",new,"prestrip"],check=True)
    new.chmod(0o755)
    assert nav.digest(new) == B
    # The fresh W reconstruction is a distinct benchmark subject.
    builds = Path("results/builds.json")
    info = json.loads(builds.read_text())
    info["hashes"]["B"] = B
    nav.save(builds,info)


def schedule():
    for pair,order in enumerate(("WBX","XBW","BXW","WXB","XWB","BWX")):
        for page in (("pricing","reports") if pair % 2 == 0 else ("reports","pricing")):
            for label in order:
                yield pair,page,label


def review():
    hashes = json.loads(Path("results/builds.json").read_text())["hashes"]
    syms = {"X":Path("results/symbols"),"B":Path("results/rebuilt")}
    x = json.loads((syms["X"]/"layout.json").read_text())
    b = json.loads((syms["B"]/"identity.json").read_text())
    layouts = {"X":x,"B":b["stripped"]["text"]}
    events, addresses = [],defaultdict(set)
    visits, performance = Counter(),[]
    for pair,page,key in schedule():
        folder = Path("results",f"{pair}-{page}-{key}")
        meta = json.loads((folder/"visit.json").read_text())
        assert meta["sha256"] == hashes[key]
        libs = defaultdict(list)
        visits[page,key] += 1
        values = json.loads(meta["measurement"]["title"])
        performance.append((pair,page,key,meta["measurement"]["load_ms"],*[v[0] for v in values]))
        assert all(not nav.LOSS.search((folder/log).read_text()) for log in ("script.log","record.log"))
        with gzip.open(folder/"samples.txt.gz","rt",errors="replace") as f:
            for line in f:
                if "PERF_RECORD_MMAP" in line:
                    m=nav.MAP.search(line.rstrip())
                    if m and m[5].strip() == meta["exe"]:
                        start,size,offset = [int(m[i],16) for i in (2,3,4)]
                        libs[int(m[1])].append((start,start+size,offset))
                    continue
                m=nav.SAMPLE.match(line.rstrip())
                if not m: continue
                comm,pid,_,sec,nanos,ip,_,dso = m.groups()
                stamp = int(sec)*10**9+int(nanos)-meta["response"]
                if comm.strip() != "Script#1" or not 0 <= stamp < 250_000_000: continue
                module = PurePosixPath(dso).name
                pc = None
                if module=="sanderling" and key in layouts:
                    layout = layouts[key]
                    addr = int(ip,16)
                    for start,end,offset in reversed(libs[int(pid)]):
                        pos = offset+addr-start-layout["offset"]
                        if start<=addr<end and 0<=pos<layout["size"]:
                            pc = layout["vma"]+pos
                            addresses[key].add(pc)
                            break
                if module=="sanderling": other = "[executable gaps or aliases]"
                elif re.fullmatch(r"perf-\d+\.map",module): other = "[runtime-generated code]"
                else: other = "["+module+"]"
                events.append((pair,page,key,pc,other))
    assert len(performance)==36 and all(v==6 for v in visits.values())
    lookup = {}
    for key in ("B","X"):
        folder = syms[key]
        table = (folder/"nm.txt.xz").read_bytes()
        expected = b["map_sha256"] if key=="B" else x["symbols_sha256"]
        assert hashlib.sha256(table).hexdigest() == expected
        demangled = None
        if key=="X":
            # The original map is mangled; use the same host's Rust demangler.
            hits = nav.resolve(folder,addresses[key],True)
            lookup[key] = {pc:re.sub(r"\[[0-9a-f]{16}\]|::h[0-9a-f]{16}$","",row[1]) for pc,row in hits.items() if row[1]}
        else: lookup[key] = matches(table,addresses[key],demangled)
    groups,leaves,by_pair = Counter(),Counter(),Counter()
    for pair,page,key,pc,other in events:
        leaf = lookup.get(key,{}).get(pc,other)
        leaf = re.sub(r"(\d+): (u16|usize|u8|u32)(?=[>,])",r"\1",leaf)
        groups[page,group(leaf),key] += 1
        leaves[page,leaf,key] += 1
        by_pair[page,pair,group(leaf),key] += 1
    for name,counter in (("group",groups),("leaf",leaves),("paired",by_pair)):
        with Path("results",name+".csv").open("w",newline="") as f:
            out = csv.writer(f)
            out.writerow((("page","pair","name") if name=="paired" else ("page","name")) + ("W samples","B samples","X samples"))
            for prefix in sorted({k[:-1] for k in counter}):
                out.writerow((*prefix,*(counter[(*prefix,key)] for key in "WBX")))
    with Path("results","page-costs.csv").open("w",newline="") as f:
        out = csv.writer(f)
        out.writerow(("pair","page","build","load_ms","script_ms","repeat_ms_if_present"))
        out.writerows(performance)


if __name__ == "__main__":
    assert os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
    nav.schedule = schedule
    {"stage":stage,"record":nav.record,"review":review}[sys.argv[1]]()
