"""Makes the Windows zip, the setup program and the package for updates from a finished build with
the profile `preview`.

    python packaging/package.py VERSION [TARGET]
    python packaging/package.py parts [TARGET]

Needs cargo-about, and LLVM for llvm-readobj. Writes to target/package. The programs are signed if
signing.py was run before. `parts` makes only what does not need the browser, into target/parts: the
licenses, the launcher and what removes the installation, and the program that packs. They take the
longest here, so that can be done while the browser is built. TARGET is one of TARGETS below, for x64 if there is none. That for ARM is
built on x64 too, with `--target`.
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

import signing

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "target" / "package"
UPDATER = ROOT / "target" / "updater"
PARTS = ROOT / "target" / "parts"
REPOSITORY = "https://github.com/sanderlingbrowser/sanderling"
# What the files are called, and Microsoft's name for the processor.
TARGETS = {"x86_64-pc-windows-msvc": ("windows-x64", "x64"), "aarch64-pc-windows-msvc": ("windows-arm64", "arm64")}
TARGET = "x86_64-pc-windows-msvc"

# What the README says about the zip, and what it says once it is installed.
ZIP_ONLY = """This copy does not update itself either. The one from the setup program does.

To start it, unpack the whole folder and open sanderling.exe. Windows may say
that it does not recognise the program, because it is not signed. Compare the
SHA-256 of the zip with the one on the download page before you continue.
"""
# Signed programs are asked about too, until enough people have them.
NOT_SIGNED, SIGNED = "because it is not signed.", "because it is new."
NEEDS = "It needs 64-bit Windows 10 or 11 and a graphics driver with OpenGL."
NEEDS_ON_ARM = "It needs Windows 11 on an ARM processor and a graphics driver with OpenGL."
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


def runtime_dlls(program, processor):
    """Microsoft's C++ runtime files that the program needs and Windows does not come with."""
    pattern = rf"C:\Program Files*\Microsoft Visual Studio\2022\*\VC\Redist\MSVC\*\{processor}\Microsoft.VC*.CRT\*.dll"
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


