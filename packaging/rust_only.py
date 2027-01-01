"""Says which packages bring C, C++ or assembly files into Sanderling, for each system.

    python packaging/rust_only.py

It fails if there are any that nobody has explained below. Packages that build other languages do
so with one of a few helpers, and those that ship finished machine code have files that end in a
few ways, so both are looked for. Libraries that belong to the operating system do not count.
"""

import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SYSTEMS = {
    "Windows": "x86_64-pc-windows-msvc",
    "Windows on ARM": "aarch64-pc-windows-msvc",
    "macOS": "aarch64-apple-darwin",
    "macOS on Intel": "x86_64-apple-darwin",
    "Linux": "x86_64-unknown-linux-gnu",
    "Linux on ARM": "aarch64-unknown-linux-gnu",
}
HELPERS = {"cc", "cmake", "nasm-rs", "cxx-build", "autotools", "meson"}
SOURCES = {".c", ".cc", ".cpp", ".cxx", ".m", ".mm", ".s", ".asm"}
MACHINE_CODE = {".a", ".lib", ".o", ".obj", ".dll", ".so", ".dylib"}

# Why a package is no reason to worry although it looks like one.
EXPLAINED = {
    "objc-sys": "compiles its one file only for a feature that is off",
    "windows_aarch64_msvc": "only the names of functions in Windows' own libraries",
    "windows_x86_64_msvc": "only the names of functions in Windows' own libraries",
}


def cargo(*command):
    return subprocess.run(
        ("cargo", *command), cwd=ROOT, check=True, stdout=subprocess.PIPE, encoding="utf-8"
    ).stdout


def packages(target):
    """Everything that is built for a system, also what only runs while building.

    `cargo metadata` knows the folders, but it also lists packages for features that are off."""
    tree = cargo(
        "tree", "--locked", "--package", "sanderling", "--target", target,
        "--edges", "normal,build", "--prefix", "none", "--format", "{p}",
    )
    built = {tuple(line.split()[:2]) for line in tree.splitlines() if line}
    data = json.loads(cargo("metadata", "--format-version", "1", "--locked"))
    return [p for p in data["packages"] if (p["name"], f"v{p['version']}") in built]


def reasons(package):
    found = []
    folder = Path(package["manifest_path"]).parent
    needs = {entry["name"] for entry in package["dependencies"] if entry["kind"] == "build"}
    if helpers := needs & HELPERS:
        count = sum(path.suffix.lower() in SOURCES for path in folder.rglob("*"))
        found.append(f"builds with {', '.join(sorted(helpers))} ({count} source files)")
    if package["source"]:
        code = {
            path.name
            for path in folder.rglob("*")
            if path.suffix.lower() in MACHINE_CODE
            and path.name != "COPYING.LIB"
            and not any(part.startswith("test") for part in path.relative_to(folder).parts)
        }
        if code:
            found.append(f"ships {', '.join(sorted(code)[:3])}")
    return found


def main():
    is_clean = True
    for system, target in SYSTEMS.items():
        print(system)
        for package in sorted(packages(target), key=lambda package: package["name"]):
            for reason in reasons(package):
                why = EXPLAINED.get(package["name"])
                is_clean &= why is not None
                line = f"  {package['name']} {package['version']} {reason}"
                print(f"{line}: {why}" if why else line)
    if not is_clean:
        sys.exit("These parts are not Rust.")
    print("Nothing but Rust.")


if __name__ == "__main__":
    main()
