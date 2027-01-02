"""Pages that are prepared before the click (src/next_page), tried on Windows with a real mouse and with
posted messages, and timed against today's way. Also runs on Linux with xdotool, to check this file.

    try.py PROGRAM WORK-FOLDER [REPEATS]"""
import http.server, json, os, shutil, statistics, subprocess, sys, threading, time, urllib.parse
from pathlib import Path

program, work, repeats = sys.argv[1], Path(sys.argv[2]), int(sys.argv[3]) if len(sys.argv) > 3 else 7
IS_WINDOWS = os.name == "nt"
# How long the server takes for a page, as those far away do.
DELAY = 0.2

HOME = """<!doctype html><title>Home</title><style>a{position:absolute;left:300px;width:160px;height:30px;background:#fd4}</style>
<a href=/next style='top:300px'>Next</a><a href=/logout style='top:400px'>Sign out</a>
<script>onmousemove=e=>fetch(`/at/${e.clientX}/${e.clientY}`);
onpageshow=e=>fetch('/home/'+e.persisted)</script>"""
NEXT = """<!doctype html><title>Next</title><style>td{padding:2px;border:1px solid #ccc}</style><h1>The next page</h1><script>
const tell=what=>fetch('/'+what+'/'+!!document.prerendering+'/'+document.visibilityState);
tell('loaded');document.cookie='script=1';
navigator.sendBeacon('/beacon','x');
const shown=()=>requestAnimationFrame(()=>requestAnimationFrame(()=>tell('shown')));
if(document.prerendering)document.addEventListener('prerenderingchange',shown);else addEventListener('load',shown);
onpageshow=e=>{if(e.persisted)tell('back')}</script><table>""" + "".join(
    "<tr>" + "".join(f"<td>{row} times {n} is <b>{row * n}</b>" for n in range(8)) for row in range(600)) + "</table>"

asked = []
changed = threading.Condition()


class Server(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def answer(self):
        now = time.perf_counter()
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        with changed:
            asked.append((now, self.command, self.path, self.headers.get("Sec-Purpose") or "", self.headers.get("Cookie") or ""))
            changed.notify_all()
        page = {"/": HOME, "/next": NEXT}.get(self.path, "<title>Other</title>").encode()
        if self.path == "/next":
            time.sleep(DELAY)
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(page)))
        self.end_headers()
        self.wfile.write(page)

    do_GET = do_POST = answer

    def log_message(self, *all):
        pass


