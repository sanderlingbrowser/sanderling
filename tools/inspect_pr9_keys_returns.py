"""Count original native-helper returns outside the scoring jobs."""
from collections import Counter
from hashlib import sha256
from http.server import HTTPServer
import json
import lzma
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import threading
import time
from zipfile import ZipFile

from bench_engine import workload
from bench_jit import Page

OUT = Path("receipt")
UNINIT = 0xfff5000000000000


def github(path):
    return subprocess.check_output(["gh", "api", "repos/sanderlingbrowser/sanderling/actions/" + path])


def checked_artifact(run, name):
    for attempt in range(95):
        data = json.loads(github(f"runs/{run}/artifacts?per_page=100"))
        matches = [i for i in data["artifacts"] if i["name"] == name and not i["expired"]]
        if matches:
            item, = matches
            assert str(item["workflow_run"]["id"]) == run
            dest = Path(name + ".zip")
            with dest.open("wb") as f:
                subprocess.run(["gh", "api", f"repos/sanderlingbrowser/sanderling/actions/artifacts/{item['id']}/zip"], stdout=f, check=True)
            assert "sha256:" + sha256(dest.read_bytes()).hexdigest() == item["digest"]
            (OUT / (name + ".json")).write_text(json.dumps(item))
            return ZipFile(dest)
        assert json.loads(github("runs/" + run))["status"] != "completed", name
        time.sleep(45)
    raise RuntimeError("archive did not arrive: " + name)


def stage(label, run, name, revision):
    directory = Path("browsers", label)
    directory.mkdir(parents=True)
    app = (directory / "sanderling").resolve()
    with checked_artifact(run, name) as z:
        assert z.read("revision.txt").decode().strip() == revision
        binary = z.read("sanderling")
        digest = sha256(binary).hexdigest()
        assert z.read("builds.sha256").decode().split() == [digest, "sanderling"]
        app.write_bytes(binary)
        app.chmod(0o755)
        (OUT / (label+"-sha256")).write_text(digest)
    shutil.copytree("lists", directory / "lists")
    (directory / "extensions").mkdir()
    shutil.copyfile("packaging/extensions.txt", directory / "extensions/README.txt")
    return app


def file_offset(app, symbols, revision):
    with symbols:
        ident = json.loads(symbols.read("identity.json"))
        assert ident["revision"] == revision and ident["executable_sha256"] == sha256(app.read_bytes()).hexdigest()
        rows = lzma.decompress(symbols.read("nm.txt.xz")).decode().splitlines()
    sec = ident["text"]
    asm = subprocess.check_output(["objdump","-h",str(app)],text=True)
    m = re.search(r"^\s*\d+\s+\.text\s+([0-9a-f]+)\s+([0-9a-f]+)\s+[0-9a-f]+\s+([0-9a-f]+)",asm,re.M)
    assert m and (int(m[1],16), int(m[2],16)) == (sec["size"],sec["vma"])
    off = int(m[3],16)
    assert sha256(app.read_bytes()[off:off+sec["size"]]).hexdigest() == sec["sha256"]
    keys = [s.split(maxsplit=3) for s in rows if re.search(r"j8executor7machine11keys_length(?:$|\.)",s)]
    (address, size, kind, name), = [r for r in keys if r[2] in ("t","T")]
    offset = int(address,16) - sec["vma"] + off
    assert off <= offset < off + sec["size"]
    (OUT / "probe.json").write_text(json.dumps(dict(name=name,elf_address=address,file_offset=offset,size=size)))
    start = int(address,16)
    asm = subprocess.check_output(["objdump","-d","--no-show-raw-insn",f"--start-address={start}",f"--stop-address={start+int(size,16)}",str(app)],text=True)
    (OUT/"helper.s").write_text(asm)
    rets = [int(m[1],16)-start+offset for m in re.finditer(r"^\s*([0-9a-f]+):\s+retq?\s*$",asm,re.M)]
    assert rets and len(set(rets)) == len(rets), asm
    return rets


