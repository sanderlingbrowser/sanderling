"""Makes Sanderling.app from a finished build, and what people download from that.

    python3 packaging/macos/package.py app VERSION [PROFILE]
    python3 packaging/macos/package.py licenses|image|update|pack VERSION

They are for the kind of processor that the program was built for. `app` makes and signs the app. Then
Apple checks it, see .github/workflows/mac.yml. `image` puts it in a disk image and `update` in the
package for updates, both at the same time if you like. `pack` does one after the other and writes the
checksums. `licenses` before `app` collects them early, so that no other program runs once the
certificate is there. All need a Mac.

The app is signed with the certificate that SANDERLING_SIGN_AS names, for example
"Developer ID Application: Somebody (ABCDE12345)". Without that it gets a signature that is only
good for trying it. PROFILE is `preview` unless given. With another one the licenses are left out,
because it is only for trying it. With `preview` it needs cargo-about. CARGO_BUILD_TARGET says so if
it was built for the other kind of Mac.

Writes to target/package/macos.
"""

import hashlib
import os
import plistlib
import re
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE.parent))

from package import check_release, is_a_version, native_licenses, run, source_note  # noqa: E402

BUILT = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
OUT = BUILT / "package" / "macos"
APP = OUT / "Sanderling.app"
# Where `licenses` leaves them for `app`, once.
LICENSES = BUILT / "package" / "macos-licenses.txt"
# By what `lipo` calls the processors: ours, Rust's, and what people have to have.
PROCESSORS = {
    "arm64": ("arm64", "aarch64-apple-darwin", "Apple silicon (M1 or later)"),
    "x86_64": ("x64", "x86_64-apple-darwin", "an Intel processor"),
}


def processor(program):
    kinds = run("lipo", "-archs", str(program)).split()
    if len(kinds) != 1 or kinds[0] not in PROCESSORS:
        sys.exit(f"{program} is for {' and '.join(kinds)}, not for one kind of Mac")
    return PROCESSORS[kinds[0]]


def check_libraries(program):
    """Fails if the program needs anything that does not come with every Mac."""
    for line in run("otool", "-L", str(program)).splitlines()[1:]:
        library = line.split()[0]
        if not library.startswith(("/usr/lib/", "/System/Library/")):
            sys.exit(f"the program needs {library}, which is not part of macOS")


def write_licenses(path, target):
    licenses = run(
        "cargo", "about", "generate", "--fail", "--target", target,
        "-c", "packaging/about.toml", "packaging/about.hbs",
    )
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        "The filter lists are not part of the program. See lists/README.txt for theirs.\n\n"
        f"{licenses}\n{native_licenses(target)}",
        encoding="utf-8",
    )


def make_app(version, profile="preview"):
    shutil.rmtree(OUT, ignore_errors=True)
    resources = APP / "Contents" / "Resources"
    resources.mkdir(parents=True)
    program = APP / "Contents" / "MacOS" / "sanderling"
    program.parent.mkdir()
    # Cargo puts what was built for another kind of Mac into a folder of its own.
    shutil.copy2(BUILT / os.environ.get("CARGO_BUILD_TARGET", "") / profile / "sanderling", program)
    check_libraries(program)
    if b"SANDERLING_TEST_UPDATES" in program.read_bytes():
        sys.exit("this build takes updates from anywhere, for tests only")
    if profile == "preview":
        check_release(program, version)

    about = plistlib.loads((HERE / "Info.plist").read_bytes())
    # Apple wants numbers here. The full version is in the name of the download.
    about["CFBundleShortVersionString"] = re.match(r"\d+\.\d+\.\d+", version)[0]
    about["CFBundleVersion"] = ".".join(re.findall(r"\d+", version.split("-test")[0])[:4])
    (APP / "Contents" / "Info.plist").write_bytes(plistlib.dumps(about))
    shutil.copy2(HERE / "sanderling.icns", resources)
    shutil.copy2(HERE / "Sanderling.sdef", resources)
    definition = about.get("OSAScriptingDefinition")
    if not isinstance(definition, str) or not (resources / definition).is_file():
        sys.exit("the AppleScript dictionary is missing")
    shutil.copy2(ROOT / "LICENSE", resources / "LICENSE.txt")
    # With the credit for their authors.
    shutil.copytree(ROOT / "lists", resources / "lists")
    if profile == "preview":
        licenses = resources / "THIRD-PARTY-LICENSES.txt"
        if LICENSES.exists():
            shutil.move(LICENSES, licenses)
        else:
            write_licenses(licenses, processor(program)[1])
        (resources / "SOURCE.txt").write_text(source_note(version), encoding="utf-8")

    sign_as = os.environ.get("SANDERLING_SIGN_AS")
    # The time from Apple keeps the signature good after the certificate has ended.
    time = "--timestamp" if sign_as else "--timestamp=none"
    run(
        "codesign", "--force", "--options", "runtime", time, "--sign", sign_as or "-",
        "--entitlements", str(HERE / "entitlements.plist"), str(APP),
    )
    run("codesign", "--verify", "--strict", str(APP))


def empty(name):
    folder = OUT / name
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir()
    run("ditto", str(APP), str(folder / APP.name))
    return folder


def file_name(version):
    return f"sanderling-{version}-macos-{processor(APP / 'Contents' / 'MacOS' / 'sanderling')[0]}"


def image(version):
    folder = empty("image")
    needed = processor(APP / "Contents" / "MacOS" / "sanderling")[2]
    readme = (HERE / "README.txt").read_text(encoding="utf-8")
    readme = readme.replace("VERSION", version, 1).replace("PROCESSOR", needed, 1)
    (folder / "README.txt").write_text(readme, encoding="utf-8")
    (folder / "Applications").symlink_to("/Applications")
    image = OUT / f"{file_name(version)}.dmg"
    # LZMA, which macOS reads since 10.15: about a quarter smaller than the older "UDZO".
    run("hdiutil", "create", "-quiet", "-ov", "-fs", "HFS+", "-format", "ULMO", "-volname", "Sanderling",
        "-srcfolder", str(folder), str(image))
    sign_as = os.environ.get("SANDERLING_SIGN_AS")
    if sign_as:
        run("codesign", "--timestamp", "--sign", sign_as, str(image))
    shutil.rmtree(folder)
    return image


def update(version):
    """A folder with nothing but the app."""
    folder = empty("update")
    package = OUT / f"{file_name(version)}.tar.zst"
    run(str(BUILT / "preview" / "sanderling-release"), "pack", str(folder), str(package))
    shutil.rmtree(folder)
    return package


def pack(version):
    made = image(version), update(version)
    kind = processor(APP / "Contents" / "MacOS" / "sanderling")[0]
    sums = "".join(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n" for path in made)
    (OUT / f"SHA256SUMS-macos{'' if kind == 'arm64' else '-' + kind}.txt").write_text(sums, encoding="utf-8")
    print(sums, end="")


if __name__ == "__main__":
    arguments = sys.argv[1:]
    if len(arguments) < 2 or not is_a_version(arguments[1]):
        sys.exit(__doc__)
    if arguments[0] == "app" and len(arguments) in (2, 3):
        make_app(*arguments[1:])
    elif arguments[0] == "licenses" and len(arguments) == 2:
        built = BUILT / os.environ.get("CARGO_BUILD_TARGET", "") / "preview" / "sanderling"
        write_licenses(LICENSES, processor(built)[1])
    elif arguments[0] in ("image", "update", "pack") and len(arguments) == 2:
        {"image": image, "update": update, "pack": pack}[arguments[0]](arguments[1])
    else:
        sys.exit(__doc__)
