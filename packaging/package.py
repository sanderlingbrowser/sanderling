"""Makes the Windows zip, the setup program and the package for updates from a finished build with
the profile `preview`.

    python packaging/package.py VERSION

Needs cargo-about, and LLVM for llvm-readobj. Writes to target/package.
"""

import glob
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "target" / "package"
UPDATER = ROOT / "target" / "updater"
REPOSITORY = "https://github.com/sanderlingbrowser/sanderling"
TARGET = "x86_64-pc-windows-msvc"

# What the README says about the zip, and what it says once it is installed.
ZIP_ONLY = """This copy does not update itself either. The one from the setup program does.

To start it, unpack the whole folder and open sanderling.exe. Windows may say
that it does not recognise the program, because it is not signed. Compare the
SHA-256 of the zip with the one on the download page before you continue.
"""
INSTALLED = """It updates itself. A right click on the address bar shows the version, and lets
you turn that off.
"""

# Parts of SpiderMonkey's source that are only used to build or test it.
NOT_SHIPPED = {"python", "build", "testing", "tools", "tests", "test"}


def run(*command):
    return subprocess.run(
        command, cwd=ROOT, check=True, stdout=subprocess.PIPE, encoding="utf-8"
    ).stdout


def imports(binary):
    """The DLLs a program or DLL loads, in lower case."""
    readobj = shutil.which("llvm-readobj") or r"C:\Program Files\LLVM\bin\llvm-readobj.exe"
    output = run(readobj, "--coff-imports", str(binary))
    return {name.lower() for name in re.findall(r"^\s*Name: (\S+\.dll)\s*$", output, re.M | re.I)}


def runtime_dlls(program):
    """Microsoft's C++ runtime files that the program needs and Windows does not come with."""
    pattern = r"C:\Program Files*\Microsoft Visual Studio\2022\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\*.dll"
    # Sorted, so that the newest version wins.
    available = {Path(path).name.lower(): Path(path) for path in sorted(glob.glob(pattern))}
    system = Path(os.environ["SystemRoot"], "System32")
    found, waiting = {}, [program]
    while waiting:
        for name in imports(waiting.pop()):
            if name in available and name not in found:
                found[name] = available[name]
                waiting.append(available[name])
            elif name not in available and not name.startswith(("api-ms-", "ext-ms-")):
                if not (system / name).exists():
                    sys.exit(f"{name} is needed but is not part of Windows")
    return list(found.values())


