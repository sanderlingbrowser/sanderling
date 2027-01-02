"""Keep the complete phase counts for fresh baseline/candidate process pairs."""
from hashlib import sha256
from http.server import HTTPServer
import json
from pathlib import Path
import subprocess
import threading

from bench_jit import Page
from inspect_pr9_keys_returns import stage

out=Path("receipt")
out.mkdir()
apps={
    "base":stage("base","53261680547","linux-pr9-plain33","4718ab0cd35b6c95b354b792460b8c771018e6a8"),
    "candidate":stage("candidate","53272750872","linux-pr9-every33","dc2930fe09e2e50e0d48304d973e8e6dfdf3e859"),
}
src=Path("tools/pr9-external-method-reflection.js").read_bytes()
(out/"fixture-sha256").write_text(sha256(src).hexdigest())
html=b"<!doctype html><body><script>try{document.title=("+src+b")}catch(e){document.title='ERR: '+e+' '+e.stack}</script>"
summary=[]
with HTTPServer(("127.0.0.1",0),Page) as server:
    threading.Thread(target=server.serve_forever,daemon=True).start()
    server.pages={"/suite":html}
    for i in range(8):
        for label in (tuple(apps) if i%2==0 else tuple(reversed(apps))):
            proc=subprocess.run([str(apps[label]),"--measure",f"http://127.0.0.1:{server.server_port}/suite"],capture_output=True,text=True,timeout=90)
            (out/f"{i}-{label}.log").write_text(proc.stderr+proc.stdout)
            assert proc.returncode==0,proc.stderr
            values=json.loads(json.loads(proc.stdout)["title"])
            (out/f"{i}-{label}.json").write_text(json.dumps(values,indent=2))
            for phase,count in [("direct",1),("cold",3),("training",4800),("warm",48)]:
                for kind in ["method","strict","arrow"]:
                    assert values[kind+"-"+phase]=={"throws TypeError, throws TypeError":count},(i,label,kind,phase,values)
                ordinary=values["ordinary-"+phase]
                assert sum(ordinary.values())==count
                if phase in ["direct","cold"]:
                    assert ordinary=={"3/true, null":count}
                else:
                    assert set(ordinary)<={"3/true, null","5/true, null"},ordinary
            summary.append([i,label,values["ordinary-training"],values["ordinary-warm"]])
            (out/"paired.json").write_text(json.dumps(summary,indent=2))
            print(summary[-1],flush=True)
    server.shutdown()
