"""Compares the `chrome` API that extensions get in Sanderling with that of a real Chromium.

    python3 tools/extension-api/api.py path/to/sanderling path/to/chromium > api.json

Both run the extension in `probe`, which lists the functions and events that a service worker has.
A function that is there can still do less than in Chromium, so this says what is there, not that
all of it works. Needs a screen, such as that of `xvfb-run`.

A setting, which is an object with `get`, `set` and `clear`, counts as one. Parts that only ChromeOS
has, and those that Chromium's documentation does not have, are left out.

A function of Sanderling is `missing` if it is not there or only gives an error. An event is
`silent` if it can be listened for, but nothing in the browser ever sends it. A setting is `fixed` if
it can be read, but not changed. A function is `empty` if it answers, but does nothing.
"""

import http.server
import json
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
SOURCE = HERE.parent.parent / "src" / "extensions"
# Every object that listens for events has these.
OF_EVENTS = re.compile(r"\.(on[A-Z]\w*)\.\w+$")
OF_SETTINGS = {"get", "set", "clear", "onChange", "getResourceIdentifiers"}
LEFT_OUT = re.compile(
    r"^(csi|loadTimes|clipboard\..*|dom\.openOrClosedShadowRoot|extension\.setUpdateUrlData"
    r"|runtime\.(restart.*|markListenerRegistrationComplete|onExtensionLoaded|onEnabled)"
    r"|webRequest\.onActionIgnored|storage\.managed\.(set|remove|clear|setAccessLevel)"
    r"|system\.display\.(?!getInfo|onDisplayChanged).*)$"
)
# Where the name of an event is put together from parts.
SENT_IN = {
    "webNavigation": ["mod.rs", "session.rs"],
    "webRequest": ["requests.rs"],
    "downloads": ["downloads.rs"],
    "sidePanel": ["side_panel.rs"],
}
# Functions that answer as if all went well, but do nothing. Nothing finds these but reading the code.
EMPTY = {
    "identity": {"clearAllCachedAuthTokens", "getAccounts", "getProfileUserInfo", "removeCachedAuthToken"},
    "management": {"getPermissionWarningsById", "getPermissionWarningsByManifest"},
    "tabs": {"setZoomSettings"},
    "browsingData": {
        *("removeAppcache", "removeFileSystems", "removeFormData"),
        *("removePasswords", "removePluginData", "removeWebSQL"),
    },
}


def ask(command):
    """Runs a browser until the probe has sent its list."""
    answers = []

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            answers.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(204)
            self.end_headers()

        def do_OPTIONS(self):
            self.send_response(204)
            self.send_header("Access-Control-Allow-Origin", "*")
            self.end_headers()

        def log_message(self, *_):
            pass

    with http.server.HTTPServer(("127.0.0.1", 8733), Handler) as server:
        server.timeout = 60
        process = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            server.handle_request()
            if not answers:
                server.handle_request()
        finally:
            process.terminate()
            process.wait()
    if not answers:
        sys.exit(f"{command[0]} has sent nothing")
    return answers[0]


def main(sanderling, chromium):
    with tempfile.TemporaryDirectory() as folder:
        folder = pathlib.Path(folder)
        shutil.copytree(HERE / "probe", folder / "sanderling" / "extensions" / "probe")
        ours = ask(["env", f"XDG_DATA_HOME={folder}", sanderling])
        theirs = ask(
            [
                chromium,
                "--headless=new",
                "--no-sandbox",
                f"--user-data-dir={folder / 'chromium'}",
                f"--load-extension={HERE / 'probe'}",
            ]
        )
    rust = {path.name: path.read_text() for path in SOURCE.glob("*.rs")}
    everything = "".join(rust.values())

    def is_sent(name):
        namespace, _, member = name.rpartition(".")
        # `api.js` makes these from the one for all areas.
        if re.fullmatch(r"storage\.(local|sync|session)\.onChanged", name):
            return True
        parts = "".join(rust[file] for file in SENT_IN.get(namespace, []))
        return f'"{name}"' in everything or f'"{member}"' in parts

    settings = {name[:-4] for name in theirs if name.endswith(".set")}
    settings = {it for it in settings if f"{it}.clear" in theirs and not it.startswith("storage")}
    result = {}
    for name, kind in sorted(theirs.items()):
        if OF_EVENTS.search(name) or LEFT_OUT.match(name):
            continue
        parent, _, member = name.rpartition(".")
        if parent in settings and member in OF_SETTINGS:
            if member != "set":
                continue
            name, kind = parent, "setting"
            if parent.startswith("privacy."):
                state = "fixed" if name + ".get" in ours else "missing"
            else:
                state = "there" if ours.get(name + ".set") == "function" else "missing"
        elif kind == "event":
            state = "missing" if ours.get(name) != "event" else "there" if is_sent(name) else "silent"
        else:
            state = "there" if ours.get(name) == "function" else "missing"
        namespace, _, member = name.partition(".")
        if state == "there" and member in EMPTY.get(namespace, ()):
            state = "empty"
        result.setdefault(namespace, {})[member] = [kind, state]
    version = subprocess.run([chromium, "--version"], capture_output=True, text=True).stdout.strip()
    json.dump({"compared_with": version, "api": result}, sys.stdout, indent=1)


main(*sys.argv[1:])
