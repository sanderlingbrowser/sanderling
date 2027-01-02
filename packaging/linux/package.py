"""Makes the Linux packages from a finished build with the profile `preview`: an archive for
every distribution, an AppImage, a .deb and an .rpm.

    python3 packaging/linux/package.py VERSION [x64|arm64]

Native x64 packaging generates lists/compiled-v1.bin with the staged browser and seals its
digest into that copy before creating the archive and installers. Generation errors stop the
package build. Installed browsers use the original rules whenever the image or seal is missing,
the index fails an integrity check, or a user's newer lists take precedence.

Build and run this on the oldest distribution to support, which is Ubuntu 22.04, because a
program does not start with an older glibc than the one it was linked with. Needs cargo-about,
readelf, dpkg-deb, rpmbuild and mksquashfs. Writes to package/linux in the target folder.

For a version that people download, build with it in the environment, so that it counts its users:

    SANDERLING_RELEASE=VERSION python3 packaging/profile/build.py --profile preview --locked --bin sanderling

For computers with ARM64, on the same x64 computer (needs gcc-aarch64-linux-gnu, and Rust's target of that name):

    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
    ... packaging/profile/build.py --target aarch64-unknown-linux-gnu --profile preview --locked --bin sanderling
    python3 packaging/linux/package.py VERSION arm64

That does not write the source again, which is the same.
"""

import hashlib
import os
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE.parent))

from package import check_release, native_licenses, run, source_note  # noqa: E402
from filter_image import install as install_filter_image  # noqa: E402

BUILT = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))

# What the two kinds of processors are called. `runtime` is what the AppImage starts with, see below.
PROCESSORS = {
    "x64": {
        "target": "x86_64-unknown-linux-gnu",
        "program": BUILT / "preview" / "sanderling",
        "machine": "Advanced Micro Devices X86-64",
        "loader": "ld-linux-x86-64.so.2",
        "deb": "amd64",
        "rpm": "x86_64",
        "runtime": "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d",
        "needs": "a 64-bit Intel or AMD processor",
    },
    "arm64": {
        "target": "aarch64-unknown-linux-gnu",
        "program": BUILT / "aarch64-unknown-linux-gnu" / "preview" / "sanderling",
        "machine": "AArch64",
        "loader": "ld-linux-aarch64.so.1",
        "deb": "arm64",
        "rpm": "aarch64",
        "runtime": "00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444",
        "needs": "a 64-bit ARM processor",
    },
}
KIND = sys.argv[2] if len(sys.argv) > 2 else "x64"
if KIND not in PROCESSORS:
    sys.exit(__doc__)
PROCESSOR = PROCESSORS[KIND]
OUT = BUILT / "package" / ("linux" if KIND == "x64" else "linux-arm64")
TARGET = PROCESSOR["target"]
PROGRAM = PROCESSOR["program"]
OLDEST_GLIBC = (2, 35)
OLDEST_CXX = (3, 4, 30)

# What an AppImage starts with: a program that mounts the rest of the file. It needs no library of
# the system, only `fusermount` or `fusermount3`. See appimage-runtime.txt for what is in it.
APPIMAGE_RUNTIME = "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-" + PROCESSOR["rpm"]
APPIMAGE_RUNTIME_SHA256 = PROCESSOR["runtime"]

SUMMARY = "Web browser on the Servo engine (preview)"
DESCRIPTION = """\
Sanderling is a web browser written in Rust. It blocks ads and trackers.
This is a preview whose security nobody else has reviewed, so do not use it for
banking, passwords or anything private."""
WEBSITE = "https://sanderlingbrowser.com"
MAINTAINER = "Sanderling <social@sanderlingbrowser.com>"

