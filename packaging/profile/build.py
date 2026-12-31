#!/usr/bin/env python3
"""Runs `cargo build` with the record of what runs often: `build.py --profile preview --locked --bin sanderling`.

With PROFILE_RECORD=folder the program makes a record instead, see README.md."""
import json
import lzma
import os
import pathlib
import re
import subprocess
import sys


here = pathlib.Path(__file__).resolve().parent
top = here.parent.parent
LINUX = "x86_64-unknown-linux-gnu"


def compiler_hosts():
    version = subprocess.check_output(["rustc", "-vV"], cwd=top, text=True)
    return [line[6:] for line in version.splitlines() if line.startswith("host: ")]


def linux_default(config):
    # Cargo merges the configuration hierarchy, includes and command-line overrides.
    # Only a leaf lookup merges the environment. Otherwise query the build table,
    # adding an unrelated setting just for this query so an absent target is valid.
    key = "build.target" if "CARGO_BUILD_TARGET" in os.environ else "build"
    command = ["cargo", "-Z", "unstable-options", "--config", "build.jobs=1",
               *config, "config", "get", key, "--format=json"]
    try:
        output = subprocess.check_output(command, cwd=top, stderr=subprocess.DEVNULL)
        settings = json.loads(output)["build"]
    except (OSError, subprocess.CalledProcessError, ValueError, TypeError, KeyError):
        return False
    if not isinstance(settings, dict):
        return False
    if "target" not in settings:
        return key == "build" and "jobs" in settings
    return settings["target"] in (LINUX, [LINUX])


def archive_name(args):
    """Use a platform record only for one matching target."""
    shared = "often.profdata.xz"
    if sys.platform not in ("win32", "linux"):
        return shared
    targets = []
    config = []
    for pos, arg in enumerate(args):
        if arg == "--target" and pos + 1 < len(args):
            targets.append(args[pos + 1])
        elif arg.startswith("--target="):
            targets.append(arg.split("=", 1)[1])
        elif arg == "--config" and pos + 1 < len(args):
            config.append("--config=" + args[pos + 1])
        elif arg.startswith("--config="):
            config.append(arg)
    if sys.platform == "win32":
        if not targets and os.environ.get("CARGO_BUILD_TARGET"):
            targets.append(os.environ["CARGO_BUILD_TARGET"])
        return "windows.profdata.xz" if (targets or compiler_hosts()) == ["x86_64-pc-windows-msvc"] else shared

    matching = targets == [LINUX] if targets else linux_default(config)
    if matching and compiler_hosts() == [LINUX]:
        return "linux.profdata.xz"
    return shared


def build():
    target = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", top / "target")).resolve()
    place = target / "profile"
    place.mkdir(parents=True, exist_ok=True)
    wrapper = place / ("wrapper.exe" if os.name == "nt" else "wrapper")
    subprocess.run(["rustc", "--edition", "2024", "-O", "-o", wrapper, here / "wrapper.rs"], cwd=top, check=True)
    environment = dict(os.environ, RUSTC_WRAPPER=str(wrapper))
    if "PROFILE_RECORD" not in environment:
        record = place / "often.profdata"
        archive = here / archive_name(sys.argv[1:])
        print(f"Using {archive.name}", flush=True)
        record.write_bytes(lzma.decompress(archive.read_bytes()))
        environment["PROFILE_USE"] = str(record)
    code = subprocess.run(["cargo", "build", *sys.argv[1:]], cwd=top, env=environment).returncode
    if code or "PROFILE_USE" not in environment:
        sys.exit(code)

    # A record that fits nothing is no error for the compiler, and its gain would be lost unseen. The names of functions
    # in the record must be those in the parts of this build.
    names = set(re.findall(rb"_R[A-Za-z0-9_]{8,}", record.read_bytes()))
    for part in ("j8executor", "j8framework", "script", "layout", "style"):
        # The newest one, as the folder may hold those of earlier builds.
        found = max(target.glob(f"**/lib{part}-*.rlib"), key=lambda f: f.stat().st_mtime, default=None)
        own = re.compile(rb"_RN[A-Za-z]*?s?[A-Za-z0-9]*?_?Cs[A-Za-z0-9]+_%d%s(?![a-z_])" % (len(part), part.encode()))
        wanted = [name for name in names if own.match(name)]
        built = found.read_bytes() if found else b""
        fits = sum(name in built for name in wanted)
        print(f"record: {fits} of {len(wanted)} functions of {part} are in this build")
        if not wanted or fits * 2 < len(wanted):
            sys.exit("The record does not fit this build: see packaging/profile/README.md, or build without it.")


if __name__ == "__main__":
    build()
