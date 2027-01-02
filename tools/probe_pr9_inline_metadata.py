"""Read actual inline-selector results from the existing ordinary browser packages."""
from collections import Counter
from hashlib import sha256
from http.server import HTTPServer
import json
import lzma
import os
from pathlib import Path
import re
import shlex
import subprocess
import threading

from bench_engine import workload
from bench_jit import Page
from inspect_pr9_keys_returns import stage, checked_artifact

OUT=Path("receipt")
def save(name,value): (OUT/name).write_text(json.dumps(value,indent=2))
def print_int(i):return hex(i)
def read(at,base):return f"+u{at}({base})"
def strings(s):return {k:int(v,0) for k,v in re.findall(r"\b(\w+)=(0x[0-9a-fA-F]+|\d+)",s)}
def raw(line):
    subprocess.run(["sudo","-n","tee","-a","/sys/kernel/tracing/uprobe_events"],input=line+"\n",text=True,stdout=subprocess.DEVNULL,check=True)

def register(app,symbols,rev,label,L,codes):
    with symbols:
        meta=json.loads(symbols.read("identity.json"));rows=lzma.decompress(symbols.read("nm.txt.xz")).decode().splitlines()
    assert meta["revision"]==rev and meta["executable_sha256"]==sha256(app.read_bytes()).hexdigest()
    sec=meta["text"];line,=[l for l in rows if re.search(r"11j8cranelift6script6merged$",l)]
    va,sz=[int(i,16) for i in line.split()[:2]]
    hdr=subprocess.check_output(["objdump","-h",str(app)],text=True)
    m=re.search(r"^\s*\d+\s+\.text\s+([0-9a-f]+)\s+([0-9a-f]+)\s+[0-9a-f]+\s+([0-9a-f]+)",hdr,re.M)
    assert (int(m[1],16),int(m[2],16))==(sec["size"],sec["vma"])
    bias=int(m[3],16)-sec["vma"]
    asm=subprocess.check_output(["objdump","-d","--no-show-raw-insn",f"--start-address={va}",f"--stop-address={va+sz}",str(app)],text=True)
    (OUT/(label+"-selector.s")).write_text(asm)
    rets=[int(m[1],16) for m in re.finditer(r"^\s*([0-9a-f]+):\s+retq?\s*$",asm,re.M)]
    assert rets
    group="m33"+label
    tags=[]
    def add(name,where,fields):
        event=group+":"+name
        raw(f"p:{group}/{name} {app}:0x{where+bias:x} "+" ".join(key+"="+val+":x64" for key,val in fields))
        tags.append(event)
    try:
        src=read(L["job"],"%si"); data=read(L["data"],src)
        fields=[("n",read(L["count"],src))]+[("w"+str(i),read(8*i,data)) for i in range(max(len(x) for x in codes.values()))]
        add("enter",va,fields)
        ret=[("n",read(L["vlen"],"%ax"))]
        vec=read(L["vptr"],"%ax")
        for i in range(3):
            ent=read(i*L["stride"]+L["called"],vec)
            child=read(L["child"],ent);words=read(L["data"],child)
            ret.extend([("n"+str(i),read(L["count"],child)),("pc"+str(i),read(L["pc"],ent)),("up"+str(i),read(i*L["stride"]+L["up"],vec))])
            ret.extend([("c"+str(i)+"w"+str(k),read(k*8,words)) for k in range(len(codes["predicate"]))])
        for i,pc in enumerate(rets):add("leave"+str(i),pc,ret)
    except:
        for event in reversed(tags):raw("-:"+event.replace(":","/"))
        raise
    return tags