# What the program links to, and the packages that have it. A library that is not in here stops
# the script, so that no package forgets one.
LIBRARIES = {
    PROCESSOR["loader"]: "libc6",
    "libc.so.6": "libc6",
    "libm.so.6": "libc6",
    "libdl.so.2": "libc6",
    "libpthread.so.0": "libc6",
    "libgcc_s.so.1": "libgcc-s1",
    "libstdc++.so.6": "libstdc++6",
}
# What it opens while it runs. Not seen by any tool.
DEB_OPENED = [
    "libegl1", "libgl1", "libwayland-client0", "libwayland-egl1", "libwayland-cursor0",
    "libx11-6", "libx11-xcb1", "libxcursor1", "libxi6", "libxkbcommon0", "libxkbcommon-x11-0",
    "ca-certificates", "xdg-utils",
    # Which fonts stand for the general families. Without it, any is taken.
    "fontconfig-config",
]
RPM_OPENED = [
    "libEGL.so.1", "libGL.so.1", "libwayland-client.so.0", "libwayland-egl.so.1",
    "libwayland-cursor.so.0", "libX11.so.6", "libX11-xcb.so.1", "libXcursor.so.1", "libXi.so.6",
    "libxkbcommon.so.0", "libxkbcommon-x11.so.0",
]
# Video. The browser starts without it, but Ubuntu 26.04 leaves it out when it is only recommended.
# Every release has one of the numbers, and `ffmpeg` is for later ones.
DEB_VIDEO = " | ".join(
    [
        name.format(version) for version in (63, 62, 61, 60, 59, 58)
        for name in ("libavcodec{}", "libavcodec-extra{}")
    ]
    + ["ffmpeg"]
)
# Without these there is no WebGL, sound, choosing of files or, under Wayland, sharing of a screen
# (PipeWire), and everything else works.
DEB_RECOMMENDED = [
    "mesa-vulkan-drivers", "xdg-desktop-portal", "libpulse0", "libasound2t64 | libasound2",
    "libpipewire-0.3-0t64 | libpipewire-0.3-0",
]
RPM_RECOMMENDED = [
    "xdg-desktop-portal", "libvulkan.so.1()(64bit)", "mesa-vulkan-drivers", "libpulse.so.0()(64bit)",
    "libasound.so.2()(64bit)", "libpipewire-0.3.so.0()(64bit)",
    "(libavcodec-free or ffmpeg-libs or libavcodec63 or libavcodec62 or libavcodec61)",
]


def linked(program):
    """The libraries that the program links to. Fails if it needs newer ones than promised."""
    if PROCESSOR["machine"] not in run("readelf", "--file-header", "--wide", str(program)):
        sys.exit(f"{program} is not for {KIND}")
    names = re.findall(r"\(NEEDED\).*\[(.+)\]", run("readelf", "--dynamic", "--wide", str(program)))
    unknown = set(names) - set(LIBRARIES)
    if unknown:
        sys.exit(f"the program links to {', '.join(sorted(unknown))}, which no package asks for")
    versions = run("readelf", "--version-info", "--wide", str(program))
    for prefix, oldest in ("GLIBC", OLDEST_GLIBC), ("GLIBCXX", OLDEST_CXX):
        found = [tuple(map(int, number.split("."))) for number in re.findall(rf"\b{prefix}_([\d.]+)", versions)]
        if found and max(found) > oldest:
            newest = ".".join(map(str, max(found)))
            sys.exit(f"the program needs {prefix} {newest}, so build it on an older distribution")
    return names


def icons(folder):
    """Takes the pictures out of the icon for Windows, so that there is one source."""
    data = (HERE.parent / "sanderling.ico").read_bytes()
    count = struct.unpack_from("<3H", data)[2]
    for index in range(count):
        width, _, _, _, _, _, size, offset = struct.unpack_from("<4B2H2I", data, 6 + 16 * index)
        width = width or 256
        path = folder / f"{width}x{width}" / "apps" / "sanderling.png"
        path.parent.mkdir(parents=True)
        path.write_bytes(data[offset : offset + size])
    path = folder / "scalable" / "apps" / "sanderling.svg"
    path.parent.mkdir(parents=True)
    shutil.copyfile(HERE.parent / "icon.svg", path)