def native_licenses(target=TARGET):
    """License files inside the packages for C and C++ code, which cargo-about does not look for."""
    metadata = json.loads(
        run("cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target)
    )
    used = {node["id"] for node in metadata["resolve"]["nodes"]}
    sections = []
    for package in sorted(metadata["packages"], key=lambda package: package["name"]):
        if package["id"] not in used or not package.get("links"):
            continue
        folder = Path(package["manifest_path"]).parent
        for path in sorted(folder.rglob("*")):
            inside = path.relative_to(folder)
            if (
                path.is_file()
                and re.match(r"(licen[cs]e|copying|notice)\b", path.name, re.I)
                and len(inside.parts) > 1
                and not NOT_SHIPPED.intersection(inside.parts)
            ):
                text = path.read_text(encoding="utf-8", errors="replace").strip()
                title = f"{package['name']} {package['version']}: {inside.as_posix()}"
                sections.append(f"{'=' * 80}\n{title}\n\n{text}\n")
    has_spidermonkey = any(
        package["id"] in used and package["name"] == "mozjs_sys" for package in metadata["packages"]
    )
    if has_spidermonkey and not any(
        section.split("\n")[1].startswith("mozjs_sys ") for section in sections
    ):
        sys.exit("found no licenses for SpiderMonkey, so its layout must have changed")
    return "\n".join(sections)


def is_a_version(version):
    """Whether updates can tell which of two is newer."""
    return re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?", version)


def source_note(version, archive=None):
    """What SOURCE.txt says, for all systems. `archive` is the file with the source, if there is one."""
    if version.startswith("0.0.0"):
        # A build for trying things, which has no page of its own.
        place = f"{REPOSITORY}\ncommit {run('git', 'rev-parse', '--short', 'HEAD').strip()}"
    else:
        place = f"{REPOSITORY}/tree/v{version}"
    also = f"It is also in {archive}, next to the download of this program.\n\n" if archive else ""
    return (
        f"The source code of this version is at\n{place}\n\n{also}"
        "The files in its engine folder, and the other files this program is\n"
        "built from that THIRD-PARTY-LICENSES.txt lists under the Mozilla Public License 2.0,\n"
        "are available to you under that license: https://mozilla.org/MPL/2.0/\n"
    )


def build_updater(*arguments, **environment):
    """Builds in a folder of its own, so that the browser is not built again."""
    subprocess.run(
        ("cargo", "build", "--profile", "preview", "--locked", "--target-dir", UPDATER, *arguments),
        cwd=ROOT,
        check=True,
        env={**os.environ, **environment},
    )


def check_stands_alone(program):
    if missing := runtime_dlls(program):
        names = ", ".join(path.name for path in missing)
        sys.exit(f"{program.name} needs {names}, which Windows does not come with")


def updates(version, folder, name):
    """Makes the setup program and the package for updates from the files of the zip."""
    built = UPDATER / "preview"
    build_updater("-p", "sanderling-updater", "-p", "sanderling-release")
    files = OUT / "installed"
    shutil.copytree(folder, files)
    shutil.copy2(built / "sanderling-launcher.exe", files / "launcher.exe")
    shutil.copy2(built / "sanderling-uninstall.exe", files / "uninstall.exe")
    readme = files / "README.txt"
    text = readme.read_text(encoding="utf-8")
    text = text.replace(ZIP_ONLY, INSTALLED)
    if INSTALLED not in text:
        sys.exit("README.txt no longer has the sentences about the zip")
    readme.write_text(text, encoding="utf-8")
    package = OUT / f"{name}.tar.zst"
    run(str(built / "sanderling-release.exe"), "pack", str(files), str(package))
    build_updater(
        "-p", "sanderling-updater", "--bin", "sanderling-setup",
        SANDERLING_PACKAGE=str(package),
        SANDERLING_PACKAGE_VERSION=version,
    )
    setup = OUT / f"{name}-setup.exe"
    shutil.copy2(built / "sanderling-setup.exe", setup)
    for program in ("launcher", "uninstall", "setup"):
        check_stands_alone(built / f"sanderling-{program}.exe")
    # For signing the announcement of the release.
    shutil.copy2(built / "sanderling-release.exe", OUT / "sanderling-release.exe")
    return setup, package


def main(version):
    if not is_a_version(version):
        sys.exit(f"{version} is not a version like 0.1.0-preview.1")
    name = f"sanderling-{version}-windows-x64"
    folder = OUT / name
    shutil.rmtree(OUT, ignore_errors=True)
    folder.mkdir(parents=True)

    program = folder / "sanderling.exe"
    shutil.copy2(ROOT / "target" / "preview" / "sanderling.exe", program)
    if b"SANDERLING_TEST_UPDATES" in program.read_bytes():
        sys.exit("this build takes updates from anywhere, for tests only")
    check_stands_alone(program)

    readme = (ROOT / "packaging" / "README.txt").read_text(encoding="utf-8")
    (folder / "README.txt").write_text(readme.replace("VERSION", version, 1), encoding="utf-8")
    shutil.copy2(ROOT / "LICENSE", folder / "LICENSE.txt")
    # With the credit for their authors.
    shutil.copytree(ROOT / "lists", folder / "lists")
    (folder / "extensions").mkdir()
    shutil.copy2(ROOT / "packaging" / "extensions.txt", folder / "extensions" / "README.txt")
    licenses = run("cargo", "about", "generate", "--fail", "-c", "packaging/about.toml", "packaging/about.hbs")
    (folder / "THIRD-PARTY-LICENSES.txt").write_text(
        f"The filter lists are not part of the program. See lists/README.txt for theirs.\n\n"
        f"{licenses}\n{native_licenses()}",
        encoding="utf-8",
    )
    (folder / "SOURCE.txt").write_text(
        source_note(version, f"{name}-source.zip"), encoding="utf-8"
    )

    archive = OUT / f"{name}.zip"
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as output:
        for path in sorted(path for path in folder.rglob("*") if path.is_file()):
            output.write(path, f"{name}/{path.relative_to(folder).as_posix()}")
    setup, package = updates(version, folder, name)
    source_archive = OUT / f"{name}-source.zip"
    run("git", "archive", "--format=zip", f"--prefix={name}-source/", "-o", str(source_archive), "HEAD")
    sums = "".join(
        f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n"
        for path in (archive, setup, package, source_archive)
    )
    (OUT / "SHA256SUMS.txt").write_text(sums, encoding="utf-8")
    print(sums, end="")
    print("\n".join(f"{path.stat().st_size:>12,}  {path.name}" for path in sorted(folder.iterdir()) if path.is_file()))


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
