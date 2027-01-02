"""Check the proposed JS fixture on the existing, released, normal browser binaries."""
from http.server import HTTPServer
from pathlib import Path
import json
import os
import shutil
import subprocess
import tarfile
import threading

from bench_jit import Page
from inspect_pr9_keys_returns import checked_artifact
from probe_pr9_every_routes import DIGESTS, digest

out=Path("receipt");out.mkdir(exist_ok=True)
with checked_artifact("53268010027","linux-pr9-weak33-verified") as z:
    with z.open("engines.tar") as file,tarfile.open(fileobj=file,mode="r|") as t:
        for m in t:
            path=Path(m.name)
            if len(path.parts)>2 and path.parts[:2] in [("engines",k) for k in DIGESTS] and m.isfile():
                assert not path.is_absolute() and ".." not in path.parts
                path.parent.mkdir(parents=True,exist_ok=True)
                with path.open("wb") as f:shutil.copyfileobj(t.extractfile(m),f)
                if path.name=="sanderling":path.chmod(0o755)
src=Path("product/tests/j8-every-value.js").read_bytes()
html=b"<!doctype html><body><script>try{document.title=("+src+b")}catch(e){document.title='ERR: '+e+' '+e.stack}</script>"
identities={}
with HTTPServer(("127.0.0.1",0),Page) as srv:
    threading.Thread(target=srv.serve_forever,daemon=True).start()
    srv.pages={"/suite":html}
    for label,expected in DIGESTS.items():
        app=Path("engines",label,"sanderling").resolve()
        assert digest(app)==expected
        proc=subprocess.run([str(app),"--measure",f"http://127.0.0.1:{srv.server_port}/suite"],capture_output=True,text=True,timeout=120)
        (out/(label+"-parity.log")).write_text(proc.stderr)
        assert proc.returncode==0
        title=json.loads(proc.stdout)["title"]
        identities[label]=dict(sha256=expected,title=title)
        (out/"original-parity.json").write_text(json.dumps(identities,indent=2))
    srv.shutdown()
assert all(r["title"]=="every callbacks ok" for r in identities.values()),identities
