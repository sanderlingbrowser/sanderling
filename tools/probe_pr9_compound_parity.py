"""Run one unchanged JS expression in Node and freshly launched ordinary release browsers."""
from hashlib import sha256
from http.server import BaseHTTPRequestHandler,HTTPServer
import json
from pathlib import Path
import subprocess
import threading

from inspect_pr9_keys_returns import stage

OUT=Path("receipt");OUT.mkdir()
SRC=Path("tools/pr9-compound-parity.js").read_bytes()
FIXTURE=OUT/"fixture.js";FIXTURE.write_bytes(SRC)
CASES={
    "parent90cb":("53274042437","linux-pr9-literalbranch33","90cb653cada6fd4def78af5cf6b345b546c67750"),
    "candidate3334":("53277585852","linux-pr9-regupdate33","3334d2d841590006072028e72b0426dfcb011815"),
}
PINS={"parent90cb":(18456923163,"193714215d8061376f2d60105f809104f53a022e54cf34623793b004bfd590fc"),
      "candidate3334":(18458626776,"cfee44ea570eab734cdc1d4d6604527d902c90d1c67a809ce9e3f0f8ce0cced2")}

def canonical(value):
    return json.dumps(value,ensure_ascii=False,separators=(",",":"),sort_keys=True).encode()

class Page(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path!="/suite":return self.send_error(404)
        body=b"""<!doctype html><body><script>
        let value;
        try { value = ("""+SRC+b"""); } catch (e) { value = {unexpected: String(e), stack: e.stack}; }
        const response = new XMLHttpRequest();
        response.open("POST","/result",false);
        response.send(JSON.stringify(value));
        document.title="parity "+response.status;
        </script>"""
        self.send_response(200);self.send_header("Content-Type","text/html; charset=utf-8");self.send_header("Content-Length",str(len(body)));self.end_headers();self.wfile.write(body)
    def do_POST(self):
        if self.path!="/result":return self.send_error(404)
        n=int(self.headers["Content-Length"]);assert 0<n<2_000_000
        self.server.rows.append(json.loads(self.rfile.read(n)))
        self.send_response(204);self.end_headers()
    def log_message(self,*args):pass

def main():
    ver=subprocess.check_output(["node","--version"],text=True).strip()
    command="const fs=require('node:fs');const vm=require('node:vm');process.stdout.write(JSON.stringify(vm.runInNewContext(fs.readFileSync(process.argv[1],'utf8'))));"
    expected=json.loads(subprocess.check_output(["node","-e",command,str(FIXTURE)]))
    assert len(expected)==672 and len({row[0] for row in expected})==len(expected),len(expected)
    (OUT/"node-results.json").write_bytes(canonical(expected))
    receipt={"node":ver,"fixture_sha256":sha256(SRC).hexdigest(),"cases":len(expected),"groups":{},"oracle_sha256":sha256(canonical(expected)).hexdigest(),"packages":{}}
    for key,_ in expected:receipt["groups"][key.split("/")[0]]=receipt["groups"].get(key.split("/")[0],0)+1
    with HTTPServer(("127.0.0.1",0),Page) as server:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        for label,(run,artifact,revision) in CASES.items():
            exe=stage(label,run,artifact,revision)
            meta=json.loads((OUT/(artifact+".json")).read_bytes())
            assert (meta["id"],meta["digest"].removeprefix("sha256:"))==PINS[label]
            server.rows=[]
            proc=subprocess.run([str(exe),"--measure",f"http://127.0.0.1:{server.server_port}/suite"],capture_output=True,text=True,timeout=100)
            (OUT/(label+".log")).write_text(proc.stdout+proc.stderr)
            assert proc.returncode==0 and json.loads(proc.stdout)["title"]=="parity 204" and len(server.rows)==1,label
            result=server.rows[0];(OUT/(label+"-results.json")).write_bytes(canonical(result))
            diffs=[(want,got) for want,got in zip(expected,result) if want!=got] if isinstance(result,list) else [result]
            record={"revision":revision,"archive_id":meta["id"],"archive_sha256":PINS[label][1],"elf_sha256":sha256(exe.read_bytes()).hexdigest(),
                    "results_sha256":sha256(canonical(result)).hexdigest(),"cases":len(result),"differing_rows":len(diffs),"first_differences":diffs[:8]}
            receipt["packages"][label]=record
            (OUT/"summary.json").write_text(json.dumps(receipt,indent=2))
            print(label,record,flush=True)
        server.shutdown()
    assert all(r["results_sha256"]==receipt["oracle_sha256"] and r["cases"]==len(expected) for r in receipt["packages"].values())

if __name__=="__main__":main()
