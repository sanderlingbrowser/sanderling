"""Prepare the bundled filter index for a staged, stripped Linux x64 browser."""
import hashlib
import os
from pathlib import Path
import subprocess
import sys
from tempfile import NamedTemporaryFile


STAMP = b"SanderlingRules1"
HEADER = 72


def install(folder):
    program = folder / "sanderling"
    lists = folder / "lists"
    # Only the release's own parser can make its index. Packaging fails before any new
    # archive is published if this step fails. Raw cargo builds simply use the text lists.
    subprocess.run([program.resolve(), "--compile-filter-lists", lists.resolve()], check=True)
    with (lists / "compiled-v1.bin").open("rb") as image:
        header = image.read(HEADER)
        if len(header) != HEADER or header[:8] != b"SLRULE1\0":
            raise ValueError("unexpected bundled filter header")
    # Linux loads ELF segments at their recorded offsets. A trailer after the last one
    # lets the running browser authenticate the index without relinking it.
    trailer = STAMP + hashlib.sha256(header).digest()
    with program.open("rb") as source, NamedTemporaryFile(dir=folder, delete=False) as target:
        temporary = Path(target.name)
        try:
            size = source.seek(0, os.SEEK_END)
            if size < len(trailer):
                raise ValueError("incomplete Linux executable")
            source.seek(-len(trailer), os.SEEK_END)
            if source.read(len(STAMP)) == STAMP:
                size -= len(trailer)
            source.seek(0)
            if source.read(4) != b"\x7fELF":
                raise ValueError("expected a staged ELF executable")
            source.seek(0)
            while size:
                chunk = source.read(min(size, 1 << 20))
                if not chunk:
                    raise OSError("short read of staged executable")
                target.write(chunk)
                size -= len(chunk)
            target.write(trailer)
            target.flush()
            temporary.chmod(program.stat().st_mode & 0o777)
            os.replace(temporary, program)
        finally:
            temporary.unlink(missing_ok=True)


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: filter_image.py STAGED_PROGRAM_DIRECTORY")
    install(Path(sys.argv[1]))
