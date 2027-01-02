"""Inspect legacy callee attributes from an outside getter on the tested binaries."""
from http.server import HTTPServer
from pathlib import Path
import json
import shutil
import subprocess
import sys
import tarfile
import threading

from bench_jit import Page
from inspect_pr9_keys_returns import checked_artifact, stage
from probe_pr9_every_routes import DIGESTS, digest

out=Path("receipt");out.mkdir(exist_ok=True)
if sys.argv[1] in ("original","ensemble"):
    hashes=DIGESTS if sys.argv[1]=="original" else {"n":"43315a37c2eb496c79a898351f3719379123e28805cec3001aa82d46f6d6b43c","@":"44f7b9f54f038fdd0998c0cccb664a4c1ac49f3bb114f5e5938d813193539cf6","-":"ebe7056df842d78835d8c8e7a65b52343d598279a963e8d0a01317900ad48a57"}
    bundle=("53268010027","linux-pr9-weak33-verified") if sys.argv[1]=="original" else ("53272558964","linux-pr9-ensemble33-verified")
    with checked_artifact(*bundle) as z:
        with z.open("engines.tar") as file,tarfile.open(fileobj=file,mode="r|") as t:
            for m in t:
                p=Path(m.name)
                if len(p.parts)>2 and p.parts[:2] in [("engines",k) for k in hashes] and m.isfile():
                    assert not p.is_absolute() and ".." not in p.parts
                    p.parent.mkdir(parents=True,exist_ok=True)
                    with p.open("wb") as f:shutil.copyfileobj(t.extractfile(m),f)
                    if p.name=="sanderling":p.chmod(0o755)
    apps={k:Path("engines",k,"sanderling").resolve() for k in hashes}
    assert all(digest(exe)==hashes[k] for k,exe in apps.items())
    if sys.argv[1]=="ensemble":
        # Repeat fresh navigations; warming can occur at different points within training.
        apps={k+"-"+str(i):exe for i in range(3) for k,exe in apps.items()}
else:
    apps={"candidate":stage("candidate","53272750872","linux-pr9-every33","dc2930fe09e2e50e0d48304d973e8e6dfdf3e859")}
src=Path("tools/pr9-external-method-reflection.js").read_bytes()
html=b"<!doctype html><body><script>try{document.title=("+src+b")}catch(e){document.title='ERR: '+e+' '+e.stack}</script>"
with HTTPServer(("127.0.0.1",0),Page) as srv:
    threading.Thread(target=srv.serve_forever,daemon=True).start()
    srv.pages={"/suite":html}
    for k,app in apps.items():
        proc=subprocess.run([str(app),"--measure",f"http://127.0.0.1:{srv.server_port}/suite"],capture_output=True,text=True,timeout=120)
        (out/(k+"-reflection.log")).write_text(proc.stderr)
        assert proc.returncode==0
        (out/(k+"-reflection.txt")).write_text(proc.stdout)
        result=json.loads(json.loads(proc.stdout)["title"])
        (out/(k+"-reflection.json")).write_text(json.dumps(result,indent=2))
        for name in ("method","arrow","ordinary","strict"):
            for phase,count in (("direct",1),("cold",3),("warm",48),("training",4800)):
                assert sum(result[name+"-"+phase].values())==count,(k,name,phase,result)
        print(k,{n:r for n,r in result.items() if "training" not in n},flush=True)
        if k=="candidate":
            baseline=json.loads((out/"_-reflection.json").read_text())
            assert baseline==result,(baseline,result)
    srv.shutdown()
