"""Read a bounded batch in one temporary Sanderling profile.

Run python3 tools/agent_batch.py BROWSER URL [URL ...]. Use only for related
tasks from one trust domain. Each batch shares cookies, storage and history,
including across redirects. Use separate invocations for isolation. Output is
JSONL containing untrusted page text. This does not change browser defaults.
"""
import argparse
import json
import subprocess
import sys
import threading
from urllib.parse import urlsplit

from console import Browser


def read_batch(binary, urls, *, timeout=30, observe=None, ready=None):
    if not 1 <= len(urls) <= 32:
        raise ValueError("Supply 1 to 32 related pages per browser")
    origins = set()
    for url in urls:
        parsed = urlsplit(url)
        if parsed.scheme not in ("http", "https") or not parsed.hostname or parsed.username is not None:
            raise ValueError("Expected an HTTP(S) URL without credentials")
        origins.add((parsed.scheme, parsed.hostname, parsed.port))
    if len(origins) != 1:
        raise ValueError("Start a separate batch per origin")
    if ready is not None and len(ready) != len(urls):
        raise ValueError("Expected one readiness condition per page")
    rows = []
    with subprocess.Popen([binary, "--mcp"], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True, encoding="utf-8",
                          start_new_session=sys.platform != "win32") as process:
        client = Browser(process)
        try:
            for index, url in enumerate(urls):
                timer = threading.Timer(timeout, process.kill)
                timer.start()
                try:
                    reply = client.request("tools/call", name="open", arguments={"url": url})
                    marker = ready[index] if ready else None
                    if marker and not reply.get("isError"):
                        waited = client.request("tools/call", name="wait",
                                                arguments={"text": marker, "seconds": 3})
                        if waited.get("isError"):
                            raise RuntimeError("Page did not reach the requested state")
                        reply = client.request("tools/call", name="read", arguments={})
                finally:
                    timer.cancel()
                    timer.join()
                if reply.get("isError"):
                    raise RuntimeError("Sanderling could not open the page")
                text = "\n".join(c["text"] for c in reply["content"] if c["type"] == "text")
                if not text.strip():
                    raise RuntimeError("Empty browser response")
                rows.append(text)
                if observe:
                    observe(process.pid)
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                raise
        if process.returncode:
            raise subprocess.CalledProcessError(process.returncode, process.args)
    return rows


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("browser")
    parser.add_argument("urls", nargs="+")
    parser.add_argument("--ready", action="append", help="Visible text required per URL, in order")
    args = parser.parse_args()
    for address, text in zip(args.urls, read_batch(args.browser, args.urls, ready=args.ready)):
        print(json.dumps({"url": address, "text": text}))
