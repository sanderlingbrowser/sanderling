"""Lets Cargo see which files have not changed since the build in the cache.

    python3 packaging/macos/unchanged.py before|after

Cargo goes by the time of a file, and a fresh copy of the repository has only new ones, so it would
build the whole engine again. `after` notes what was built. Call it only when everything was.
`before` gives an old time to every file that is still the same.
"""

import os
import subprocess
import sys
from pathlib import Path

NOTE = Path("target/built-files.txt")
OLD = 1_000_000_000


def tracked():
    output = subprocess.run(
        ("git", "ls-tree", "-r", "-z", "HEAD"), check=True, stdout=subprocess.PIPE, encoding="utf-8"
    ).stdout
    return dict(reversed(entry.split("\t", 1)) for entry in output.split("\0") if entry)


def before():
    if not NOTE.exists():
        print("nothing was built before")
        return
    lines = NOTE.read_text(encoding="utf-8").split("\0")
    built = dict(reversed(line.split("\t", 1)) for line in lines if line)
    now = tracked()
    changed = {path for path in built.keys() | now.keys() if built.get(path) != now.get(path)}
    # Build scripts can watch whole folders.
    folders = {parent for path in changed for parent in Path(path).parents}
    # Windows cannot do it for links, and Git writes ordinary files there instead of them.
    follows = os.utime not in os.supports_follow_symlinks
    for path in now.keys() - changed:
        os.utime(path, (OLD, OLD), follow_symlinks=follows)
    for folder in {parent for path in now for parent in Path(path).parents} - folders:
        os.utime(folder, (OLD, OLD))
    print(f"{len(changed)} of {len(now)} files have changed")


def after():
    NOTE.write_text("\0".join(f"{about}\t{path}" for path, about in tracked().items()), encoding="utf-8")


if __name__ == "__main__":
    {"before": before, "after": after}[sys.argv[1]]()
