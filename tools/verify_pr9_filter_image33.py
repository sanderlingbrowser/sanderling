"""Exercise the released filter reader with its exact sibling files and ordinary options."""
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import shutil
from statistics import mean, median
import subprocess
import sys
import threading
import time
import zlib

from bench_speedometer import Browser, require
from bench_targeted import rgb_frame


OUT = Path("results").resolve()
ROOT = Path("cases").resolve()
NAMES = ("easylist.txt", "easyprivacy.txt")
FILE = "compiled-v1.bin"
# EasyList intentionally exempts generic cosmetic rules on 127.0.0.1 and localhost.
HOST = "127.0.0.2"
ADDED = b"\n/sanderling-proof-original.js$script\n##.sanderling-proof-box\n"
PAGE = b"""<!doctype html><meta charset="utf-8"><style>
body{margin:0;background:#234}div{width:45px;height:21px;background:#ed3}
.ADBox{background:#d07}.sanderling-proof-box{background:#5bd}</style>
<div id="ad" class="ADBox">Ad</div><div id="kept">Plain</div>
<div id="custom" class="sanderling-proof-box">Changed</div>
<script src="/ad_header.js"></script><script src="/normal-hello.js"></script>
<script src="/sanderling-proof-original.js"></script><script>
function state(){return [!!window.adScript,!!window.normalScript,!!window.probeScript,
  ...['ad','kept','custom'].map(id=>document.getElementById(id).getBoundingClientRect().height)]}
window.addEventListener('load',()=>{document.title=JSON.stringify(state())})
</script>"""
ANSWERS = {"bundled": [False,True,True,0,21,21], "changed": [False,True,False,0,21,0]}
SCRIPTS = {"/ad_header.js": b"window.adScript=1", "/normal-hello.js": b"window.normalScript=1",
           "/sanderling-proof-original.js": b"window.probeScript=1"}
CASES = {"raw":"bundled", "indexed":"bundled", "damaged":"bundled", "foreign":"bundled",
         "edited":"changed", "updated":"changed", "partial":"changed"}
SEALED = os.environ.get("CHECK_ELF_SEAL") == "1"
if SEALED:
    CASES.update(rehashed="bundled", unstamped="bundled", symlink="bundled", renamed="bundled")


def sha(file):
    with file.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def save(name, data):
    (OUT/name).write_text(json.dumps(data, indent=2))


class Page(BaseHTTPRequestHandler):
    def do_GET(self):
        self.server.hits.append(self.path)
        content = PAGE if self.path == "/fixture" else SCRIPTS.get(self.path)
        if content is None:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/html" if self.path == "/fixture" else "application/javascript")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(content)))
        self.end_headers()
        self.wfile.write(content)

    def log_message(self, *args):
        pass


