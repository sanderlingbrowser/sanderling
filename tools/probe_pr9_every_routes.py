"""Count entries on released browsers. No timing from these traced processes is scored."""
from collections import Counter
from hashlib import sha256
from http.server import HTTPServer
import json
import lzma
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import threading
import time
from zipfile import ZipFile

from bench_engine import workload
from bench_jit import Page
from inspect_pr9_keys_returns import checked_artifact

OUT=Path("receipt")
NAMES=("every","pred_fast","drive","ready","visit")
DIGESTS={"3":"15c88771a7751cea666f944a4a5e81a75e6630afba2b104617c286f77e4de0d9",
         "W":"3950059e83441a9f2bad4223b75efb2b973ddc3117cc8ac8a24eca77f0b045c6",
         "_":"2f9ca132b4b0d8952b9ba31e3785de5b12d93ea0cfafba3fff8d053e75925c59"}
def save(n,x): (OUT/n).write_text(json.dumps(x,indent=2))
def digest(p): return sha256(p.read_bytes()).hexdigest()

def layout(p):
    asm=subprocess.check_output(["objdump","-h",str(p)],text=True)
    m=re.search(r"^\s*\d+\s+\.text\s+([0-9a-f]+)\s+([0-9a-f]+)\s+[0-9a-f]+\s+([0-9a-f]+)",asm,re.M)
    return tuple(int(m[i],16) for i in (1,2,3))

def instructions(p,start,size):
    dis=subprocess.check_output(["objdump","-dw",f"--start-address={start}",f"--stop-address={start+size}",str(p)],text=True)
    ops=[]
    for line in dis.splitlines():
        if not (m:=re.match(r"^\s*([0-9a-f]+):\s*\t([0-9a-f ]+)\t\s*(.+?)\s*$",line)):continue
        pc=int(m[1],16); raw=bytes.fromhex(m[2]); text=m[3].split("#")[0].strip().split(" <",1)[0].strip()
        normalized=text; fixed=True
        if (branch:=re.match(r"^((?:(?:data16|bnd)\s+)*(?:j\w+|callq?))\s+([0-9a-f]+)$",text)):
            target=int(branch[2],16)
            normalized=(branch[1],"local",target-start) if start<=target<start+size else (branch[1],"external")
            fixed=start<=target<start+size
        if "(%rip)" in text:
            normalized=re.sub(r"-?0x[0-9a-f]+\(%rip\)","<target>(%rip)",text)
            fixed=False
        ops.append((pc-start,len(raw),normalized,raw,fixed))
    assert ops and ops[0][0]==0 and ops[-1][0]+ops[-1][1]==size,(p,start,size,ops[-2:])
    return ops

def match(src,dst,rows):
    length,base,off=layout(src)
    target_size,target_vma,target_off=layout(dst)
    target=dst.read_bytes()[target_off:target_off+target_size]
    identified={}
    for fun in NAMES:
        line,=[line for line in rows if re.search(rf"(?:6Arrays{len(fun)}{fun}|::Arrays>::{fun})$",line)]
        va,sz=(int(n,16) for n in line.split()[:2])
        ss=instructions(src,va,sz)
        signature=lambda ins:[(n,sz,repr(op),raw.hex() if fixed else "") for n,sz,op,raw,fixed in ins]
        runs=[]; tail=None
        for pos,n,op,raw,fixed in ss:
            if not fixed:tail=None;continue
            if tail is None:tail=[pos,bytearray()];runs.append(tail)
            tail[1].extend(raw)
        shift,needle=max(runs,key=lambda r:len(r[1]))
        assert len(needle)>=6
        where=0; matches=[]
        while (hit:=target.find(needle,where))>=0:
            where=hit+1; at=hit-shift
            if at<0 or at+sz>target_size:continue
            try: ds=instructions(dst,target_vma+at,sz)
            except AssertionError:continue
            if signature(ds)==signature(ss):matches.append(at)
        identified[fun]={"reference":va,"size":sz,"anchor_bytes":len(needle),"matches":len(matches),"normalized_digest":sha256(repr(signature(ss)).encode()).hexdigest()}
        if len(matches)==1: identified[fun]["offset"]=matches[0]+target_off
    return identified

def prepare():
    # The scored package bundle supplies the release resources as well as each executable.
    with checked_artifact("53268010027","linux-pr9-weak33-verified") as z:
        with z.open("engines.tar") as file,tarfile.open(fileobj=file,mode="r|") as t:
            for m in t:
                path=Path(m.name)
                if len(path.parts)>2 and path.parts[:2] in [("engines",k) for k in DIGESTS] and m.isfile():
                    assert not path.is_absolute() and ".." not in path.parts
                    path.parent.mkdir(parents=True,exist_ok=True)
                    with path.open("wb") as out:shutil.copyfileobj(t.extractfile(m),out)
                    if path.name=="sanderling":path.chmod(0o755)
    for label,h in DIGESTS.items():assert digest(Path("engines",label,"sanderling"))==h
    with checked_artifact("53261680547","linux-pr9-plain33-symbols") as z:
        ids=json.loads(z.read("identity.json")); assert ids["executable_sha256"]==DIGESTS["_"]
        rows=lzma.decompress(z.read("nm.txt.xz")).decode().splitlines()
    # The exact W archive is stripped. Its symbolized reference is a separately identified reconstruction.
    with Path("rebuilt.zip").open("wb") as out:
        subprocess.run(["gh","api","repos/sanderlingbrowser/sanderling/actions/artifacts/18448795510/zip"],stdout=out,check=True)
    assert digest(Path("rebuilt.zip"))=="8f1bb5f40377299045641182af3ea2d9b355cdb34fe8b2875ee0f2f3f10dfdda"
    with ZipFile("rebuilt.zip") as z:
        info=json.loads(z.read("identity.json"))
        src=Path("W-reference"); src.write_bytes(lzma.decompress(z.read("rebuilt-with-symbols.elf.xz")))
        assert digest(src)==info["rebuilt"]["executable_sha256"]
        br=lzma.decompress(z.read("nm.txt.xz")).decode().splitlines()
    sources={"3":(Path("engines/_/sanderling"),rows),"W":(src,br)}
    maps={}
    for label,(ref,symbols) in sources.items():
        target=Path("engines",label,"sanderling")
        maps[label]=match(ref,target,symbols)
        save("symbols.json",maps);print(label,maps[label],flush=True)
    return maps

