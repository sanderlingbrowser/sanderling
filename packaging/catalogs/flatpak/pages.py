"""Opens pages in the installed Flatpak through WebDriver, keeps pictures, and looks at what holds
each of its processes: pages.py APP REPORT. try.sh starts it."""

import base64
import http.server
import json
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

app, report = sys.argv[1], Path(sys.argv[2])
PAGE = """<!DOCTYPE html><meta charset=utf-8><title>start</title>
<body style="font: 20px sans-serif"><h1>Text, العربية, हिन्दी, 漢字, 😀</h1>
<p style="font-family: serif">Serif <b>bold</b> <code>code</code></p>
<canvas id=c width=300 height=100></canvas>
<script>
const gl = document.querySelector('#c').getContext('webgl');
if (gl) { gl.clearColor(0, .5, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); }
const type = (t) => document.createElement('video').canPlayType(t);
fetch('/data').then((r) => r.text()).then((t) => window.found = {
    fetched: t, webgl: gl ? gl.getParameter(gl.VERSION) : null,
    h264: type('video/mp4; codecs="avc1.64001f"'), vp9: type('video/webm; codecs="vp9"'),
    aac: type('audio/mp4; codecs="mp4a.40.2"'),
    font: (() => {
        const line = document.createElement('canvas').getContext('2d');
        return ['"Lobster Two", monospace', 'monospace', 'serif'].map((it) => {
            line.font = '40px ' + it;
            return line.measureText('Sanderling').width;
        });
    })(),
});
</script>"""


asked = []


class Site(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        asked.append(self.path)
        body = (b"yes" if self.path == "/data" else PAGE.encode())
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


site = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Site)
threading.Thread(target=site.serve_forever, daemon=True).start()
# This machine may have a proxy for the rest of the world.
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def ask(method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(f"http://127.0.0.1:4477{path}", data, {"Content-Type": "application/json"}, method=method)
    with opener.open(request, timeout=60) as answer:
        return json.load(answer)["value"]


def processes():
    """What the kernel says about each process of the browser, as seen from outside."""
    for folder in Path("/proc").iterdir():
        try:
            if folder.name.isdigit() and (folder / "exe").readlink().name == "sanderling":
                status = dict(line.split(":\t", 1) for line in (folder / "status").read_text().splitlines() if ":\t" in line)
                command = (folder / "cmdline").read_bytes().replace(b"\0", b" ").decode()[:70]
                yield int(status["NoNewPrivs"]), int(status["Seccomp"]), int(status["Seccomp_filters"]), command
        except OSError:
            pass


def second_start():
    """Starts the browser as people do, and again with another address. One of them has to do both."""
    def start(path):
        address = f"http://127.0.0.1:{site.server_port}{path}"
        return subprocess.Popen(["flatpak", "run", "--env=SANDERLING_USAGE=0", app, "--open", address], stdout=log, stderr=log)

    def wait_for(path):
        for _ in range(60):
            if path in asked:
                return
            time.sleep(0.5)
        sys.exit(f"{path} did not open")

    first = start("/first")
    wait_for("/first")
    second = start("/second")
    wait_for("/second")
    second.wait(timeout=20)
    if first.poll() is not None:
        sys.exit("the first one ended")
    subprocess.run(["import", "-window", "root", str(report / "two-tabs.png")], check=False)
    subprocess.run(["flatpak", "kill", app], check=False)
    first.wait(timeout=20)
    print("a second start opens a tab in the first")


log = open(report / "browser.txt", "w")
browser = subprocess.Popen(["flatpak", "run", "--env=SANDERLING_USAGE=0", app, "--webdriver=4477", "--show"], stdout=log, stderr=log)
try:
    for _ in range(60):
        try:
            ask("GET", "/status")
            break
        except OSError:
            time.sleep(0.5)
    session = ask("POST", "/session", {"capabilities": {}})["sessionId"]
    ask("POST", f"/session/{session}/url", {"url": f"http://127.0.0.1:{site.server_port}/"})
    found = None
    for _ in range(40):
        found = ask("POST", f"/session/{session}/execute/sync", {"script": "return window.found || null", "args": []})
        if found:
            break
        time.sleep(0.5)
    print(json.dumps(found, ensure_ascii=False))
    (report / "page.png").write_bytes(base64.b64decode(ask("GET", f"/session/{session}/screenshot")))
    subprocess.run(["import", "-window", "root", str(report / "window.png")], check=False)
    seen = sorted(processes(), key=lambda entry: entry[2])
    for entry in seen:
        print("no_new_privs {} seccomp {} filters {}  {}".format(*entry))
    # Flatpak has filters of its own. Those of the pages come on top.
    least = min(entry[2] for entry in seen)
    pages = [entry for entry in seen if entry[2] > least]
    ask("POST", f"/session/{session}/url", {"url": "https://example.com/"})
    title = ask("GET", f"/session/{session}/title")
    print("a real page:", title)
    ask("DELETE", f"/session/{session}")
    # The font is one of the system, outside of Flatpak.
    has_fonts = found and found["font"][0] not in found["font"][1:]
    if not (has_fonts and found["fetched"] == "yes" and pages and title == "Example Domain"):
        sys.exit("NOT GOOD")
finally:
    browser.terminate()
browser.wait(timeout=20)
second_start()
