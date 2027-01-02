"""Check foreground WebAssembly results on the same two executables as the scheduler study."""
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import json
import subprocess
import threading

pages = Path("base/tests/pages").resolve()
with ThreadingHTTPServer(("127.0.0.1",0), partial(SimpleHTTPRequestHandler,directory=pages)) as server:
    threading.Thread(target=server.serve_forever,daemon=True).start()
    results = []
    for i in range(4):
        for variant in (("p","r") if i%2 else ("r","p")):
            exe = Path("engines",variant,"sanderling").resolve()
            for name,title in (("webassembly","webassembly ready"),("webassembly_forbidden","webassembly forbidden")):
                url = f"http://127.0.0.1:{server.server_port}/{name}.html"
                visit = subprocess.run([exe,"--measure",url],text=True,capture_output=True,check=True,timeout=60)
                records = [json.loads(line) for line in visit.stdout.splitlines() if line.lstrip().startswith("{")]
                if len(records)!=1 or records[0]["title"]!=title or "panicked at" in visit.stderr:
                    raise ValueError((records,visit.stderr[-1600:]))
                results.append(dict(round=i,variant=variant,page=name,measurement=records[0]))
    server.shutdown()
Path("results/wasm.json").write_text(json.dumps(results,indent=2))