def prepare():
    files = Path("package").resolve()
    source = files/"lists"
    meta = {}
    require("/ad_header.js$script" in (source/NAMES[0]).read_text().splitlines(), "Missing network positive")
    require("##.ADBox" in (source/NAMES[0]).read_text().splitlines(), "Missing cosmetic positive")
    original = (source/FILE).read_bytes()
    # New index generation by the exact installed executable must be deterministic.
    duplicate = ROOT/"regenerate"
    shutil.copytree(source, duplicate)
    (duplicate/FILE).unlink()
    started=time.perf_counter()
    subprocess.run([files/"sanderling", "--compile-filter-lists", duplicate], check=True)
    require((duplicate/FILE).read_bytes() == original, "Independent packaged index differs")
    if SEALED:
        with (files/"sanderling").open("rb") as exe:
            exe.seek(-48, 2)
            require(exe.read() == b"SanderlingRules1" + hashlib.sha256(original[:72]).digest(),
                    "Packaged executable does not authenticate its image")
    save("size.json", dict(image_bytes=len(original), image_content_zlib9=len(zlib.compress(original,9)),
         easylist_bytes=(source/NAMES[0]).stat().st_size, easyprivacy_bytes=(source/NAMES[1]).stat().st_size,
         image_sha256=sha(source/FILE), build_seconds=time.perf_counter()-started))
    for mode in CASES:
        root = ROOT/mode
        shutil.copytree(source, root/"lists")
        shutil.copytree(files/"extensions", root/"extensions")
        os.link(files/"sanderling", root/"sanderling")
        image = root/"lists"/FILE
        text = root/"lists"/NAMES[0]
        if mode == "raw":
            image.unlink()
        if mode in ("damaged","foreign"):
            edited=bytearray(original)
            edited[len(edited)-1 if mode=="damaged" else 8] ^= 0x04
            image.write_bytes(edited)
        if mode == "rehashed":
            edited=bytearray(original)
            edited[-1] ^= 1
            edited[40:72] = hashlib.sha256(edited[72:]).digest()
            image.write_bytes(edited)
        if mode == "unstamped":
            # Leave the archived executable intact; remove only the trailer on this copy.
            (root/"sanderling").unlink()
            shutil.copy2(files/"sanderling", root/"sanderling")
            with (root/"sanderling").open("r+b") as exe:
                exe.truncate(exe.seek(-48, 2))
        if mode == "symlink":
            (root/"sanderling").unlink()
            (root/"sanderling").symlink_to(ROOT/"indexed/sanderling")
        if mode == "renamed":
            (root/"sanderling").rename(root/"released-browser")
        if mode in ("edited","partial"):
            with text.open("ab") as out:
                out.write(ADDED)
        if mode == "partial":
            (root/"lists"/NAMES[1]).unlink()
        if mode == "updated":
            custom = root/"profile"/"sanderling"/"lists"
            custom.mkdir(parents=True)
            data = re.sub(rb"(?m)^! Version: \d+", b"! Version: 999912312359", text.read_bytes(), count=1)
            (custom/NAMES[0]).write_bytes(data + ADDED)
        meta[mode] = {str(p.relative_to(root)):sha(p) for p in root.rglob("*") if p.is_file()}
    save("cases.json", meta)


def env(root):
    return dict(os.environ, XDG_DATA_HOME=str(root/"profile"), SANDERLING_PAGE_ERRORS=str(OUT/(root.name+"-pages.log")))


def app(root):
    return root/("released-browser" if root.name=="renamed" else "sanderling")

def trace(root, command):
    folder = OUT/("trace-"+root.name)
    folder.mkdir()
    return ["strace","-ff","-o",str(folder/"sys"),"-s","220","-e","trace=clone,clone3,prctl,openat",*command]

def check_hits(server, kind):
    require("/normal-hello.js" in server.hits and "/ad_header.js" not in server.hits, str(server.hits))
    require(("/sanderling-proof-original.js" in server.hits)==(kind=="bundled"), str(server.hits))


def observe(root, server, *, traced=False):
    case = root.name
    url = f"http://{HOST}:{server.server_port}/fixture"
    command = [app(root),"--measure",url]
    if traced:
        command = trace(root, command)
    server.hits.clear()
    start=time.perf_counter_ns()
    proc=subprocess.run(command,capture_output=True,text=True,timeout=55,check=True,env=env(root))
    wall=(time.perf_counter_ns()-start)/1e6
    require("panicked at" not in proc.stderr, proc.stderr[-1000:])
    records=[json.loads(s) for s in proc.stdout.splitlines() if s.lstrip().startswith("{")]
    require(len(records)==1 and records[0]["url"]==url,str(records))
    answer=json.loads(records[0]["title"])
    require(answer==ANSWERS[CASES[case]],f"Incorrect filtering: {case} {answer} {server.hits}")
    check_hits(server, CASES[case])
    if not traced:
        record=records[0]
        return dict(case=case, startup=record["startup_ms"], load=record["load_ms"],
                    startup_and_load=record["startup_ms"] + record["load_ms"], wall=wall, answer=answer)
    return dict(case=case,answer=answer,requests=list(server.hits),**reader(case))

