"""Describes a published version for winget, Homebrew and our own Flatpak repository.

    python3 packaging/catalogs/make.py VERSION DATE SHA256SUMS.txt OUTPUT

DATE is the day of the release, as in 2026-12-31. SHA256SUMS.txt is the file of the release. Nothing
is published: see README.md for where the files go.
"""

import re
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
PACKAGING = HERE.parent
REPOSITORY = "https://github.com/sanderlingbrowser/sanderling"
WEBSITE = "https://sanderlingbrowser.com"
APP = "com.sanderlingbrowser.Sanderling"
WINGET = "Sanderling.Sanderling"
WINGET_SCHEMA = "1.28.0"


def read_sums(path):
    """The checksum of each file. Stops at a line that is not one."""
    sums = {}
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        match = re.fullmatch(r"([0-9a-f]{64}) [ *]([\w.-]+)", line)
        if not match:
            sys.exit(f"not a checksum: {line!r}")
        sums[match[2]] = match[1]
    return sums


class Release:
    def __init__(self, version, date, sums):
        if not re.fullmatch(r"\d+\.\d+\.\d+(-preview\.\d+)?", version):
            sys.exit(f"not a version: {version!r}")
        if not re.fullmatch(r"\d{4}-\d\d-\d\d", date):
            sys.exit(f"not a day: {date!r}")
        self.version, self.date, self.sums = version, date, sums
        self.notes = f"{REPOSITORY}/releases/tag/v{version}"

    def name(self, ending):
        return f"sanderling-{self.version}-{ending}"

    def has(self, ending):
        return self.name(ending) in self.sums

    def address(self, ending):
        return f"{REPOSITORY}/releases/download/v{self.version}/{self.name(ending)}"

    def sum(self, ending):
        if not self.has(ending):
            sys.exit(f"the release has no {self.name(ending)}")
        return self.sums[self.name(ending)]


def winget(release, out):
    folder = out / "winget" / "manifests" / "s" / WINGET.replace(".", "/") / release.version
    folder.mkdir(parents=True)

    def write(name, kind, text):
        schema = f"https://aka.ms/winget-manifest.{kind}.{WINGET_SCHEMA}.schema.json"
        text = (
            f"# yaml-language-server: $schema={schema}\n\n"
            f"PackageIdentifier: {WINGET}\nPackageVersion: {release.version}\n{text}"
            f"ManifestType: {kind}\nManifestVersion: {WINGET_SCHEMA}\n"
        )
        # The repository wants the line ends of Windows.
        (folder / name).write_bytes(text.replace("\n", "\r\n").encode())

    write(f"{WINGET}.yaml", "version", "DefaultLocale: en-US\n")
    installers, only_x64 = "", "  UnsupportedOSArchitectures:\n  - arm64\n"
    if release.has("windows-arm64-setup.exe"):
        only_x64 = ""
    for processor in "x64", "arm64":
        ending = f"windows-{processor}-setup.exe"
        if processor == "x64" or release.has(ending):
            installers += (
                f"- Architecture: {processor}\n  InstallerUrl: {release.address(ending)}\n"
                f"  InstallerSha256: {release.sum(ending).upper()}\n"
            )
            if processor == "x64":
                # On ARM, this one starts but shows no pages.
                installers += only_x64
    write(
        f"{WINGET}.installer.yaml",
        "installer",
        "Platform:\n- Windows.Desktop\nMinimumOSVersion: 10.0.0.0\n"
        "InstallerType: exe\nScope: user\nInstallModes:\n- interactive\n- silent\n"
        "InstallerSwitches:\n  Silent: /S\n  SilentWithProgress: /S\n"
        "UpgradeBehavior: install\nProtocols:\n- http\n- https\n"
        "FileExtensions:\n- htm\n- html\n- shtml\n- xht\n- xhtml\n"
        # What the setup program writes into the list of installed apps.
        "ProductCode: Sanderling\n"
        # It updates itself, and its setup program stops while it is open.
        "RequireExplicitUpgrade: true\n"
        "InstallationMetadata:\n  DefaultInstallLocation: '%LocalAppData%\\Programs\\Sanderling'\n"
        f"ReleaseDate: {release.date}\nInstallers:\n{installers}",
    )
    write(
        f"{WINGET}.locale.en-US.yaml",
        "defaultLocale",
        "PackageLocale: en-US\nPublisher: Sanderling\n"
        f"PublisherUrl: {WEBSITE}\nPublisherSupportUrl: {REPOSITORY}/issues\n"
        f"PrivacyUrl: {WEBSITE}/stats#sent\n"
        f"PackageName: Sanderling\nPackageUrl: {WEBSITE}\n"
        f"License: MIT AND BSD-3-Clause AND MPL-2.0\nLicenseUrl: {REPOSITORY}/blob/main/LICENSE\n"
        "ShortDescription: A web browser written in Rust, with ad blocking and Chromium extensions. "
        "This is an early preview.\n"
        "Description: |-\n"
        "  Sanderling is a web browser written in Rust. It builds on the Servo engine, with a\n"
        "  JavaScript engine and WebGL of its own. It blocks ads and trackers, and runs many\n"
        "  Chromium extensions. None is included.\n"
        "  This is an early preview whose security nobody outside the project has reviewed. Do not\n"
        "  use it for banking, passwords or anything private.\n"
        "Moniker: sanderling\nTags:\n- browser\n- rust\n- servo\n- web\n- web-browser\n"
        f"ReleaseNotesUrl: {release.notes}\n",
    )


