"""Attribute Linux PSS at two checkpoints. Run under Xvfb with a release binary.

The --read case blocks a local image request so the document stays alive.
The --mcp case samples a separate process before opening any page.
This is a diagnostic snapshot, not a timed benchmark.
"""
import collections
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def breakdown(path):
    sizes = collections.Counter()
    with (path / 'smaps').open() as stream:
        for line in stream:
            if line.startswith('Pss:'):
                sizes[key] += int(line.split()[1])
            elif '-' in line.split(' ', 1)[0] and line[0] in "0123456789abcdef":
                fields = line.split(None, 5)
                name = fields[5].strip() if len(fields) > 5 else ''
                if not name or name.startswith(('[anon', '[heap')):
                    key = 'anonymous'
                elif name.startswith(('/dev/shm', '/memfd:', '/SYSV', '/dev/zero')):
                    key = 'shared buffers'
                elif name.startswith('['):
                    key = 'other'
                else:
                    key = Path(name).name
    return sizes


def snapshot(session, label):
    total = collections.Counter()
    rows = []
    denied = 0
    for path in Path('/proc').iterdir():
        if not path.name.isdecimal():
            continue
        try:
            if os.getsid(int(path.name)) != session:
                continue
            args = (path / 'cmdline').read_bytes().split(b'\0')
            role = 'parent' if int(path.name) == session else 'child'
            # Report only the switch name. Never log addresses or argument values.
            if len(args) > 1 and args[1].startswith(b'--'):
                role += ':' + args[1].split(b'=')[0].decode(errors='replace')[:40]
            sizes = breakdown(path)
            total.update(sizes)
            rows.append([role, sum(sizes.values()), sizes.most_common(5)])
        except (FileNotFoundError, ProcessLookupError):
            continue
        except PermissionError:
            denied += 1
    print(json.dumps(dict(stage=label, pss_kib=sum(total.values()), denied=denied,
                          mappings=total.most_common(15), processes=rows)), flush=True)
    if not total or denied:
        raise RuntimeError('incomplete sample')


class Hold(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header('Content-Type', 'text/html' if self.path == '/' else 'image/svg+xml')
        self.end_headers()
        if self.path == '/':
            self.wfile.write(b'<!doctype html><p>ReadReady</p><img src="/hold.svg">')
        elif self.path == '/hold.svg':
            self.server.reached.set()
            self.server.release.wait(8)
            self.wfile.write(b'<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>')

    def log_message(self, *args):
        pass


def measure(binary):
    with subprocess.Popen([binary, '--mcp'], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, start_new_session=True) as proc:
        try:
            time.sleep(2)
            snapshot(proc.pid, 'idle-mcp')
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                raise

    with ThreadingHTTPServer(('127.0.0.1', 0), Hold) as server:
        server.reached = threading.Event()
        server.release = threading.Event()
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f'http://127.0.0.1:{server.server_port}/'
        try:
            with subprocess.Popen([binary, '--read', url], start_new_session=True,
                                  stdout=subprocess.PIPE) as proc:
                try:
                    if not server.reached.wait(5):
                        raise RuntimeError('fixture did not request image')
                    time.sleep(.1)
                    snapshot(proc.pid, 'pending-image')
                finally:
                    server.release.set()
                    try:
                        out, _ = proc.communicate(timeout=10)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        raise
                if proc.returncode or b'ReadReady' not in out:
                    raise RuntimeError('incomplete page')
        finally:
            server.shutdown()


if __name__ == '__main__':
    measure(sys.argv[1])
