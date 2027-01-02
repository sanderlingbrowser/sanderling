"""Asks Sanderling by AppleScript for its windows, with and without private ones, and prints what
each of its processes says. Removes Sanderling's data of this user: only for build machines.

    python3 packaging/macos/try_script.py APP"""

import http.server
import os
import shutil
import subprocess
import sys
import threading
import time

DATA = os.path.expanduser("~/Library/Application Support/Sanderling")
failed = []


class Pages(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        page = f"<title>Page {self.path[1:]}</title>text".encode() if self.path != "/untitled" else b"text"
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(page)))
        self.end_headers()
        self.wfile.write(page)

    def log_message(self, *_):
        pass


def osa(script, language="AppleScript"):
    started = time.monotonic()
    try:
        answer = subprocess.run(["osascript", "-s", "s", "-l", language, "-e", script], capture_output=True, text=True, timeout=7)
    except subprocess.TimeoutExpired:
        return "NO ANSWER in 7 s"
    took = time.monotonic() - started
    text = answer.stdout.strip() if answer.returncode == 0 else "ERROR " + answer.stderr.strip()
    return text + (f"   ({took:.1f} s)" if took > 2 else "")


def check(name, is_fine, seen=""):
    # Silence proves nothing.
    is_fine = bool(is_fine) and not any(word in str(seen) for word in ("NO ANSWER", "ERROR"))
    print(f"{'ok   ' if is_fine else 'WRONG'} {name}: {seen}", flush=True)
    if not is_fine:
        failed.append(name)


def events(what):
    return osa(f'tell application "System Events" to {what}')


def front(pid):
    events(f"set frontmost of (first process whose unix id is {pid}) to true")
    time.sleep(1.5)


def key(pid, letter, modifiers="command down"):
    front(pid)
    events(f'keystroke "{letter}" using {{{modifiers}}}')
    time.sleep(3)


def by_process(pid, what):
    """To exactly this process, as the system picks one of them if only the name is given."""
    return osa(f"JSON.stringify(Application({pid}).{what})", "JavaScript")


def tell(what):
    return osa(f'tell application "{APP}" to {what}')


QUESTIONS = ["count windows", "URL of active tab of front window", "title of active tab of front window", "URL of every tab of every window", "every window", "exists window 1", "properties of tab 1 of window 1", "active tab of window 1", "name", "version", "frontmost", "id of window 1", "name of window 1", "bounds of window 1", 'URL of tab 1 of window 9', "windows whose name is \"x\""]


def state(name, pids):
    print(f"--- {name}", flush=True)
    for question in QUESTIONS:
        print(f"      {question}: {tell(question)}", flush=True)
    for which, pid in pids.items():
        urls = by_process(pid, "windows.tabs.url()")
        count = by_process(pid, "windows.length")
        one = by_process(pid, "windows[0].activeTab.url()")
        print(f"      {which} process alone: {count} windows, {urls}, in front {one}", flush=True)


def why(pid):
    """Whether it is the Mac that holds questions back, or Sanderling that does not answer."""
    subprocess.run(["open", "-g", "-a", "TextEdit"])
    time.sleep(4)
    print("TextEdit, count windows:", osa('tell application "TextEdit" to count windows'), flush=True)
    print("TextEdit, exists window 1:", osa('tell application "TextEdit" to exists window 1'), flush=True)
    asking = subprocess.Popen(["osascript", "-e", f'tell application "{APP}" to count windows'])
    time.sleep(3)
    print("processes with windows:", events("get name of every process whose visible is true"), flush=True)
    print("who asks:", events('get {name, count of windows} of (every process whose name is "UserNotificationCenter" or name is "universalAccessAuthWarn" or name is "CoreServicesUIAgent")'), flush=True)
    print(subprocess.run(["sample", str(pid), "1"], capture_output=True, text=True).stdout[:5000], flush=True)
    asking.kill()
    log = subprocess.run(["log", "show", "--last", "1m", "--style", "compact", "--predicate", 'subsystem == "com.apple.TCC" AND eventMessage CONTAINS "AppleEvents"'], capture_output=True, text=True).stdout
    print(log[-6000:], flush=True)


def private_pid(browser):
    found = subprocess.run(["pgrep", "-P", str(browser), "-f", "--", "--private"], capture_output=True, text=True).stdout.split()
    return int(found[0]) if found else None


def start(*arguments):
    process = subprocess.Popen([PROGRAM, *arguments], stdout=subprocess.DEVNULL, stderr=sys.stdout.fileno())
    for _ in range(80):
        time.sleep(0.5)
        if events(f"count windows of (first process whose unix id is {process.pid})") not in ("0", "") and not events(f"count windows of (first process whose unix id is {process.pid})").startswith("ERROR"):
            break
    time.sleep(4)
    return process


