"""Read the inliner output on the original report and its control using the packaged binaries."""
from hashlib import sha256
from http.server import HTTPServer
import json
import lzma
import os
from pathlib import Path
import re
import subprocess
import threading

from bench_engine import workload
from bench_jit import Page
from inspect_pr9_keys_returns import stage, checked_artifact

OUT = Path("receipt")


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
    return int(m[3],16) + va - sec["vma"]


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
        env = dict(os.environ, TRACE_INPUT=json.dumps(dict(path=str(app),offset=at,layout=layout,codes=codes,
                                                           receipt=str(prefix.with_suffix(".json")))))
        ex = ["set pagination off","set confirm off","set print thread-events off","set debuginfod enabled off",
              "set disable-randomization off","set startup-with-shell off","starti","source tools/pr9_read_inline_gdb.py"]
        cmd = ["gdb","-q","-nx","--batch",*(v for s in ex for v in ("-ex",s)),"--args",str(app),"--measure",url]
        raw = subprocess.run(cmd,env=env,text=True,capture_output=True,timeout=120)
        prefix.with_suffix(".log").write_text(raw.stdout+raw.stderr)
        assert raw.returncode == 0 and prefix.with_suffix(".json").exists(), raw.stdout[-800:]+raw.stderr[-800:]
        report = json.loads(prefix.with_suffix(".json").read_text())
        assert report["jobs"] and not report["errors"] and not report["pending"],report
        payloads = []
        for m in re.finditer(r"^\s*\{",raw.stdout,re.M):
            try:
                data,_ = json.JSONDecoder().raw_decode(raw.stdout[m.end()-1:])
            except ValueError:
                continue
            if "title" in data:
                payloads.append(data)
        payload, = payloads
        assert [v[1] for v in json.loads(payload["title"])] == expected
        print(label, i, report, flush=True)


def main():
    # Reuse the Rust layout and complete instruction signatures from the exact
    # source package test; neither the browser nor the compiler is rebuilt.
    with checked_artifact("53273684834","pr9-every-inline-selection33") as archive:
        s = archive.read("layout.txt").decode()
    (OUT/"layout.txt").write_text(s)
    layout = {k:int(v) for k,v in re.findall(r"(\w+)=(\d+)",next(l for l in s.splitlines() if l.startswith("LAYOUT ")))}
    codes = {k:[int(w,16) for w in seq.split(",")] for k,seq in re.findall(r"^CODE (\w+) ([0-9a-f,]+)",s,re.M)}
    assert len(codes["predicate"]) == 8
    with HTTPServer(("127.0.0.1",0),Page) as server:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        study(server,"base","53261680547","linux-pr9-plain33","4718ab0cd35b6c95b354b792460b8c771018e6a8",layout,codes)
        study(server,"candidate","53272750872","linux-pr9-every33","dc2930fe09e2e50e0d48304d973e8e6dfdf3e859",layout,codes)
        server.shutdown()


if __name__ == "__main__":
    main()
