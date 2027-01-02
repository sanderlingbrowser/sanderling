"""Count actual interpreted named reads on original business pages and three Speedometer applications."""
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import ast
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading
import bench_engine

TAG = 846201
APPS = {"vanilla":"vanilla-examples/javascript-es5", "react":"architecture-examples/react",
        "vue":"architecture-examples/vue"}
COUNTERS = """
use std::cell::Cell;
thread_local! { static READS: [Cell<u64>; 8] = const { [const { Cell::new(0) }; 8] }; }
#[inline(always)]
pub fn see(slot: u32, hit: bool, fixed: bool) {
    READS.with(|cells| {
        let c = &cells[2 * usize::try_from(slot.min(2)).unwrap() + usize::from(hit)];
        c.set(c.get()+1);
        if fixed { let c=&cells[6+usize::from(hit)]; c.set(c.get()+1); }
    });
}
pub fn mark() {
    READS.with(|cells| eprintln!("J8_NAMED33 {:?}", cells.each_ref().map(Cell::get)));
}
"""


def overlay():
    def edit(relative, before, after):
        path=Path("source/js/crates")/relative
        text=path.read_text()
        assert text.count(before)==1,(relative,before)
        path.write_text(text.replace(before,after))
    root=Path("source/js/crates/j8framework/src")
    (root/"named_reads33.rs").write_text(COUNTERS)
    edit("j8framework/src/lib.rs","mod backing;","pub mod named_reads33;\nmod backing;")
    it="j8executor/src/interp.rs"
    begin="                let from = regs.get(x);\n                match from.as_object() {\n                    Some(o) => ic.get_near(o)"
    end="None => from.as_string().and_then(|s| ic.text_near(&s, a.context.string_proto)),\n                }\n            }\n            Op::GetKeyed =>"
    edit(it,begin,begin.replace("match from","let read = match from"))
    replacement=end.replace("                }\n","                };\n                let slot = prepared.feedback[insn];\n                assert!(IC >= 2 || slot as usize == IC);\n                j8framework::named_reads33::see(slot, read.is_some(), IC < 2);\n                read\n",1)
    edit(it,end,replacement)
    old="fn date_now<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {\n        Ok(Self::now(a).into())"
    edit("j8builtins/src/date.rs",old,old.replace("_: &[Value","args: &[Value").replace("        Ok(",f"        if args.len()==1 && args[0].as_number()==Some({TAG}.0) {{ j8framework::named_reads33::mark(); }}\n        Ok("))


def measure():
    app=Path("source/target/preview/sanderling").resolve()
    benchmark=Path("benchmark/resources").resolve()
    fixtures={}
    summary={}
    for name in ("pricing","reports","article","components"):
        html,_,answers=bench_engine.workload(name)
        script=f"<script>addEventListener('load',()=>Date.now({TAG}));</script>".encode()
        fixtures["/"+name] = (html+script,answers)
    for name,folder in APPS.items():
        url=f"/todomvc/{folder}/dist/index.html"
        file=benchmark/url[1:]
        assert file.is_file(),file
        marker = f"""<script>addEventListener('load',()=>{{
          const input=document.querySelector('.new-todo, #new-todo');
          if(input) input.focus();
          Date.now({TAG});document.title=input?'census {name}':'missing app input';
        }});</script>"""
        fixtures[url]=(file.read_bytes()+marker.encode(),None)
    class Handler(SimpleHTTPRequestHandler):
        def do_GET(self):
            key=self.path.split("?",1)[0]
            if key not in fixtures: return super().do_GET()
            body=fixtures[key][0]
            self.send_response(200); self.send_header("Content-Type","text/html; charset=utf-8")
            self.send_header("Content-Length",str(len(body))); self.end_headers(); self.wfile.write(body)
        def log_message(self,*args): pass
    with ThreadingHTTPServer(("127.0.0.1",0),partial(Handler,directory=benchmark)) as server:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        for key,(body,answers) in fixtures.items():
            name=key[1:] if answers is not None else next(n for n,v in APPS.items() if v+"/dist/" in key)
            fs=Path("results")/name;fs.mkdir()
            url=f"http://127.0.0.1:{server.server_port}"+key
            env=dict(os.environ,SANDERLING_PAGE_ERRORS=str((fs/"pages.log").resolve()))
            p=subprocess.run([app,"--measure",url],capture_output=True,text=True,timeout=90,env=env,check=True)
            (fs/"browser.log").write_text(p.stderr);(fs/"stdout.log").write_text(p.stdout)
            records=[json.loads(s) for s in p.stdout.splitlines() if s.lstrip().startswith("{")]
            assert len(records)==1,records
            title=records[0]["title"]
            if answers is not None: assert [v for _,v in json.loads(title)]==answers,title
            else: assert title=="census "+name,title
            counts=[]
            for log in fs.glob("*.log"):
                text=log.read_text(errors="replace");assert "panicked at" not in text
                counts.extend(ast.literal_eval(row) for row in re.findall(r"J8_NAMED33 (\[\d+(?:, \d+){7}\])",text))
            assert len(counts)==1 and sum(counts[0][:6])>0,(name,counts,title)
            c=counts[0]; assert c[6]+c[7]<=sum(c[:4]) and c[7]<=c[1]+c[3]
            summary[name]=dict(rows=c,total=sum(c[:6]),fixed=c[6]+c[7],fixed_hits=c[7],page_sha256=hashlib.sha256(body).hexdigest())
            (fs/"measure.json").write_text(json.dumps(records[0]))
        server.shutdown()
    Path("results/summary.json").write_text(json.dumps(summary,indent=2))


if __name__=="__main__":
    assert os.environ.get("RUNNER_ENVIRONMENT")=="github-hosted"
    {"overlay":overlay,"measure":measure}[sys.argv[1]]()
