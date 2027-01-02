"""Writes the page about compatibility from what `api.py` and the tests of popular extensions found.

    python3 tools/extension-api/page.py api.json results.json list.json "Tested on ..." > page.html

`results.json` has the name, version, verdict and note of each extension, and `list.json` the
permissions that each asks for (`perms`).

With `--site` in front, it writes the page for sanderlingbrowser.com/extensions, which looks like the
rest of that site and asks no other host for anything.
"""

import collections
import json
import pathlib
import re
import sys

# Parts that come with a permission of another name, or with none.
NAMES = {"declarativeNetRequestWithHostAccess": "declarativeNetRequest", "menus": "contextMenus"}

IS_SITE = sys.argv[1] == "--site"
arguments = sys.argv[2:] if IS_SITE else sys.argv[1:]
api, results, asked = (json.load(open(path)) for path in arguments[:3])
use = collections.Counter()
for extension in asked:
    names = {NAMES.get(name, name).split(".")[0] for name in extension["perms"]}
    use.update(name for name in names if name in api["api"])
data = {
    **api,
    "use": use,
    "tested": arguments[3],
    "extensions": [
        {key: it[key] for key in ("name", "version", "verdict", "note")} for it in results
    ],
}
here = pathlib.Path(__file__).parent
page = (here / "page.html").read_text()
if IS_SITE:
    # The icon is the same as on the page with the numbers of users.
    icon = re.search(r'<link rel="icon"[^\n]*', (here.parent.parent / "metrics/stats.html").read_text())
    page = re.sub(r'<link rel="stylesheet"[^\n]*\n|<meta name="claude:search"[^\n]*\n', "", page)
    page = page.replace("<title>Extension compatibility<", "<title>Chrome extensions in Sanderling<")
    for part in ("HEAD", "NAV", "FOOTER"):
        text = (here / "site" / f"{part.lower()}.html").read_text().replace("ICON", icon[0])
        page = page.replace(f"<!--{part}-->", text.strip())
page = re.sub(r"<!--[A-Z]+-->\n", "", page)
# So that no text can end the script.
print(page.replace("/*DATA*/", json.dumps(data, ensure_ascii=False).replace("<", "\\u003c")))