def main():
    OUT.mkdir()
    control = stage("base","53261680547","linux-pr9-plain33","4718ab0cd35b6c95b354b792460b8c771018e6a8")
    revision = "9701ee582e1f660271a0f2a113e5c8842d79b56c"
    run, artifact = os.environ["FINAL_RUN"], os.environ["FINAL_ARTIFACT"]
    target = stage("candidate",run,artifact,revision)
    rets = file_offset(target, checked_artifact(run,artifact+"-symbols"),revision)
    perf = os.environ["PERF"]
    with HTTPServer(("127.0.0.1",0), Page) as server:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}/suite"
        src = Path("product/tests/j8-object-keys-length.js").read_bytes()
        (OUT / "fixture.sha256").write_text(sha256(src).hexdigest())
        server.pages = {"/suite": b"<!doctype html><body><script>try{document.title=("+src+b")}catch(e){document.title=String(e)+' '+e.stack}</script>"}
        for label, app in (("base",control),("candidate",target)):
            parity = subprocess.run([str(app),"--measure",url],text=True,capture_output=True,timeout=90)
            (OUT/(label+"-parity.json")).write_text(parity.stdout)
            (OUT/(label+"-parity.log")).write_text(parity.stderr)
            assert parity.returncode == 0 and json.loads(parity.stdout)["title"] == "keys length ok"
        trace = "/sys/kernel/tracing/uprobe_events"
        events=[]
        try:
            for i, offset in enumerate(rets):
                # These are ordinary entry uprobes at the final RET instructions. No return trampoline is installed.
                label=f"s33keys:ret{i}"
                result=subprocess.run(["sudo","-n",perf,"probe","-x",str(target),"--add",f"{label}=0x{offset:x} value=%ax:x64"],text=True,capture_output=True)
                print(result.stdout,result.stderr,flush=True)
                if result.returncode:
                    subprocess.run(["sudo","-n","tail","-12","/sys/kernel/tracing/error_log"],check=False)
                    raise RuntimeError("could not register the helper return instruction")
                registered=subprocess.check_output(["sudo","-n","cat",trace],text=True)
                line, = [l for l in registered.splitlines() if label.replace(":","/")+" " in l]
                assert int(line.split()[1].rsplit(":",1)[1],16)==offset and "value=" in line,line
                print(line,flush=True)
                events.append(label)
            env = [f"{k}={os.environ[k]}" for k in ("PATH","HOME","USER","LOGNAME","DISPLAY","XAUTHORITY","LANG","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS") if k in os.environ]
            base_cmd = ["setpriv",f"--reuid={os.getuid()}",f"--regid={os.getgid()}","--init-groups","env","-i",*env,str(target),"--measure",url]
            report,_,expected = workload("reports")
            assert sha256(report).hexdigest()=="f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb"
            # The tiny expression may be compiled as an escaping result. This calibration retains both
            # real consumers and changes only the width of validated records. Scored report bytes stay unchanged.
            before = b'const KEYS = [...FLAGS, "platform", "version"];'
            row = b"daily:true, monthly:i%6===0, new:false, day7:false, day30:false,"
            assert report.count(before) == report.count(row) == 1
            warm = report.replace(before, b'const KEYS = [...FLAGS, "platform", "version", "audit"];').replace(row,row + b" audit:true,")
            (OUT/"calibration.sha256").write_text(sha256(warm).hexdigest())
            blank = b"<!doctype html><title>blank</title>"
            observations = []
            for block in range(3):
                for name, html in (("blank",blank),("known",warm),("reports",report)):
                    server.pages={"/suite":html}
                    path=f"{name}-{block}.data"
                    cmd=["sudo","-n",perf,"record","-c","1","-m","1024","-e",",".join(events),"-o",path,"--",*base_cmd]
                    proc=subprocess.run(cmd,text=True,capture_output=True,timeout=120)
                    (OUT/f"{name}-{block}.log").write_text(proc.stderr)
                    assert proc.returncode==0,(name,proc.stderr[-800:])
                    title=json.loads(proc.stdout)["title"]
                    assert (title=="blank" if name=="blank" else [v for _,v in json.loads(title)]==expected),title
                    raw=subprocess.check_output(["sudo","-n",perf,"script","-i",path,"--show-lost-events","-F","event,trace"],text=True)
                    assert "PERF_RECORD_LOST" not in raw and " LOST " not in raw, "lost tracepoint records"
                    vals=[int(v,0) for v in re.findall(r"\bvalue=(0x[0-9a-fA-F]+|[0-9]+)",raw)]
                    assert len(vals)==sum(any(ev in l for ev in events) for l in raw.splitlines()),raw[:500]
                    sizes=Counter(); missed=0
                    for value in vals:
                        if value==UNINIT: missed+=1
                        else:
                            count=struct.unpack("=d",struct.pack("=Q",value))[0]
                            assert count.is_integer() and 0<=count<=2**32-1,(name,value,count)
                            sizes[int(count)]+=1
                    observations.append(dict(block=block,page=name,hits=dict(sizes),declines=missed,returns=len(vals)))
                    (OUT/"counts.json").write_text(json.dumps(observations,indent=2))
                    print(observations[-1],flush=True)
                    Path(path).unlink()
            for entry in observations:
                counts=entry["hits"]
                if entry["page"]=="blank":
                    assert entry["returns"]==0,entry
                else:
                    expected_width = 8 if entry["page"]=="known" else 7
                    assert counts.get(expected_width,0)>25 and counts.get(10,0)>25,entry
                    assert all(0<=width<=10 for width in counts),entry
        finally:
            for event in reversed(events):
                subprocess.run(["sudo","-n",perf,"probe","--del",event],check=True)
        server.shutdown()


if __name__=="__main__":
    main()
