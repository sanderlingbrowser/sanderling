"""Tries with the whole browser that what it keeps is encrypted, and comes back.

    python3 vault/tests/browser.py PROGRAM [OLDER]

With OLDER, that version is used first, and the other one has to find what it kept.

The system has to have a place for a key: on Linux a keyring, on macOS an app that is signed with a
certificate from Apple. Only for a user without data of Sanderling: the folder must not exist yet.
"""

import http.server, json, os, signal, subprocess, sys, threading, time
from pathlib import Path

MARK = "readable-if-not-encrypted"
MAGIC = b"\x89Sanderling"
PAGE = """<!DOCTYPE html><title>visit</title><script>(async () => {
const wait = (it) => new Promise((done, failed) => {
    it.onsuccess = () => done(it.result);
    it.onerror = () => failed(it.error);
});
const run = location.search.slice(1), found = { run };
try {
    found.cookie = document.cookie.match(/kept=([a-z]+)/)?.[1] ?? null;
    found.local = localStorage.getItem("kept")?.split(" ")[0] ?? null;
    const open = indexedDB.open("kept", 1);
    open.onupgradeneeded = () => open.result.createObjectStore("values");
    const change = (await wait(open)).transaction("values", "readwrite");
    const values = change.objectStore("values");
    found.database = (await wait(values.get("kept")))?.split(" ")[0] ?? null;
    values.put(run + " MARK".repeat(5000), "kept");
    await new Promise((done, failed) => { change.oncomplete = done; change.onabort = failed; });
    localStorage.setItem("kept", run + " MARK");
    document.cookie = "kept=" + run + "MARK; max-age=99999";
} catch (error) { found.error = String(error); }
fetch("/found", { method: "POST", body: JSON.stringify(found) });
})()</script>""".replace("MARK", MARK)
found = []


class Site(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def answer(self, code, body=b""):
        self.send_response(code)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        is_page = self.path.startswith("/?")
        self.answer(200 if is_page else 404, PAGE.encode() if is_page else b"")

    def do_POST(self):
        found.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
        self.answer(200)


def data_folder():
    if sys.platform == "win32":
        return Path(os.environ["LOCALAPPDATA"], "Sanderling")
    if sys.platform == "darwin":
        return Path.home() / "Library/Application Support/Sanderling"
    return Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share", "sanderling")


def visit(run, expected, is_killed=False, cookie=None, program=sys.argv[1]):
    """Opens the page, which has to find what the run named `expected` kept, and maybe only the cookie
    of another one."""
    found.clear()
    address = f"http://127.0.0.1:{site.server_port}/?{run}"
    start = time.time()
    browser = subprocess.Popen([program, address])
    while not found and browser.poll() is None and time.time() - start < 90:
        time.sleep(0.1)
    # Cookies are saved within seconds.
    time.sleep(8)
    if is_killed:
        browser.kill()
    elif sys.platform == "win32":
        # As the button that closes the window.
        subprocess.run(["taskkill", "/PID", str(browser.pid)], check=False)
    else:
        browser.send_signal(signal.SIGTERM)
    try:
        browser.wait(30)
    except subprocess.TimeoutExpired:
        failures.append(f"{run}: did not close")
        browser.kill()
    time.sleep(2)
    cookie = cookie or expected
    wanted = {"run": run, "cookie": cookie and cookie + "readable"}
    wanted |= {"local": expected, "database": expected}
    print(f"{run}: found {found}", flush=True)
    if found != [wanted]:
        failures.append(f"{run}: expected {wanted}")


def look(is_key_gone=False):
    """Nothing that the page kept may be readable in a file."""
    sealed, others = [], []
    for path in filter(Path.is_file, folder.rglob("*")):
        content, name = path.read_bytes(), path.relative_to(folder).as_posix()
        (sealed if content.startswith(MAGIC) else others).append(name)
        if not is_key_gone and ("damaged" in name or "lost" in name):
            failures.append(f"what was in {name} is gone")
        for text in (MARK, "127.0.0.1"):
            if text.encode() in content or text.encode("utf-16-le") in content:
                failures.append(f"{text} can be read in {name}")
    print("encrypted:", *sorted(sealed), "\nnot encrypted:", *sorted(others), flush=True)
    if not any(name.startswith("history") for name in sealed) or len(sealed) < 4:
        failures.append("the files are not encrypted")


folder, failures = data_folder(), []
if folder.exists():
    sys.exit(f"{folder} exists: this is only for a user without data")
site = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Site)
threading.Thread(target=site.serve_forever, daemon=True).start()
if len(sys.argv) > 2:
    visit("older", None, program=sys.argv[2])
    visit("first", "older")
else:
    visit("first", None)
look()
visit("second", "first", is_killed=True)
visit("third", "second")
look()
if sys.platform == "win32":
    # The key is in this file. Without it, all but the cookies is gone, for which Windows itself has
    # the key. The browser works.
    (folder / "keys.json").unlink()
    visit("fourth", None, cookie="third")
    visit("fifth", "fourth")
    look(is_key_gone=True)
print(*failures or ["everything is encrypted and comes back"], sep="\n")
sys.exit(bool(failures))