if os.environ.get("CI") != "true":
    sys.exit("this removes Sanderling's data, so it only runs on a build machine")
APP = os.path.abspath(sys.argv[1])
PROGRAM = os.path.join(APP, "Contents/MacOS/sanderling")
subprocess.run(["sdef", APP], check=True, stdout=subprocess.DEVNULL)
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Pages)
threading.Thread(target=server.serve_forever, daemon=True).start()
site = f"127.0.0.1:{server.server_port}"
shutil.rmtree(DATA, ignore_errors=True)
os.makedirs(DATA)
with open(os.path.join(DATA, "settings.json"), "w") as file:
    file.write("{}")

# GitHub's Mac asks the user before one program may ask another for its windows, and nobody is there
# to answer. Only "exists" goes through without that, for every program.
# JavaScript's own exists() sends another event, so this one is made by hand.
ASK = """
ObjC.import("Foundation");
const D = $.NSAppleEventDescriptor;
const code = text => [...text].reduce((sum, letter) => sum * 256 + letter.charCodeAt(0), 0);
function element(kind, index, container) {
    const record = D.recordDescriptor;
    record.setDescriptorForKeyword(D.descriptorWithTypeCode(code(kind)), code("want"));
    record.setDescriptorForKeyword(D.descriptorWithEnumCode(code("indx")), code("form"));
    record.setDescriptorForKeyword(D.descriptorWithInt32(index), code("seld"));
    record.setDescriptorForKeyword(container || D.nullDescriptor, code("from"));
    return record.coerceToDescriptorType(code("obj "));
}
function exists(pid, what) {
    const event = D.appleEventWithEventClassEventIDTargetDescriptorReturnIDTransactionID(code("core"), code("doex"), D.descriptorWithProcessIdentifier(pid), -1, 0);
    event.setParamDescriptorForKeyword(what, code("----"));
    const reply = event.sendEventWithOptionsTimeoutError(0x13, 3, null);
    if (reply.isNil()) return "no reply";
    const answer = reply.paramDescriptorForKeyword(code("----"));
    return answer.isNil() ? "no answer" : Boolean(answer.booleanValue);
}
"""
SWITCH = ASK + """
const system = Application("System Events");
const process = id => system.processes.whose({unixId: id})[0];
const has = () => exists(NORMAL, element("cwin", 1));
const first = process(NORMAL), second = process(PRIVATE), out = {lost: [], stuck: [], other: [], rounds: 0};
for (let round = 0; round < 60; round++) {
    if (AT_ONCE) for (let i = 0; i < 4; i++) { second.frontmost = true; first.frontmost = true; }
    first.frontmost = true; delay(0.6);
    const before = has();
    if (before === false) { const front = first.frontmost(); delay(1.2); out.stuck.push([round, front, has(), first.frontmost()]); } else if (before !== true) out.other.push(before);
    second.frontmost = true;
    if (AT_ONCE) { for (let i = 0; i < 8; i++) { has(); delay(0.05); } }
    delay(0.8);
    const after = has();
    if (after === true) { delay(1); out.lost.push([round, has()]); } else if (after !== false) out.other.push(after);
    out.rounds++;
}
JSON.stringify(out)"""


def exists(name, pids):
    for which, pid in pids.items():
        script = ASK + f"""const w = element("cwin", 1);
JSON.stringify({{window1: exists({pid}, w), window2: exists({pid}, element("cwin", 2)), tab1: exists({pid}, element("CrTb", 1, w)), tab2: exists({pid}, element("CrTb", 2, w))}})"""
        print(f"{name}, {which} process: {osa(script, 'JavaScript')}", flush=True)
    print(f"{name}, by name: {tell('exists window 1')}", flush=True)


browser = start(f"http://user:secret@{site}/one")
exists("one window", {"normal": browser.pid})
key(browser.pid, "n")
exists("two windows", {"normal": browser.pid})
key(browser.pid, "n", "command down, shift down")
time.sleep(4)
private = private_pid(browser.pid)
pids = {"normal": browser.pid, "private": private}
front(private)
exists("private in front", pids)
events('set frontmost of process "Finder" to true')
time.sleep(1.5)
exists("Finder in front of private", pids)
front(browser.pid)
exists("private behind", pids)
for at_once in ("false", "true"):
    script = SWITCH.replace("NORMAL", str(browser.pid)).replace("PRIVATE", str(private)).replace("AT_ONCE", at_once)
    answer = subprocess.run(["osascript", "-l", "JavaScript", "-e", script], capture_output=True, text=True, timeout=480)
    print(f"60 switches, asked meanwhile: {at_once}:", answer.stdout.strip(), answer.stderr.strip()[:500], flush=True)
subprocess.run(["kill", str(private)])
browser.terminate()