def homebrew(release, out):
    folder = out / "homebrew" / "Casks"
    folder.mkdir(parents=True)
    if release.has("macos-x64.dmg"):
        source = (
            '  arch arm: "arm64", intel: "x64"\n\n'
            f'  version "{release.version}"\n'
            f'  sha256 arm:   "{release.sum("macos-arm64.dmg")}",\n'
            f'         intel: "{release.sum("macos-x64.dmg")}"\n\n'
        )
        processor, needs = "#{arch}", ""
    else:
        source = f'  version "{release.version}"\n  sha256 "{release.sum("macos-arm64.dmg")}"\n\n'
        processor, needs = "arm64", "  depends_on arch: :arm64\n"
    text = (HERE / "sanderling.rb").read_text(encoding="utf-8")
    for name, value in ("SOURCE\n\n", source), ("PROCESSOR", processor), ("NEEDS\n", needs):
        text = text.replace(f"@{name}", value)
    (folder / "sanderling.rb").write_text(text, encoding="utf-8")


def flatpak(release, out):
    folder = out / "flatpak"
    folder.mkdir(parents=True)
    source = (
        "      - type: archive\n        only-arches:\n          - ARCH\n"
        "        url: URL\n        sha256: SUM\n"
    )
    sources = ""
    for arch, ending in ("x86_64", "linux-x64.tar.xz"), ("aarch64", "linux-arm64.tar.xz"):
        if arch == "x86_64" or release.has(ending):
            sources += (
                source.replace("ARCH", arch)
                .replace("URL", release.address(ending))
                .replace("SUM", release.sum(ending))
            )
    values = {"@SOURCES\n": sources, "@VERSION": release.version, "@DATE": release.date, "@NOTES": release.notes}
    for name in f"{APP}.yml", f"{APP}.metainfo.xml":
        text = (HERE / "flatpak" / name).read_text(encoding="utf-8")
        for old, new in values.items():
            text = text.replace(old, new)
        (folder / name).write_text(text, encoding="utf-8")


def main(version, date, sums, out):
    release, out = Release(version, date, read_sums(sums)), Path(out)
    for make in winget, homebrew, flatpak:
        shutil.rmtree(out / make.__name__, ignore_errors=True)
        make(release, out)


if __name__ == "__main__":
    if len(sys.argv) != 5:
        sys.exit(__doc__)
    main(*sys.argv[1:])