def study(label,run,name,rev,L,codes):
    app=stage(label,run,name,rev)
    tags=register(app,checked_artifact(run,name+"-symbols"),rev,label,L,codes);perf=os.environ['PERF']
    try:
        original,_,expected=workload("reports")
        assert sha256(original).hexdigest()=="f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb"
        cond=b'FLAGS.every((flag) => typeof report[flag] === "boolean")'
        assert original.count(cond)==1
        skipped=original.replace(cond,b"true")
        env=[f"{k}={os.environ[k]}" for k in ("PATH","HOME","USER","LOGNAME","DISPLAY","XAUTHORITY","LANG","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS") if k in os.environ]
        jobs=[]
        with HTTPServer(("127.0.0.1",0),Page) as s:
            threading.Thread(target=s.serve_forever,daemon=True).start()
            for i,html in enumerate([skipped,original,original,original]):
                s.pages={"/go":html};p=Path(label+str(i)+".data")
                command=["sudo","-n",perf,"record","-c","1","-e",",".join(tags),"-o",str(p),"--","setpriv",f"--reuid={os.getuid()}",f"--regid={os.getgid()}","--init-groups","env","-i",*env,str(app),"--measure",f"http://127.0.0.1:{s.server_port}/go"]
                result=subprocess.run(command,text=True,capture_output=True,timeout=90);(OUT/f"{label}-{i}.log").write_text(result.stderr)
                assert result.returncode==0 and [v[1] for v in json.loads(json.loads(result.stdout)["title"])]==expected
                data=subprocess.check_output(["sudo","-n",perf,"script","-i",str(p),"--ns","--show-lost-events","-F","tid,time,event,trace"],text=True)
                assert "PERF_RECORD_LOST" not in data
                pattern=re.compile(r"^\s*(\d+)\s+\d+\.\d+:\s+m33"+label+":(enter|leave\d+):\s+(.*)$")
                live={};counts=Counter();pairs=[]
                for line in data.splitlines():
                    m=pattern.match(line)
                    if not m:continue
                    tid,event,attrs=m.groups();d=strings(attrs)
                    if event=="enter":
                        assert tid not in live
                        root=next((nm for nm,words in codes.items() if d.get("n")==len(words) and all(d.get("w"+str(j))==v for j,v in enumerate(words))),None)
                        live[tid]=root;counts["jobs"]+=1
                    else:
                        assert tid in live
                        root=live.pop(tid)
                        if not root:continue
                        n=d["n"];assert n<512
                        children=[]
                        for j in range(min(n,3)):
                            is_cb=d.get("n"+str(j))==len(codes["predicate"]) and all(d.get("c"+str(j)+"w"+str(k))==v for k,v in enumerate(codes["predicate"]))
                            children.append({"predicate":is_cb,"pc":d["pc"+str(j)]&0xffffffff,"up":d["up"+str(j)]&0xffffffff})
                        pairs.append(dict(root=root,selected=n,children=children))
                (OUT/f"{label}-{i}-schema.txt").write_text("\n".join(data.splitlines()[:3]))
                assert not live and counts["jobs"]>0,(counts,live,data[:400])
                row=dict(page="skip" if i==0 else "original",jobs=counts["jobs"],selected=pairs)
                jobs.append(row);save(label+"-inline.json",jobs);print(label,row,flush=True)
                p.unlink()
            s.shutdown()
        assert any(any(j["root"] in ("every","everyValue") for j in r["selected"]) for r in jobs if r["page"]=="original"),jobs
    finally:
        for event in reversed(tags):raw("-:"+event.replace(":","/"))

def main():
    s=(OUT/"layout.txt").read_text()
    L=strings(next(l for l in s.splitlines() if l.startswith("LAYOUT ")))
    codes={k:[int(w,16) for w in seq.split(",")] for k,seq in re.findall(r"^CODE (\w+) ([0-9a-f,]+)",s,re.M)}
    assert set(codes)=={"every","everyValue","predicate"} and 4<=len(codes["predicate"])<=16
    qty=[("base","53261680547","linux-pr9-plain33","4718ab0cd35b6c95b354b792460b8c771018e6a8"),
         ("candidate","53272750872","linux-pr9-every33","dc2930fe09e2e50e0d48304d973e8e6dfdf3e859")]
    for row in qty:study(*row,L,codes)

if __name__=="__main__":main()
