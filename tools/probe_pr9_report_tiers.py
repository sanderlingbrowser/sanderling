from collections import Counter
from hashlib import sha256
from http.server import HTTPServer
import json,lzma,re,shutil,subprocess,sys,tarfile,threading,time
from pathlib import Path
from zipfile import ZipFile
from bench_jit import Page
from inspect_pr9_keys_returns import checked_artifact
from probe_pr9_inline_metadata import GatedPage,content_processes
from probe_pr9_every_routes import DIGESTS,instructions,layout,digest
from pr9_report_tier_page import EXPECTED,ORIGINAL,PREFIX,SUFFIX,observer,timed

OUT=Path("receipt")
def save(n,d):(OUT/n).write_text(json.dumps(d,indent=2))

def stage():
    with checked_artifact("53268010027","linux-pr9-weak33-verified") as z,z.open("engines.tar") as raw,tarfile.open(fileobj=raw,mode="r|") as t:
        for m in t:
            p=Path(m.name)
            if len(p.parts)>2 and p.parts[:2] in [("engines","W"),("engines","_")] and m.isfile():
                assert not p.is_absolute() and ".." not in p.parts
                p.parent.mkdir(exist_ok=True,parents=True)
                with p.open("wb") as dest:shutil.copyfileobj(t.extractfile(m),dest)
                if p.name=="sanderling":p.chmod(0o755)
    apps={k:Path("engines",k,"sanderling").resolve() for k in ["W","_"]}
    assert all(digest(p)==DIGESTS[k] for k,p in apps.items())
    return apps

def offsets(apps):
    with checked_artifact("53261680547","linux-pr9-plain33-symbols") as z:
        assert json.loads(z.read("identity.json"))["executable_sha256"]==DIGESTS["_"]
        a=lzma.decompress(z.read("nm.txt.xz")).decode().splitlines()
    with Path("W-reference.zip").open("wb") as f:
        subprocess.run(["gh","api","repos/sanderlingbrowser/sanderling/actions/artifacts/18448795510/zip"],stdout=f,check=True)
    assert digest(Path("W-reference.zip"))=="8f1bb5f40377299045641182af3ea2d9b355cdb34fe8b2875ee0f2f3f10dfdda"
    with ZipFile("W-reference.zip") as z:
        b=lzma.decompress(z.read("nm.txt.xz")).decode().splitlines()
        ref=Path("W-reference");ref.write_bytes(lzma.decompress(z.read("rebuilt-with-symbols.elf.xz")))
        assert digest(ref)==json.loads(z.read("identity.json"))["rebuilt"]["executable_sha256"]
    result={}
    for label,src,nm in [("_",apps["_"],a),("W",ref,b)]:
        size,va,off=layout(src); target_size,target_va,target_off=layout(apps[label])
        target=apps[label].read_bytes()[target_off:target_off+target_size]
        result[label]={}
        for name in ("hot","ask"):
            symbolic=[s for s in nm if (s.endswith("8Executor3"+name) and "10j8executor7machine" in s) or
                      s.endswith("<j8executor::Executor>::"+name)]
            s,=symbolic;start,length=[int(k,16) for k in s.split()[:2]]
            if label=="_":
                result[label][name]=off+start-va;continue
            source=instructions(src,start,length)
            # Match the first 128 normalized instructions at a unique known start
            # as well as relocation-insensitive raw bytes. Exact mode checks the full body.
            norm=lambda seq:[(pc,n,op,raw if fixed else None) for pc,n,op,raw,fixed in seq]
            head=source[:128];runs=[];current=None
            for pc,n,op,data,fixed in head:
                if not fixed:current=None;continue
                if current is None:current=[pc,bytearray()];runs.append(current)
                current[1].extend(data)
            shift,needle=max(runs,key=lambda r:len(r[1]))
            assert len(needle)>=12
            at=0;found=[]
            while (hit:=target.find(needle,at))>=0:
                at=hit+1;pos=hit-shift
                if pos<0 or pos+length>len(target):continue
                try:match=instructions(apps[label],target_va+pos,length)
                except AssertionError:continue
                if norm(match[:len(head)])==norm(head):found.append((pos,norm(source)==norm(match)))
            if len(found)==1:
                pos,full=found[0]
                result[label][name]=target_off+pos
                save("W-"+name+"-match.json",{"symbol":s,"full_match":full,"unique_first_instructions":len(head),"anchor_bytes":len(needle),"exact_file_offset":target_off+pos})
            else:
                # This is a separately identified build on identical W source;
                # keep this outcome distinct from the true packaged timings.
                result[label]["fallback"]=True
                break
        if result[label].get("fallback"):
            apps[label]=Path("engines/W/reference");shutil.copyfile(ref,apps[label]);apps[label].chmod(0o755);apps[label]=apps[label].resolve()
            for name in ("hot","ask"):
                picks=[s for s in b if s.endswith("8Executor3"+name) and "10j8executor7machine" in s or s.endswith("<j8executor::Executor>::"+name)]
                assert len(picks)==1,picks
                result[label][name]=off+int(picks[0].split()[0],16)-va
    save("images.json",{k:{"sha256":digest(v),**result[k]} for k,v in apps.items()})
    return result