class Many(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def handle_error(self, *all):
        """The browser is gone at the end of each try."""


server = Many(("127.0.0.1", 0), Server)
threading.Thread(target=server.serve_forever, daemon=True).start()
address = f"http://127.0.0.1:{server.server_address[1]}/"


def every(start, purpose=None):
    with changed:
        return [line for line in asked if line[2].startswith(start) and (purpose is None or bool(line[3]) == purpose)]


def wait_for(start, purpose=None, limit=15):
    until = time.time() + limit
    while time.time() < until:
        if found := every(start, purpose):
            return found[-1]
        time.sleep(0.005)
    return None


if IS_WINDOWS:
    import ctypes
    from ctypes import wintypes

    user32 = ctypes.windll.user32
    user32.SetProcessDPIAware()
    user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    user32.SetWindowPos.argtypes = [wintypes.HWND, wintypes.HWND] + [ctypes.c_int] * 4 + [wintypes.UINT]

    def find(pid, title):
        found = []

        @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
        def each(window, _):
            owner = wintypes.DWORD()
            user32.GetWindowThreadProcessId(wintypes.HWND(window), ctypes.byref(owner))
            text = ctypes.create_unicode_buffer(300)
            user32.GetWindowTextW(wintypes.HWND(window), text, 300)
            if owner.value == pid and user32.IsWindowVisible(wintypes.HWND(window)) and title in text.value:
                found.append(window)
            return True

        user32.EnumWindows(each, 0)
        return found[0] if found else None

    def place(window):
        user32.SetWindowPos(window, None, 0, 0, 1200, 850, 0x0004)
        user32.SetForegroundWindow(wintypes.HWND(window))

    def move(window, x, y, is_posted):
        x, y = round(x), round(y)
        if is_posted:
            user32.PostMessageW(window, 0x0200, 0, y << 16 | x)
        else:
            # Real input, in parts of 65536 of the screen.
            width, height = user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)
            user32.mouse_event(0x8001, (x * 65536 + width // 2) // width, (y * 65536 + height // 2) // height, 0, 0)

    def button(window, x, y, is_down, is_posted):
        if is_posted:
            user32.PostMessageW(window, 0x0201 if is_down else 0x0202, int(is_down), round(y) << 16 | round(x))
        else:
            user32.mouse_event(0x0002 if is_down else 0x0004, 0, 0, 0, 0)

    def back(window):
        for code, flags in ((0x12, 0), (0x25, 0), (0x25, 2), (0x12, 2)):
            user32.keybd_event(code, 0, flags, 0)
else:
    def xdotool(*words):
        return subprocess.run(["xdotool", *map(str, words)], capture_output=True, text=True).stdout

    def find(pid, title):
        return (xdotool("search", "--onlyvisible", "--name", title).split() or [None])[-1]

    def place(window):
        xdotool("windowsize", window, 1200, 850, "windowmove", window, 0, 0)

    def move(window, x, y, is_posted):
        xdotool("mousemove", round(x), round(y))

    def button(window, x, y, is_down, is_posted):
        xdotool("mousedown" if is_down else "mouseup", 1)

    def back(window):
        xdotool("key", "alt+Left")


class Browser:
    def __init__(self, is_on, is_posted=False, **variables):
        self.is_posted = is_posted
        with changed:
            asked.clear()
        self.folder = work / f"run-{time.time_ns()}"
        for name in ("Sanderling", "sanderling"):
            (self.folder / name).mkdir(parents=True, exist_ok=True)
            (self.folder / name / "settings.json").write_text('{"updates": false, "whats_new": false}')
        self.log = self.folder / "log.txt"
        names = {"SANDERLING_TEST_NEXT_PAGE": "1"} if is_on else {}
        places = dict.fromkeys(("LOCALAPPDATA", "XDG_DATA_HOME"), str(self.folder))
        self.process = subprocess.Popen([program, address], stderr=self.log.open("w"), stdout=subprocess.DEVNULL,
            env={**os.environ, **places, "SANDERLING_USAGE": "0", **names, **variables})
        assert wait_for("/home/false", limit=60), "the page did not come: " + self.log.read_text(errors="replace")[-2000:]
        until = time.time() + 20
        while not (window := find(self.process.pid, "Home")):
            assert time.time() < until, "no window"
            time.sleep(0.1)
        self.window = window
        place(window)
        time.sleep(1.5)
        # Where the page begins.
        for _ in range(5):
            move(window, 801, 600, is_posted)
            time.sleep(0.2)
            move(window, 800, 600, is_posted)
            if at := wait_for("/at/800/") or wait_for("/at/79") or wait_for("/at/", limit=1):
                break
        assert at, "the page does not hear of the mouse"
        x, y = map(float, at[2].split("/")[2:4])
        self.left, self.top = 800 - x, 600 - y

    def go_to(self, top, rest):
        """As a typical hand in the recordings: half a second on the way, then it rests."""
        x, y = self.left + 380, self.top + top + 15
        start = time.perf_counter()
        while (done := (time.perf_counter() - start) / 0.5) < 1:
            done = done ** 3 * (10 - 15 * done + 6 * done ** 2)
            move(self.window, x + 430 * (1 - done), y + 130 * (1 - done), self.is_posted)
            time.sleep(0.008)
        move(self.window, x, y, self.is_posted)
        self.at = x, y
        time.sleep(rest)

    def click(self):
        now = time.perf_counter()
        button(self.window, *self.at, True, self.is_posted)
        time.sleep(0.09)
        button(self.window, *self.at, False, self.is_posted)
        return now

    def lines(self):
        return [line.strip() for line in self.log.read_text(errors="replace").splitlines() if "next page" in line]

    def close(self):
        self.process.kill()
        self.process.wait()
        time.sleep(0.3)
        shutil.rmtree(self.folder, ignore_errors=True)


faults = []


def check(what, is_right, more=""):
    print("  ok   " if is_right else "  WRONG", what, more, flush=True)
    if not is_right:
        faults.append(what)


def try_all(is_posted):
    print("POSTED messages" if is_posted else "REAL mouse", flush=True)
    browser = Browser(True, is_posted)
    try:
        browser.go_to(300, 0.5)
        loaded = wait_for("/loaded/true/hidden", limit=5)
        check("is prepared before the click", loaded)
        time.sleep(0.5)
        check("its beacon waits", not every("/beacon"))
        check("its cookie is unseen", not any("script=1" in line[4] for line in every("/at/")))
        browser.click()
        shown = wait_for("/shown/false/visible", limit=5)
        check("is shown by the click", shown)
        check("the beacon goes", wait_for("/beacon", limit=5))
        # Today's early fetch can come first, if the mouse is over the link before the model is sure.
        check("the click asks for nothing", not every("/next", False), str([line[3] for line in every("/next")]))
        time.sleep(0.7)
        if not is_posted:
            back(browser.window)
            check("going back gives the old page", wait_for("/home/true", limit=5))
        print("  ", browser.lines(), flush=True)
    finally:
        browser.close()
    browser = Browser(True, is_posted)
    try:
        browser.go_to(400, 0.8)
        check("a link that signs out is left alone", not every("/logout"))
        print("  ", browser.lines(), flush=True)
    finally:
        browser.close()
    browser = Browser(True, is_posted, SANDERLING_TEST_MEANS="battery")
    try:
        browser.go_to(300, 0.8)
        check("nothing on battery", not every("/loaded/true"))
    finally:
        browser.close()


def times():
    print("TIMES from the press until the page shows, ms; the hand rests 0.13 s", flush=True)
    all = {"today": [], "prepared": []}
    used = 0
    for turn in range(repeats):
        for which in ("today", "prepared") if turn % 2 else ("prepared", "today"):
            browser = Browser(which == "prepared")
            try:
                browser.go_to(300, 0.13)
                start = browser.click()
                shown = wait_for("/shown/false/visible", limit=10)
                all[which].append(round((shown[0] - start) * 1000) if shown else None)
                used += any(" shows " in line for line in browser.lines())
            finally:
                browser.close()
    for which, numbers in all.items():
        known = [n for n in numbers if n is not None]
        print(f"  {which:9s} median {statistics.median(known) if known else None}  {numbers}", flush=True)
    print(f"  prepared page used in {used} of {repeats}", flush=True)


work.mkdir(parents=True, exist_ok=True)
for step in (lambda: try_all(False), times, lambda: try_all(True)) if IS_WINDOWS else (lambda: try_all(False), times):
    try:
        step()
    except Exception as error:  # The other steps still say something.
        faults.append(repr(error))
        print("  FAILED", repr(error), flush=True)
print("FAULTS", faults)
sys.exit(bool(faults))