def write(path, text, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    path.chmod(mode)


def program_folder(folder, version):
    """What every package has: the program and the files next to it."""
    folder.mkdir(parents=True)
    shutil.copyfile(PROGRAM, folder / "sanderling")
    (folder / "sanderling").chmod(0o755)
    shutil.copytree(ROOT / "lists", folder / "lists", copy_function=shutil.copyfile)
    if KIND == "x64":
        install_filter_image(folder)
    write(folder / "extensions" / "README.txt", (HERE.parent / "extensions.txt").read_text(encoding="utf-8"))
    readme = (HERE / "README.txt").read_text(encoding="utf-8")
    write(folder / "README.txt", readme.replace("VERSION", version, 1).replace("PROCESSOR", PROCESSOR["needs"], 1))
    write(folder / "LICENSE.txt", (ROOT / "LICENSE").read_text(encoding="utf-8"))
    licenses = run(
        "cargo", "about", "generate", "--fail", "--target", TARGET,
        "-c", "packaging/about.toml", "packaging/about.hbs",
    )
    write(
        folder / "THIRD-PARTY-LICENSES.txt",
        "The filter lists are not part of the program. See lists/README.txt for theirs.\n\n"
        f"{licenses}\n{native_licenses(TARGET)}\n{'=' * 80}\n"
        "The languages that fonts can write are from Fontconfig:\n\n"
        f"{(ROOT / 'installed-fonts' / 'LICENSE-fontconfig').read_text(encoding='utf-8')}\n{'=' * 80}\n"
        "Portions of this software are copyright © 1996-2023 The FreeType Project (https://www.freetype.org).\n"
        "All rights reserved. The way that glyphs are drawn is from there:\n\n"
        f"{(ROOT / 'engine' / 'font-glyphs' / 'LICENSE-FreeType').read_text(encoding='utf-8')}",
    )
    write(folder / "SOURCE.txt", source_note(version, f"sanderling-{version}-source.tar.gz"))


def make_archive(files, name):
    folder = OUT / name
    shutil.copytree(files, folder)
    icons(folder / "share" / "icons" / "hicolor")
    write(
        folder / "share" / "applications" / "sanderling.desktop",
        (HERE / "sanderling.desktop").read_text(encoding="utf-8"),
    )
    shutil.copyfile(HERE / "install.sh", folder / "install.sh")
    (folder / "install.sh").chmod(0o755)
    archive = OUT / f"{name}.tar.xz"

    def without_owner(entry):
        entry.uid = entry.gid = 0
        entry.uname = entry.gname = "root"
        return entry

    with tarfile.open(archive, "w:xz") as output:
        output.add(folder, name, filter=without_owner)
    shutil.rmtree(folder)
    return archive


def appimage_runtime():
    path = BUILT / "appimage-runtime" / APPIMAGE_RUNTIME_SHA256
    if not path.is_file():
        with urllib.request.urlopen(APPIMAGE_RUNTIME, timeout=60) as answer:
            data = answer.read()
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != APPIMAGE_RUNTIME_SHA256:
        path.unlink()
        sys.exit(f"{APPIMAGE_RUNTIME} is not the file that it was")
    return data


def make_appimage(root, version):
    """One file that runs where it is. It uses the libraries of the system, as the others do."""
    folder = OUT / "appimage"
    shutil.copytree(root, folder, symlinks=True)
    shutil.copyfile(
        HERE / "appimage-runtime.txt", folder / "usr" / "share" / "doc" / "sanderling" / "appimage-runtime.txt"
    )
    # The format wants these at the top.
    (folder / "AppRun").symlink_to("usr/lib/sanderling/sanderling")
    entry = (HERE / "sanderling.desktop").read_text(encoding="utf-8")
    write(folder / "sanderling.desktop", f"{entry.rstrip()}\nX-AppImage-Version={version}\n")
    picture = Path("usr/share/icons/hicolor/256x256/apps/sanderling.png")
    (folder / "sanderling.png").symlink_to(picture)
    (folder / ".DirIcon").symlink_to(picture)
    content = OUT / "appimage.squashfs"
    run(
        "mksquashfs", str(folder), str(content), "-root-owned", "-noappend", "-no-xattrs", "-quiet", "-no-progress",
        "-comp", "zstd", "-Xcompression-level", "22", "-b", "128K",
    )
    package = OUT / f"sanderling-{version}-{PROCESSOR['rpm']}.AppImage"
    package.write_bytes(appimage_runtime() + content.read_bytes())
    content.unlink()
    shutil.rmtree(folder)
    return package


def make_root(files):
    """The files where the .deb and the .rpm put them."""
    root = OUT / "root"
    program = root / "usr" / "lib" / "sanderling"
    shutil.copytree(files, program)
    documents = root / "usr" / "share" / "doc" / "sanderling"
    documents.mkdir(parents=True)
    for name in "THIRD-PARTY-LICENSES.txt", "SOURCE.txt":
        (program / name).rename(documents / name)
    (program / "LICENSE.txt").rename(documents / "copyright")
    # About the archive.
    (program / "README.txt").unlink()
    # Nobody but the package manager may write there.
    shutil.rmtree(program / "extensions")
    (root / "usr" / "bin").mkdir(parents=True)
    (root / "usr" / "bin" / "sanderling").symlink_to("../lib/sanderling/sanderling")
    icons(root / "usr" / "share" / "icons" / "hicolor")
    write(
        root / "usr" / "share" / "applications" / "sanderling.desktop",
        (HERE / "sanderling.desktop").read_text(encoding="utf-8"),
    )
    return root


def make_deb(root, version, libraries):
    # A preview is older than the version it is for.
    version = version.replace("-", "~", 1).replace("-", ".")
    folder = OUT / "deb"
    shutil.copytree(root, folder, symlinks=True)
    depends = sorted({LIBRARIES[name] for name in libraries} - {"libc6"})
    glibc = ".".join(map(str, OLDEST_GLIBC))
    size = sum(path.stat().st_size for path in folder.rglob("*") if path.is_file() and not path.is_symlink())
    description = DESCRIPTION.replace("\n", "\n ")
    # Desktops notice new entries and icons by the triggers of other packages.
    write(
        folder / "DEBIAN" / "control",
        f"Package: sanderling\nVersion: {version}\nArchitecture: {PROCESSOR['deb']}\nSection: web\n"
        f"Priority: optional\nMaintainer: {MAINTAINER}\nHomepage: {WEBSITE}\n"
        f"Installed-Size: {size // 1024}\n"
        f"Depends: {', '.join([f'libc6 (>= {glibc})', *depends, *DEB_OPENED, DEB_VIDEO])}\n"
        f"Recommends: {', '.join(DEB_RECOMMENDED)}\n"
        f"Provides: www-browser\nDescription: {SUMMARY}\n {description}\n",
    )
    write(
        folder / "DEBIAN" / "postinst",
        "#!/bin/sh\nset -e\n"
        'if [ "$1" = configure ]; then\n'
        "    update-alternatives --install /usr/bin/x-www-browser x-www-browser /usr/bin/sanderling 40\n"
        "fi\n",
        0o755,
    )
    write(
        folder / "DEBIAN" / "prerm",
        "#!/bin/sh\nset -e\n"
        'if [ "$1" = remove ] || [ "$1" = deconfigure ]; then\n'
        "    update-alternatives --remove x-www-browser /usr/bin/sanderling\n"
        "fi\n",
        0o755,
    )
    package = OUT / f"sanderling_{version.replace('~', '-')}_{PROCESSOR['deb']}.deb"
    # Debian 11 and others cannot read zstd, which is what Ubuntu would use.
    run("dpkg-deb", "--root-owner-group", "-Zxz", "--build", str(folder), str(package))
    shutil.rmtree(folder)
    return package


def make_rpm(root, version):
    name = version.replace("-", "~", 1).replace("-", ".")
    requires = "".join(f"Requires: {library}()(64bit)\n" for library in RPM_OPENED)
    recommends = "".join(f"Recommends: {package}\n" for package in RPM_RECOMMENDED)
    spec = OUT / "sanderling.spec"
    write(
        spec,
        f"Name: sanderling\nVersion: {name}\nRelease: 1\nSummary: {SUMMARY}\n"
        "License: MIT AND MPL-2.0 AND BSD-3-Clause AND Apache-2.0\n"
        f"URL: {WEBSITE}\nProvides: webclient\n"
        f"{requires}Requires: ca-certificates\nRequires: xdg-utils\nRequires: fontconfig\n{recommends}"
        # The program is stripped already, and has no parts for debugging.
        "%global debug_package %{nil}\n%global __strip /bin/true\n%global _build_id_links none\n"
        "%global _binary_payload w19T8.zstdio\n"
        f"%description\n{DESCRIPTION}\n%install\ncp -a {root}/. %{{buildroot}}/\n"
        "%files\n%defattr(-,root,root,-)\n/usr/bin/sanderling\n/usr/lib/sanderling\n"
        "%doc /usr/share/doc/sanderling\n/usr/share/applications/sanderling.desktop\n"
        "/usr/share/icons/hicolor/*/apps/sanderling.*\n",
    )
    top = OUT / "rpm"
    run("rpmbuild", "-bb", "--define", f"_topdir {top}", "--target", PROCESSOR["rpm"], str(spec))
    built = next(top.rglob("*.rpm"))
    package = OUT / f"sanderling-{version}.{PROCESSOR['rpm']}.rpm"
    shutil.move(built, package)
    shutil.rmtree(top)
    spec.unlink()
    return package


def main(version):
    shutil.rmtree(OUT, ignore_errors=True)
    OUT.mkdir(parents=True)
    check_release(PROGRAM, version)
    libraries = linked(PROGRAM)
    files = OUT / "files"
    program_folder(files, version)
    root = make_root(files)
    packages = [
        make_archive(files, f"sanderling-{version}-linux-{KIND}"),
        make_appimage(root, version),
        make_deb(root, version, libraries),
        make_rpm(root, version),
    ]
    shutil.rmtree(files)
    shutil.rmtree(root)
    if KIND == "x64":
        source_archive = OUT / f"sanderling-{version}-source.tar.gz"
        run(
            "git", "archive", "--format=tar.gz", f"--prefix=sanderling-{version}-source/",
            "-o", str(source_archive), "HEAD",
        )
        packages.append(source_archive)
    sums = ""
    for path in packages:
        path.chmod(0o755 if path.suffix == ".AppImage" else 0o644)
        sums += f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n"
        print(f"{path.stat().st_size:>12,}  {path.name}")
    (OUT / f"SHA256SUMS-{OUT.name}.txt").write_text(sums, encoding="utf-8")
    print(sums, end="")


if __name__ == "__main__":
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    main(sys.argv[1])
