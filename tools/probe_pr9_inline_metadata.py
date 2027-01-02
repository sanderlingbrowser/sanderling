"""Read the inliner output on the original report and its control using the packaged binaries."""
from hashlib import sha256
from http.server import HTTPServer
import json
import lzma
from pathlib import Path
import re
import subprocess
import threading
import time

from bench_engine import workload
from bench_jit import Page
from inspect_pr9_keys_returns import stage, checked_artifact

OUT = Path("receipt")


class GatedPage(Page):
    def do_GET(self):
        data = self.server.pages.get(self.path)
        if data is None:
            return self.send_error(404)
        opening,sep,rest = data.partition(b"<script>")
        assert sep
        self.send_response(200)
        self.send_header("Content-Type","text/html; charset=utf-8")
        self.send_header("Cache-Control","no-store")
        self.send_header("Content-Length",str(len(data)))
        self.end_headers()
        self.wfile.write(opening+sep)
        self.wfile.flush()
        self.server.started.set()
        assert self.server.release.wait(65)
        self.wfile.write(rest)


def content_processes(app):
    results = {}
    for p in Path("/proc").glob("[0-9]*"):
        try:
            args = (p/"cmdline").read_bytes().split(b"\0")
            if b"--content-process" in args and (args[0]==str(app).encode() or (p/"exe").resolve()==app):
                results[int(p.name)] = [v.decode(errors="replace") for v in args]
        except (OSError,RuntimeError):
            pass
    return results


def offset(app, archive, revision, label):
    with archive:
        identity = json.loads(archive.read("identity.json"))
        rows = lzma.decompress(archive.read("nm.txt.xz")).decode().splitlines()
    assert identity["revision"] == revision and sha256(app.read_bytes()).hexdigest() == identity["executable_sha256"]
    row, = [r for r in rows if re.search(r"11j8cranelift6script6merged$", r)]
    va, size = [int(i,16) for i in row.split()[:2]]
    m = re.search(r"^\s*\d+\s+\.text\s+([0-9a-f]+)\s+([0-9a-f]+)\s+[0-9a-f]+\s+([0-9a-f]+)",
                  subprocess.check_output(["objdump","-h",str(app)],text=True),re.M)
    sec = identity["text"]
    assert (int(m[1],16),int(m[2],16)) == (sec["size"],sec["vma"])
    assert sha256(app.read_bytes()[int(m[3],16):int(m[3],16)+sec["size"]]).hexdigest() == sec["sha256"]
    asm = subprocess.check_output(["objdump","-d","--no-show-raw-insn",f"--start-address={va}",f"--stop-address={va+size}",str(app)],text=True)
    (OUT/f"{label}-selector.s").write_text(asm)
    # LLVM's internal fastcc splits the callee slice into ptr and length; only
    # the out pointer survives reliably across all exits, including tailcalls.
    for pattern in [r"test\s+%rdx,%rdx",r"imul\s+\$0x128,%rdx",r"0x110\(%r\w+\)",r"0x18\(%r\w+\)"]:
        assert re.search(pattern,asm),pattern
    site, = [r for r in rows if re.search(r"12machine_site$",r)]
    site_va,site_size=[int(i,16) for i in site.split()[:2]]
    (OUT/f"{label}-machine-site.s").write_text(subprocess.check_output(["objdump","-d","--no-show-raw-insn",f"--start-address={site_va}",f"--stop-address={site_va+site_size}",str(app)],text=True))
    return {k:int(m[3],16)+addr-sec["vma"] for k,addr in [("offset",va),("runtime_site",site_va)]}