def reader(case):
    trace_folder = OUT/("trace-"+case)
    readers=[]
    for path in trace_folder.glob("sys.*"):
        text = path.read_text(errors="replace")
        named = 'PR_SET_NAME, "Filter lists"' in text
        reads_inputs = "easylist.txt" in text and "easyprivacy.txt" in text
        if named or reads_inputs:
            # Each raw parser helper is a thread created by this filter reader and its task ID is
            # returned by clone or clone3. Ignore unavailable syscalls returning an errno.
            workers = [int(tid) for tid in re.findall(r"(?m)^clone(?:3)?\(.*\)\s+=\s+(\d+)\s*$", text)]
            readers.append(dict(tid=path.suffix[1:], named=named, reads_inputs=reads_inputs, parser_threads=workers,
                                tried_index=FILE in text, paths=[s for s in text.splitlines()
                                if "easylist.txt" in s or "easyprivacy.txt" in s or FILE in s]))
            path.rename(trace_folder/("filter-reader-"+path.suffix[1:]+".log"))
        else:
            path.unlink()
    require(len(readers)==1,f"Expected one filter reader: {readers}")
    row = readers[0]
    require((len(row["parser_threads"])==0) if case in ("indexed","symlink","renamed") else (len(row["parser_threads"])>=6),
            f"Unexpected parser path on {case}: {row}")
    if case=="updated":
        require(any("/profile/sanderling/lists/easylist.txt" in s for s in row["paths"]),str(row["paths"]))
    return row


def frame(root, url):
    command = [app(root),"--mcp","--show"]
    if root.name=="updated":
        # This entry point reads the user's lists. The plain --measure entry point starts empty.
        command = trace(root,command)
    with (OUT/(root.name+"-frame.log")).open("w") as err, subprocess.Popen(
            command,env=env(root),stdin=subprocess.PIPE,stdout=subprocess.PIPE,
            stderr=err,text=True,encoding="utf8") as child:
        try:
            browser=Browser(child)
            browser.call("open",url=url)
            browser.viewport=browser.evaluate("[innerWidth,innerHeight,devicePixelRatio]")
            require(browser.viewport==[1280,900,1],str(browser.viewport))
            browser.check_focus()
            state=browser.evaluate("state()")
            require(state==ANSWERS[CASES[root.name]],str(state))
            time.sleep(.5)
            pixels=rgb_frame(1280,900)
            time.sleep(.3)
            require(rgb_frame(1280,900)==pixels,"Frame changed")
            return hashlib.sha256(pixels).hexdigest()
        finally:
            child.stdin.close()
            require(child.wait(timeout=30)==0,"MCP browser failed")


def main():
    prepare()
    with HTTPServer((HOST,0),Page) as server:
        server.hits=[]
        threading.Thread(target=server.serve_forever,daemon=True).start()
        try:
            paths=[]
            frames={}
            for mode in CASES:
                if mode != "updated":
                    paths.append(observe(ROOT/mode,server,traced=True))
                server.hits.clear()
                frames[mode]=frame(ROOT/mode, f"http://{HOST}:{server.server_port}/fixture")
                check_hits(server, CASES[mode])
                if mode == "updated":
                    paths.append(dict(case=mode,answer=ANSWERS[CASES[mode]],requests=list(server.hits),**reader(mode)))
                save("reader-paths.json", paths)
                save("frames.json",frames)
            for answer in ANSWERS:
                require(len({frames[m] for m in CASES if CASES[m]==answer})==1,f"{answer} frame mismatch")
            require(frames["raw"]!=frames["edited"], "Changed cosmetic rule had no visible effect")
            rows=[]
            for b in range(16):
                for mode in (("raw","indexed") if b%2==0 else ("indexed","raw")):
                    rows.append(dict(block=b,**observe(ROOT/mode,server)))
            save("startup.json",rows)
            for metric in ("startup","load","startup_and_load","wall"):
                left=[r[metric] for r in rows if r["case"]=="raw"]
                right=[r[metric] for r in rows if r["case"]=="indexed"]
                print(metric, "raw/indexed medians",median(left),median(right),"mean paired ms",mean(b-a for a,b in zip(left,right)))
        finally:
            server.shutdown()


if __name__ == "__main__":
    require(os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted","Hosted Linux only")
    main()
