"""Map already captured main-thread IPs to actual instructions in both named-read handlers."""
from collections import Counter, defaultdict
import gzip
import json
import lzma
from pathlib import Path
import re
import subprocess
from zipfile import ZipFile
import profile_pr9_navigation33 as nav


def main():
    result=Path("result")
    result.mkdir()
    with ZipFile("navigation.zip") as src, ZipFile("original-symbols.zip") as old, ZipFile("merge.zip") as merge:
        identity=json.loads(old.read("identity.json"))
        Path("B.elf").write_bytes(lzma.decompress(old.read("rebuilt-with-symbols.elf.xz")))
        Path("X.elf").write_bytes(merge.read("sanderling"))
        assert nav.digest(Path("B.elf"))==identity["rebuilt"]["executable_sha256"]
        assert nav.digest(Path("X.elf"))==json.loads(src.read("symbols/identity.json"))["executable_sha256"]
        for key in "BX":
            symbols="rebuilt" if key=="B" else "symbols"
            table=src.read(symbols+"/nm.txt.xz")
            if key=="B":
                layout=identity["stripped"]["text"]
                assert table==old.read("nm.txt.xz")
                demangled=None
            else:
                layout=json.loads(src.read("symbols/layout.json"))
                demangled=json.loads(src.read("symbols/demangled.json"))
            bounds={}
            for line in lzma.decompress(table).decode(errors="replace").splitlines():
                r=line.split(maxsplit=3)
                if len(r)!=4 or r[2] not in ("t","T"): continue
                name=r[3] if demangled is None else demangled.get(r[3],"")
                normalized=re.sub(r"\[[0-9a-f]{16}\]|: u16","",name)
                if normalized=="j8executor::interp::short::<522>":
                    assert not bounds
                    begin,size=int(r[0],16),int(r[1],16)
                    bounds=dict(begin=begin,end=begin+size,symbol=name)
            assert bounds
            counts=defaultdict(Counter)
            for p in src.namelist():
                if not p.endswith(f"-{key}/visit.json"): continue
                meta=json.loads(src.read(p))
                maps=defaultdict(list)
                for line in gzip.decompress(src.read(p.replace("visit.json","samples.txt.gz"))).decode(errors="replace").splitlines():
                    if "PERF_RECORD_MMAP" in line:
                        m=nav.MAP.search(line)
                        if m and m[5].strip()==meta["exe"]:
                            start,size,offset=(int(m[i],16) for i in (2,3,4))
                            maps[int(m[1])].append((start,start+size,offset))
                        continue
                    m=nav.SAMPLE.match(line)
                    if not m: continue
                    comm,pid,_,sec,ns,ip,_,dso=m.groups()
                    if comm.strip()!="Script#1" or not 0<=int(sec)*10**9+int(ns)-meta["response"]<250_000_000 or Path(dso).name!="sanderling": continue
                    at=int(ip,16)
                    for start,end,offset in reversed(maps[int(pid)]):
                        if start<=at<end:
                            pc=layout["vma"]+offset-layout["offset"]+at-start
                            if bounds["begin"]<=pc<bounds["end"]: counts[meta["page"]][pc]+=1
                            break
            asm=subprocess.check_output(["objdump","-d","-M","intel","--no-show-raw-insn",
                f"--start-address={bounds['begin']}",f"--stop-address={bounds['end']}",key+".elf"],text=True)
            seen=set()
            with (result/(key+".asm")).open("w") as f:
                f.write(f"Pricing and reports samples, then instruction. {bounds}\n")
                for line in asm.splitlines():
                    m=re.match(r"^\s*([a-f0-9]+):",line)
                    if m:
                        pc=int(m[1],16)
                        seen.add(pc)
                        f.write(f"{counts['pricing'][pc]:4} {counts['reports'][pc]:4}  {line}\n")
            assert all(set(c)<=seen for c in counts.values())
            (result/(key+".json")).write_text(json.dumps(dict(bounds=bounds,totals={k:sum(c.values()) for k,c in counts.items()}),indent=2))


if __name__=="__main__": main()