def study(server, label, run, name, rev, layout, codes):
    app = stage(label,run,name,rev)
    at = offset(app,checked_artifact(run,name+"-symbols"),rev,label)
    original,_,expected = workload("reports")
    assert sha256(original).hexdigest() == "f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb"
    cond = b'FLAGS.every((flag) => typeof report[flag] === "boolean")'
    assert original.count(cond) == 1
    url = f"http://127.0.0.1:{server.server_port}/go"
    for i,html in enumerate((original.replace(cond,b"true"),original,original,original)):
        server.pages = {"/go":html}
        prefix = OUT/f"{label}-{i}"
        server.started,server.release = threading.Event(),threading.Event()
        browser = subprocess.Popen([str(app),"--measure",url],text=True,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
        tracers = {}
        try:
            assert server.started.wait(25)
            start = last_new = time.monotonic()
            while time.monotonic()-start < 24:
                for pid,args in content_processes(app).items():
                    if pid in tracers: continue
                    base = OUT/f"{label}-{i}-{pid}"
                    receipt,ready,log = (base.with_suffix(ext) for ext in (".json",".ready",".log"))
                    cfg = dict(path=str(app),**at,layout=layout,codes=codes,receipt=str(receipt),ready=str(ready))
                    config = json.dumps(cfg)
                    ex = ["set pagination off","set confirm off","set print thread-events off","set debuginfod enabled off",
                          "handle SIGPIPE SIGUSR1 SIGUSR2 nostop noprint pass","source tools/pr9_read_inline_gdb.py"]
                    cmd = ["sudo","-n","env","TRACE_INPUT="+config,"gdb","-q","-nx","--batch","-p",str(pid),*(t for v in ex for t in ("-ex",v))]
                    with log.open("w") as f:
                        tracer = subprocess.Popen(cmd,stdout=f,stderr=subprocess.STDOUT)
                    tracers[pid]=(tracer,ready,receipt,log)
                    last_new=time.monotonic()
                    print("attach",label,i,pid,args[:2],flush=True)
                if tracers and time.monotonic()-last_new>1 and all(t[1].exists() for t in tracers.values()):
                    break
                if any(t[0].poll() is not None and not t[1].exists() for t in tracers.values()):
                    break
                time.sleep(.1)
            assert tracers and all(t[1].exists() for t in tracers.values()), [(pid,t[3].read_text()[-500:]) for pid,t in tracers.items()]
        finally:
            server.release.set()
        stdout,stderr=browser.communicate(timeout=100)
        prefix.with_suffix(".log").write_text(stdout+stderr)
        assert browser.returncode==0,stderr[-1500:]
        payload=json.loads(stdout)
        assert [v[1] for v in json.loads(payload["title"])] == expected
        summaries=[]
        for tracer,ready,receipt,log in tracers.values():
            assert tracer.wait(timeout=25)==0 and receipt.exists(),log.read_text()[-1000:]
            report=json.loads(receipt.read_text())
            assert not report["errors"] and not report["pending"],report
            summaries.append(report)
        assert i==0 or any(r["jobs"] for r in summaries),summaries
        print(label,i,summaries,flush=True)


def main():
    # Reuse the Rust layout and complete instruction signatures from the exact
    # source package test; neither the browser nor the compiler is rebuilt.
    with checked_artifact("53273684834","pr9-every-inline-selection33") as archive:
        s = archive.read("layout.txt").decode()
    (OUT/"layout.txt").write_text(s)
    layout = {k:int(v) for k,v in re.findall(r"(\w+)=(\d+)",next(l for l in s.splitlines() if l.startswith("LAYOUT ")))}
    codes = {k:[int(w,16) for w in seq.split(",")] for k,seq in re.findall(r"^CODE (\w+) ([0-9a-f,]+)",s,re.M)}
    assert len(codes["predicate"]) == 8
    with checked_artifact("53276394081","pr9-twin-gc-proof33") as archive:
        test=archive.read("evidence.txt").decode()
    site=next(l for l in test.splitlines() if l.startswith("SITE "))
    layout.update({"site_"+k:int(v) for k,v in re.findall(r"(\w+)=(\d+)",site)})
    with HTTPServer(("127.0.0.1",0),GatedPage) as server:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        study(server,"base","53261680547","linux-pr9-plain33","4718ab0cd35b6c95b354b792460b8c771018e6a8",layout,codes)
        study(server,"candidate","53276206424","linux-pr9-twincall33","472b06c69460b03c77a2ad0d2c88f76929bf1a2c",layout,codes)
        server.shutdown()


if __name__ == "__main__":
    main()
