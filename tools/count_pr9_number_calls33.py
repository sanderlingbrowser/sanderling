"""Count Number entry points on the exact merge executable. A probe run is not a timing run."""

import hashlib
from http.server import HTTPServer
import json
import lzma
import os
from pathlib import Path
import re
import subprocess
import threading

import bench_engine
from bench_jit import Page


def require(ok, detail):
    if not ok:
        raise RuntimeError(detail)


def main():
    app = Path("engines/X/sanderling").resolve()
    out = Path("results")
    exact = "fa063c76efcec786626c0007f15f23802084d494ebfb87979bcd65a55f501abb"
    syms = out / "symbols"
    layout = json.loads((syms / "layout.json").read_text())
    with app.open("rb") as f:
        require(hashlib.file_digest(f, "sha256").hexdigest() == exact, "different browser")
    raw = (syms / "nm.txt.xz").read_bytes()
    require(hashlib.sha256(raw).hexdigest() == layout["symbols_sha256"], "different symbol table")
    rows = [line.split(maxsplit=3) for line in lzma.decompress(raw).decode().splitlines()]
    checks = {
        "global_quick": lambda name: "j8builtins6string" in name and "Installer6number0I" in name,
        "native_full": lambda name: "j8builtins6string" in name and "Strings6number.llvm." in name,
        "convert": lambda name: re.search(r"j8framework.*5Scope9to_number(?:$|\.llvm\.)", name),
    }
    probes = {}
    for label, check in checks.items():
        (start, size, _, raw_name), = [r for r in rows if len(r) == 4 and r[2] in ("t","T") and check(r[3])]
        offset = int(start, 16) - layout["vma"] + layout["offset"]
        require(layout["offset"] <= offset < layout["offset"] + layout["size"], label)
        probes[label] = dict(name=raw_name, file_offset=offset, size=int(size,16))
    header=subprocess.check_output(["readelf","-h",app],text=True)
    entry=int(re.search(r"Entry point address:\s+(0x[0-9a-f]+)",header).group(1),16)
    probes["elf_entry"]=dict(name="ELF entry",file_offset=entry-layout["vma"]+layout["offset"],size=1)
    (out / "number-probes.json").write_text(json.dumps({"executable":exact,"probes":probes},indent=2))
    trace = Path("/sys/kernel/tracing/uprobe_events")
    subprocess.run(["sudo","-n","test","-e",trace],check=True)
    def register(line):
        op=subprocess.run(["sudo","-n","tee","-a",trace],input=line+"\n",text=True,stdout=subprocess.DEVNULL)
        if op.returncode:
            subprocess.run(["sudo","-n","tail","-12","/sys/kernel/tracing/error_log"],check=False)
            raise RuntimeError(f"tracefs rejected {line}")
    installed=[]
    logs=[]
    try:
        for label,item in probes.items():
            # Ask perf to create the event at the verified ELF virtual address. On kernels which no
            # longer accept the historical tracefs spelling it chooses the kernel's supported form.
            offset=item["file_offset"]
            cmd=["sudo","-n",os.environ["PERF"],"probe","-x",str(app),"--add",f"sanderling33:{label}=0x{offset:x}"]
            made=subprocess.run(cmd,text=True,capture_output=True)
            print(made.stdout, made.stderr,flush=True)
            if made.returncode:
                register(f"p:sanderling33/{label} {app}:0x{item['file_offset']:x}")
            installed.append(label)
            registered=subprocess.check_output(["sudo","-n","cat",trace],text=True)
            actual, = [line for line in registered.splitlines() if f"sanderling33/{label} " in line]
            print(actual,flush=True)
            require(int(actual.split()[1].rsplit(":",1)[1],16)==offset,("incorrect mapped file offset",actual,offset))
        with HTTPServer(("127.0.0.1",0),Page) as server:
            threading.Thread(target=server.serve_forever,daemon=True).start()
            url=f"http://127.0.0.1:{server.server_port}/suite"
            empty=b"<!DOCTYPE html><title>control</title>"
            known=b"<!DOCTYPE html><script>let sum=0;for(let i=0;i<512;i++)sum+=Number(i%2===0);document.title=String(sum)</script>"
            reports,_,answer=bench_engine.workload("reports")
            require(hashlib.sha256(reports).hexdigest()=="f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb","different workload")
            env = [f"{key}={os.environ[key]}" for key in ("PATH","HOME","USER","LOGNAME","DISPLAY","XAUTHORITY","LANG","XDG_RUNTIME_DIR","DBUS_SESSION_BUS_ADDRESS") if key in os.environ]
            for block in range(3):
                for case,html in (("blank",empty),("known",known),("reports",reports)):
                    server.pages={"/suite":html}
                    directory=out / f"number-{block}-{case}"
                    directory.mkdir()
                    cmd=["sudo","-n",os.environ["PERF"],"stat","--no-big-num","-x",",","-o",str(directory/"counts.csv")]
                    for name in probes:
                        cmd.extend(["-e",f"sanderling33:{name}"])
                    cmd.extend(["--","setpriv",f"--reuid={os.getuid()}",f"--regid={os.getgid()}","--init-groups","env","-i",*env,str(app),"--measure",url])
                    with (directory/"browser.log").open("wb") as errors:
                        result=subprocess.run(cmd,stdout=subprocess.PIPE,stderr=errors,check=True,timeout=90)
                    measured=json.loads(result.stdout)
                    if case=="reports":
                        require([v for _,v in json.loads(measured["title"])]==answer,"wrong report answer")
                    else:
                        require(measured["title"]==("control" if case=="blank" else "256"),measured)
                    counts={}
                    for line in (directory/"counts.csv").read_text().splitlines():
                        fields=line.split(",")
                        if len(fields)>2 and fields[2].startswith("sanderling33:"):
                            counts[fields[2].split(":")[1]]=int(fields[0].strip())
                    require(set(counts)==set(probes),counts)
                    require(counts["elf_entry"]>0,("process entry was missed",counts))
                    logs.append(dict(block=block,case=case,counts=counts))
                    print(block,case,counts,flush=True)
            server.shutdown()
        for block in range(3):
            cases={r["case"]:r["counts"] for r in logs if r["block"]==block}
            # A generic entry point can be bypassed by native code only if that code actually performs the conversion.
            diff=sum(cases["known"][k]-cases["blank"][k] for k in ("global_quick","native_full"))
            require(diff==512,("positive control",diff,cases))
        (out/"number-counts.json").write_text(json.dumps(logs,indent=2))
    finally:
        for label in reversed(installed):
            subprocess.run(["sudo","-n",os.environ["PERF"],"probe","--del",f"sanderling33:{label}"],check=True)


if __name__=="__main__":
    main()