def native_licenses(target):
    """What cargo-about does not look for: license files in the packages for C and C++ code, notices, and
    the license of our data."""
    metadata = json.loads(
        run("cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target)
    )
    used = {node["id"] for node in metadata["resolve"]["nodes"]}
    sections = []
    for package in sorted(metadata["packages"], key=lambda package: package["name"]):
        if package["id"] not in used:
            continue
        folder = Path(package["manifest_path"]).parent
        # Such as the terms of Google's VP8 decoder, which the packages for VP8 are made after.
        for path in sorted(folder.glob("NOTICE*")):
            text = path.read_text(encoding="utf-8", errors="replace").strip()
            title = f"{package['name']} {package['version']}: {path.name}"
            sections.append(f"{'=' * 80}\n{title}\n\n{text}\n")
        # The fonts, colours and character tables for PDF files that come without their own.
        if package["name"].startswith("hayro-"):
            for path in sorted(folder.glob("assets/*LICENSE*")):
                text = path.read_text(encoding="utf-8", errors="replace").strip()
                title = f"{package['name']} {package['version']}: {path.name}"
                sections.append(f"{'=' * 80}\n{title}\n\n{text}\n")
        if not package.get("links"):
            continue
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
    # The names of days, months, units and so on in other languages are data, not a package.
    cldr = (ROOT / "js/crates/j8builtins/src/intl/cldr.LICENSE").read_text(encoding="utf-8").strip()
    sections.append(f"{'=' * 80}\nUnicode Common Locale Data Repository (CLDR)\n\n{cldr}\n")
    gabarito = (ROOT / "src/whats_new/gabarito.LICENSE").read_text(encoding="utf-8").strip()
    sections.append(f"{'=' * 80}\nGabarito, the font of the page with what is new\n\n{gabarito}\n")
    for font, name in (("literata", "Literata"), ("atkinson", "Atkinson Hyperlegible")):
        terms = (ROOT / f"src/reader/fonts/{font}.LICENSE").read_text(encoding="utf-8").strip()
        sections.append(f"{'=' * 80}\n{name}, a font of the reader\n\n{terms}\n")
    words = (ROOT / "src/spelling/LICENSE.txt").read_text(encoding="utf-8").strip()
    sections.append(f"{'=' * 80}\nSCOWL, the words of the spelling checker\n\n{words}\n")
    return "\n".join(sections)


def about_signature(text):
    return text.replace(NOT_SIGNED, SIGNED) if signing.is_on() else text


def is_a_version(version):
    """Whether updates can tell which of two is newer."""
    return re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?", version)


def check_release(program, version):
    """The program says which version it is when it is counted, see src/usage.rs. Test builds are not."""
    if not version.startswith("0.0.0") and version.encode() not in program.read_bytes():
        sys.exit(f"build {program.name} with SANDERLING_RELEASE={version} in the environment")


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


def check_stands_alone(program, processor):
    if missing := runtime_dlls(program, processor):
        names = ", ".join(path.name for path in missing)
        sys.exit(f"{program.name} needs {names}, which Windows does not come with")


def parts(target=None):
    target = target or TARGET
    shutil.rmtree(PARTS, ignore_errors=True)
    PARTS.mkdir(parents=True)
    # The program that packs and signs runs here, the others where they are installed.
    build_updater("-p", "sanderling-updater", "--target", target)
    build_updater("-p", "sanderling-release")
    for program in ("launcher", "uninstall"):
        shutil.copy2(UPDATER / target / "preview" / f"sanderling-{program}.exe", PARTS)
    shutil.copy2(UPDATER / "preview" / "sanderling-release.exe", PARTS)
    licenses = run("cargo", "about", "generate", "--fail", "--target", target, "-c", "packaging/about.toml", "packaging/about.hbs")
    (PARTS / "THIRD-PARTY-LICENSES.txt").write_text(
        f"The filter lists are not part of the program. See lists/README.txt for theirs.\n\n"
        f"{licenses}\n{native_licenses(target)}",
        encoding="utf-8",
    )


def updates(version, folder, name, target):
    """Makes the setup program and the package for updates from the files of the zip."""
    files = OUT / "installed"
    shutil.copytree(folder, files)
    shutil.copy2(PARTS / "sanderling-launcher.exe", files / "launcher.exe")
    shutil.copy2(PARTS / "sanderling-uninstall.exe", files / "uninstall.exe")
    readme = files / "README.txt"
    text = readme.read_text(encoding="utf-8")
    text = text.replace(about_signature(ZIP_ONLY), INSTALLED)
    if INSTALLED not in text:
        sys.exit("README.txt no longer has the sentences about the zip")
    readme.write_text(text, encoding="utf-8")
    # Before their checksums are taken: a signature changes the file.
    signing.sign(files / "launcher.exe", files / "uninstall.exe")
    package = OUT / f"{name}.tar.zst"
    run(str(PARTS / "sanderling-release.exe"), "pack", str(files), str(package))
    build_updater(
        "-p", "sanderling-updater", "--bin", "sanderling-setup", "--target", target,
        SANDERLING_PACKAGE=str(package),
        SANDERLING_PACKAGE_VERSION=version,
    )
    setup = OUT / f"{name}-setup.exe"
    shutil.copy2(UPDATER / target / "preview" / "sanderling-setup.exe", setup)
    signing.sign(setup)
    for program in (files / "launcher.exe", files / "uninstall.exe", setup):
        check_stands_alone(program, TARGETS[target][1])
    # For signing the announcement of the release.
    shutil.copy2(PARTS / "sanderling-release.exe", OUT / "sanderling-release.exe")
    return setup, package


def main(version, target=None):
    if not is_a_version(version):
        sys.exit(f"{version} is not a version like 0.1.0-preview.1")
    # Cargo puts what was built with `--target` into a folder of its own.
    built = ROOT / "target" / (target or "") / "preview"
    target = target or TARGET
    system, processor = TARGETS[target]
    name = f"sanderling-{version}-{system}"
    folder = OUT / name
    if not PARTS.exists():
        parts(target)
    shutil.rmtree(OUT, ignore_errors=True)
    folder.mkdir(parents=True)

    program = folder / "sanderling.exe"
    shutil.copy2(built / "sanderling.exe", program)
    if b"SANDERLING_TEST_UPDATES" in program.read_bytes():
        sys.exit("this build takes updates from anywhere, for tests only")
    check_stands_alone(program, processor)
    check_release(program, version)
    signing.sign(program)

    readme = (ROOT / "packaging" / "README.txt").read_text(encoding="utf-8")
    readme = about_signature(readme.replace("VERSION", version, 1))
    if system == "windows-arm64":
        readme = readme.replace(NEEDS, NEEDS_ON_ARM)
        if NEEDS_ON_ARM not in readme:
            sys.exit("README.txt no longer says what the program needs")
    (folder / "README.txt").write_text(readme, encoding="utf-8")
    shutil.copy2(ROOT / "LICENSE", folder / "LICENSE.txt")
    # With the credit for their authors.
    shutil.copytree(ROOT / "lists", folder / "lists")
    (folder / "extensions").mkdir()
    shutil.copy2(ROOT / "packaging" / "extensions.txt", folder / "extensions" / "README.txt")
    shutil.copy2(PARTS / "THIRD-PARTY-LICENSES.txt", folder)
    (folder / "SOURCE.txt").write_text(
        source_note(version, f"{name}-source.zip"), encoding="utf-8"
    )

    archive = OUT / f"{name}.zip"
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as output:
        for path in sorted(path for path in folder.rglob("*") if path.is_file()):
            output.write(path, f"{name}/{path.relative_to(folder).as_posix()}")
    setup, package = updates(version, folder, name, target)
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
    if len(sys.argv) not in (2, 3) or sys.argv[2:] and sys.argv[2] not in TARGETS:
        sys.exit(__doc__)
    if sys.argv[1] == "parts":
        parts(*sys.argv[2:])
    else:
        main(*sys.argv[1:])
