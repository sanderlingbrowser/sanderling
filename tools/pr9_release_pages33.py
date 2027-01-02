"""Locate changes in cold navigation and first-use script time across shipped previews."""
from http.server import HTTPServer
from pathlib import Path
import hashlib
import json
import os
import platform
import subprocess
import sys
import tarfile
import threading
import urllib.request

import bench_engine
from bench_jit import Page


PACKAGES = {
    25: "caf26c3413da9a7a10f5637a0e47ad2d321b7e9c5ee84053a7aefe9c574f4f7e",
    27: "f848af188b83b623ba66137fbc5e109a4f416e19c715bda5b4b19c9f55a293c5",
    28: "8bcd70f89a4ac963960200cd66ff1edcb6b63e7798f06bc1ef825914ccd19a67",
    29: "41178931bc5ad6a10398f8a09689ddea3e2a15156d6d32119edc83e442f14690",
    30: "a6a9902997eb767a7739d1d5a3a4f2c75cea6a7673bbad898decb43d46261960",
    31: "bceb35f1d5f9da22b57dc98c84f41bcc9cd302f385fca62accf59e7aeffa1342",
    32: "8e1b6c1c8f20d868f8272a9c61300df8f20f144e6c1b516dd793a0296eae972e",
    33: "52c6e0e3d5a2fd4d1a1a4ea3019d588ba6e9ebccd514b5545a5f44babd52368f",
}


def download(version, digest):
    tag = f"0.1.0-preview.{version}"
    url = f"https://github.com/sanderlingbrowser/sanderling/releases/download/v{tag}/sanderling-{tag}-linux-x64.tar.xz"
    archive = Path(f"{tag}.tar.xz")
    urllib.request.urlretrieve(url, archive)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        raise ValueError(f"Release {version}: archive digest mismatch")
    folder = Path("packages") / str(version)
    with tarfile.open(archive) as bundle:
        bundle.extractall(folder, filter="data")
    exe, = (p for p in folder.rglob("sanderling") if p.is_file())
    return exe.resolve()


def collect(worker):
    out = Path("results")
    out.mkdir(exist_ok=True)
    exes = {v: download(v, sha) for v, sha in PACKAGES.items()}
    ids = {v: hashlib.sha256(exe.read_bytes()).hexdigest() for v, exe in exes.items()}
    (out / "packages.json").write_text(json.dumps(ids, indent=2))
    cpu = subprocess.check_output(["lscpu"], text=True)
    (out / "worker.txt").write_text(platform.platform() + "\n" + cpu)
    fixtures = {name: bench_engine.workload(name) for name in ("reports", "pricing")}
    with HTTPServer(("127.0.0.1", 0), Page) as server, (out / "visits.jsonl").open("w") as output:
        server.pages = {f"/{name}": html for name, (html, _, _) in fixtures.items()}
        threading.Thread(target=server.serve_forever, daemon=True).start()
        versions = list(exes)
        n = len(versions)
        # Williams design for an even number of versions. Every release gets each order position once.
        pattern = [0, 1, n-1, 2, n-2, 3, n-3, 4]
        for block in range(n):
            sequence = [versions[(i+block) % n] for i in pattern]
            if worker:
                sequence.reverse()
            for page in (list(fixtures) if (block+worker) % 2 == 0 else reversed(fixtures)):
                html, names, expected = fixtures[page]
                for position, version in enumerate(sequence):
                    url = f"http://127.0.0.1:{server.server_port}/{page}"
                    data = bench_engine.run(exes[version], url, {}, False, names)
                    if data["results"] != expected:
                        raise ValueError(f"Release {version}: wrong {page} answers")
                    row = dict(worker=worker, block=block, position=position, version=version,
                               page=page, fixture=hashlib.sha256(html).hexdigest(), data=data)
                    output.write(json.dumps(row)+"\n")
                    output.flush()
            print(f"Worker {worker} finished block {block+1}/{n}", flush=True)
        server.shutdown()


if __name__ == "__main__":
    if os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
        raise SystemExit("This study runs on a GitHub-hosted VM.")
    collect(int(sys.argv[1]))
