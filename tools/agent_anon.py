"""Linux anonymous-memory attribution on a synthetic MCP workload.

All values in KiB. Keys ending in pss are proportional, the remaining
mapping categories count anonymous resident bytes in KiB. A large private no-reserve region is a proxy for the
allocator in memory/src/region.rs, not a per-object allocation trace.
Only compare filter modes on these local pages, inside a disposable runner.
"""
import argparse
import collections
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading
import time

from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler
from console import Browser


def classify(name, perms, fields, flags):
    if name == '[heap]':
        return 'libc_heap'
    if name and not name.startswith('[anon'):
        return 'file_cow' if name.startswith('/') else 'special'
    if 'x' in perms:
        return 'executable'
    if 'nr' in flags and fields['Size'] >= 512 * 1024 * 1024:
        return 'large_reservation'
    return 'other_anon'


def maps(lines):
    totals = collections.Counter()
    sizes = collections.Counter()
    fields = {}
    for line in lines:
        if re.match(r'^[0-9a-f]+-[0-9a-f]+ ', line):
            parts = line.split(None, 5)
            perms = parts[1]
            name = parts[5].strip() if len(parts) > 5 else ''
            fields = {}
        elif line.startswith(('Pss:', 'Size:', 'Anonymous:')):
            k, value, _ = line.split()
            fields[k[:-1]] = int(value)
        elif line.startswith('VmFlags:'):
            totals['pss'] += fields['Pss']
            if 'LLVM' in name or 'libgallium' in name:
                totals['driver_pss'] += fields['Pss']
            # Anonymous is RSS. Keep this separate from proportional metrics.
            kind = classify(name, perms, fields, line.split())
            if kind not in ('file_cow', 'special'):
                totals[kind + '_pss'] += fields['Pss']
            if fields['Anonymous']:
                totals[kind] += fields['Anonymous']
                if kind == 'other_anon':
                    sizes[fields['Size']] += fields['Anonymous']
    return dict(totals), sizes.most_common(4)


def measure(pid, stage, mode, trial):
    rows = []
    for path in Path('/proc').iterdir():
        if not path.name.isdigit():
            continue
        try:
            if os.getsid(int(path.name)) != pid:
                continue
            command = (path / 'cmdline').read_bytes().split(b'\0')
            role = 'parent' if int(path.name) == pid else 'child'
            if len(command) > 1 and command[1] in (b'--decoder-process', b'--content-process',
                                                     b'--network-process', b'--drawing-process'):
                role = command[1].decode()[2:-8]
            with (path / 'smaps').open() as src:
                values, sizes = maps(src)
            if not values.get('pss'):
                continue
            rows.append(dict(role=role, **values, top_sizes=sizes))
        except (FileNotFoundError, ProcessLookupError):
            continue
    if not any(r['role'] == 'parent' for r in rows):
        raise RuntimeError('No parent sample')
    print(json.dumps(dict(mode=mode, trial=trial, stage=stage, rows=rows)), flush=True)


class Page(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header('Content-Type', 'text/html')
        self.end_headers()
        self.wfile.write(b"""<!doctype html><p>PageReady</p>
            <button onclick="this.textContent='Done'">PressMe</button>""")

    def log_message(self, *args):
        pass


def trial(binary, port, mode, iteration):
    command = [binary, '--mcp']
    if mode == 'control':
        command.append('--allow-ads')
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True, start_new_session=True) as proc:
        def take(stage):
            measure(proc.pid, stage, mode, iteration)

        def call(name, **args):
            result = browser.request('tools/call', name=name, arguments=args)
            if result.get('isError'):
                raise RuntimeError(name)
            return result['content']

        try:
            browser = Browser(proc)
            browser.request('tools/list')
            time.sleep(2)
            take('idle')
            if 'PageReady' not in str(call('open', url=f'http://127.0.0.1:{port}/')):
                raise RuntimeError('incomplete page')
            take('text')
            call('click', element='PressMe')
            if 'Done' not in str(call('read')):
                raise RuntimeError('missing click result')
            take('click')
            if not any(c['type'] == 'image' and len(c['data']) > 500 for c in call('screenshot')):
                raise RuntimeError('missing screenshot')
            take('pixels')
            time.sleep(3)
            take('rest')
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                raise
        if proc.returncode:
            raise RuntimeError('browser exit')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary')
    parser.add_argument('--pending', action='store_true', help='measure before a parser-blocking script completes')
    args = parser.parse_args()
    if args.pending:
        import agent_maps
        for i in range(4):
            agent_maps.measure(args.binary, lambda pid, stage: measure(pid, stage, 'normal', i))
        sys.exit(0)

    with ThreadingHTTPServer(('127.0.0.1', 0), Page) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for i, mode in enumerate(['normal', 'control', 'control', 'normal', 'normal', 'control']):
                trial(args.binary, server.server_port, mode, i)
        finally:
            server.shutdown()