class Observe(Page):
    def do_GET(self):
        if self.path.startswith("/phase/"):
            self.server.marks[int(self.path.rsplit("/",1)[1])]=time.monotonic_ns()
            self.send_response(204);self.end_headers();return
        super().do_GET()

def pages():
    original,_,expected=workload("reports")
    assert sha256(original).hexdigest()=="f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb"
    old=b'FLAGS.every((flag) => typeof report[flag] === "boolean")'
    loop=b'for(let i=0;i<6000;i++){'
    assert original.count(old)==original.count(loop)==1
    marker=b'if(i===0||i===1000||i===5000){const x=new XMLHttpRequest();x.open("GET","/phase/"+i,false);x.send();}'
    probe=b'<!doctype html><script>let ok=0; const a=[1,2,3]; for(let i=0;i<24;i++) if(a.every(x=>x>0)) ++ok;document.title=String(ok);</script>'
    return {"blank":b'<!doctype html><title>blank</title>',"calibration":probe,"original":original,"skip":original.replace(old,b"true"),"phases":original.replace(loop,loop+marker)},expected

def count(label,mapped):
    app=Path("engines",label,"sanderling").resolve()
    perf=os.environ["PERF"]; events=[]; prefix="rr33"
    all_pages,expected=pages()
    with HTTPServer(("127.0.0.1",0),Observe) as srv:
        threading.Thread(target=srv.serve_forever,daemon=True).start()
        url=f"http://127.0.0.1:{srv.server_port}/go"
        env=[f"{k}={os.environ[k]}" for k in ("PATH","HOME","USER","LOGNAME","DISPLAY","XAUTHORITY","LANG","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS") if k in os.environ]
        jobs=[]
        try:
            for fun,m in mapped.items():
                if "offset" not in m: continue
                ev=prefix+":"+fun
                subprocess.run(["sudo","-n",perf,"probe","-x",str(app),"--add",f'{ev}=0x{m["offset"]:x}'],check=True)
                events.append(ev)
                table=subprocess.check_output(["sudo","-n","cat","/sys/kernel/tracing/uprobe_events"],text=True)
                line,=[s for s in table.splitlines() if ev.replace(":","/")+" " in s]
                assert int(line.split()[1].rsplit(":",1)[1],16)==m["offset"]
            assert events,(label,events)
            for i,what in enumerate(("blank","calibration","skip","original","phases","original","skip","phases","original")):
                srv.pages={"/go":all_pages[what]};srv.marks={}
                out=f"{label}-{i}.data"
                proc=subprocess.run(["sudo","-n",perf,"record","-k","mono","-c","1","-m","1024","-e",",".join(events),"-o",out,"--","setpriv",f"--reuid={os.getuid()}",f"--regid={os.getgid()}","--init-groups","env","-i",*env,str(app),"--measure",url],text=True,capture_output=True,timeout=100)
                (OUT/f"{label}-{i}.log").write_text(proc.stderr)
                title=json.loads(proc.stdout)["title"];assert proc.returncode==0
                if what in ("calibration","blank"):assert title=={"blank":"blank","calibration":"24"}[what],title
                else:assert [a[1] for a in json.loads(title)]==expected,title
                text=subprocess.check_output(["sudo","-n",perf,"script","-i",out,"--ns","--show-lost-events","-F","time,event"],text=True)
                assert "PERF_RECORD_LOST" not in text and " LOST " not in text
                hits=[]
                for l in text.splitlines():
                    m=re.search(r"(\d+)\.(\d{9}):\s+rr33:(\w+):?",l)
                    if m:hits.append((int(m[1])*10**9+int(m[2]),m[3]))
                assert len(hits)==sum("rr33:" in l for l in text.splitlines())
                by_phase={}
                if what=="phases":
                    assert sorted(srv.marks)==[0,1000,5000]
                    starts=sorted((t,n) for n,t in srv.marks.items())
                    for a,b in [(None,0),(0,1000),(1000,5000),(5000,None)]:
                        lo=srv.marks.get(a,0);hi=srv.marks.get(b,10**25)
                        by_phase[str((a,b))]=dict(Counter(v for t,v in hits if lo<=t<hi))
                counts=dict(Counter(v for _,v in hits))
                row=dict(page=what,block=i,counts=counts,phase=by_phase,marks=srv.marks,title=title,html_sha256=sha256(all_pages[what]).hexdigest())
                jobs.append(row);save(label+"-counts.json",jobs);print(label,what,counts,by_phase,flush=True)
                if what=="calibration" and prefix+":every" in events:assert 0<counts.get("every",0)<=24,(label,counts)
                if what in ("blank","skip"):assert counts.get("every",0)==0,(label,counts)
                Path(out).unlink()
        finally:
            for event in reversed(events):subprocess.run(["sudo","-n",perf,"probe","--del",event],check=True)
            srv.shutdown()

if __name__=="__main__":
    OUT.mkdir()
    maps=prepare()
    failures={}
    for label,entries in maps.items():
        try: count(label,entries)
        except Exception as error:
            failures[label]=repr(error);save("failures.json",failures);print(label,error,flush=True)
    assert not failures,failures