def trace(server,exe,kind,code,fields,points,prefix):
    server.pages={"/go":observer() if kind=="observer" else ORIGINAL}
    server.started,server.release=threading.Event(),threading.Event()
    browser=subprocess.Popen([str(exe),"--measure",f"http://127.0.0.1:{server.server_port}/go"],text=True,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
    obs={}
    try:
        assert server.started.wait(25)
        now=last=time.monotonic()
        while time.monotonic()-now<28:
            for pid in content_processes(exe):
                if pid in obs:continue
                base=OUT/(prefix+"-"+str(pid));ready=base.with_suffix(".ready");log=base.with_suffix(".log");receipt=base.with_suffix(".json")
                inp=dict(path=str(exe),kind=kind,layout=fields,codes=code,prefix=PREFIX,suffix=SUFFIX,ready=str(ready),receipt=str(receipt),**points)
                ex=["set pagination off","set confirm off","set print thread-events off","set debuginfod enabled off","handle SIGPIPE SIGUSR1 SIGUSR2 nostop noprint pass","source tools/pr9_report_tier_gdb.py"]
                with log.open("w") as f:g=subprocess.Popen(["sudo","-n","env","TRACE_INPUT="+json.dumps(inp),"gdb","-q","-nx","--batch","-p",str(pid),*(x for e in ex for x in ["-ex",e])],stdout=f,stderr=subprocess.STDOUT)
                obs[pid]=(g,ready,log,receipt);last=time.monotonic()
            if obs and all(x[1].exists() for x in obs.values()) and time.monotonic()-last>1:break
            time.sleep(.1)
        assert obs and all(x[1].exists() for x in obs.values()),obs
    finally:server.release.set()
    stdout,stderr=browser.communicate(timeout=120);(OUT/(prefix+"-output.txt")).write_text(stdout+stderr)
    assert browser.returncode==0 and json.loads(json.loads(stdout)["title"])[0][1]==EXPECTED[0]
    for g,_,log,receipt in obs.values():
        assert g.wait(timeout=25)==0 and receipt.exists(),log.read_text()[-1000:]
        d=json.loads(receipt.read_text())
        print(prefix,Counter((e["func"],e["kind"]) for e in d["events"]),d["errors"][:1],flush=True)
    return [json.loads(v[3].read_text()) for v in obs.values()]

def main():
    OUT.mkdir(exist_ok=True)
    apps=stage()
    if sys.argv[1]=="time":
        with HTTPServer(("127.0.0.1",0),Page) as server:
            threading.Thread(target=server.serve_forever,daemon=True).start();summary=[]
            for i in range(16):
                for label in (["W","_"] if i%2==0 else ["_","W"]):
                    for mode,page in [("original",ORIGINAL),("timed",timed(i))]:
                        server.pages={"/go":page}
                        r=subprocess.run([str(apps[label]),"--measure",f"http://127.0.0.1:{server.server_port}/go"],text=True,capture_output=True,timeout=90,check=True)
                        row,=json.loads(json.loads(r.stdout)["title"]);assert row[1]==EXPECTED[0]
                        if mode=="timed":assert sum(x[0] for x in row[2])==375
                        summary.append([i,label,mode,*row]);save("timings.json",summary)
            server.shutdown()
        return
    with checked_artifact("53281412088","pr9-report-tiers33-trace") as z:
        for label in ("W","_"):
            name=label+"-layout.txt";(OUT/name).write_bytes(z.read(name))
    points=offsets(apps)
    with HTTPServer(("127.0.0.1",0),GatedPage) as server:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        full=[]
        for label,exe in apps.items():
            text=(OUT/(label+"-layout.txt")).read_text()
            fields={k:int(v) for k,v in re.findall(r"(\w+)=(\d+)",next(l for l in text.splitlines() if l.startswith("LAYOUT ")))}
            for i,kind in enumerate(["original","observer","observer","observer"]):
                code={k:[int(w,16) for w in seq.split(",")] for k,seq in re.findall("^CODE "+kind+r" (\w+) ([0-9a-f,]+)",text,re.M)}
                assert set(code)=={"read","add"},code
                full.append([label,i,kind,trace(server,exe,kind,code,fields,points[label],f"{label}-{i}-{kind}")])
                save("transitions.json",full)
        server.shutdown()
    assert all(not r["errors"] and any(e["kind"]=="entered" for e in r["events"]) for _,_,_,rs in full for r in rs)

if __name__=="__main__":main()
