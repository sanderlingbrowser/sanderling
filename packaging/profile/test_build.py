"""Run with python3 packaging/profile/test_build.py. The Linux config check uses the pinned nightly."""
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import build
from build import archive_name


GNU = "x86_64-unknown-linux-gnu"
MSVC = "x86_64-pc-windows-msvc"
ARM = "aarch64-unknown-linux-gnu"
SHARED = "often.profdata.xz"
LINUX = "linux.profdata.xz"
WINDOWS = "windows.profdata.xz"


def select(*args, platform="linux", host=GNU, target=None, output=b'{"build":{"jobs":1}}'):
    with patch.object(sys, "platform", platform), patch.dict(os.environ), \
            patch.object(build, "compiler_hosts", return_value=[host] if host else []), \
            patch("subprocess.check_output", return_value=output):
        if target is None:
            os.environ.pop("CARGO_BUILD_TARGET", None)
        else:
            os.environ["CARGO_BUILD_TARGET"] = target
        return archive_name(args)


class ProfileSelection(unittest.TestCase):
    def test_native_linux(self):
        self.assertEqual(select("--profile", "preview"), LINUX)
        self.assertEqual(select("--target", GNU), LINUX)
        self.assertEqual(select("--target=" + GNU, target=ARM), LINUX)
        self.assertEqual(select(output=b'{"build":{"target":["x86_64-unknown-linux-gnu"]}}'), LINUX)

    def test_other_or_ambiguous_linux_target(self):
        self.assertEqual(select(host=ARM), SHARED)
        self.assertEqual(select("--target", GNU, host=ARM), SHARED)
        self.assertEqual(select("--target", ARM, target=GNU), SHARED)
        self.assertEqual(select("--target=x86_64-unknown-linux-musl"), SHARED)
        self.assertEqual(select("--target=" + MSVC), SHARED)
        self.assertEqual(select("--target", GNU, "--target=" + ARM), SHARED)
        self.assertEqual(select(host=None), SHARED)
        for output in (b"", b"{}", b'{"build":null}', b'{"build":{}}', b'{"build":{"target":[]}}'):
            self.assertEqual(select(output=output), SHARED)

    @unittest.skipUnless(sys.platform == "linux", "Linux profile selection")
    def test_cargo_configuration(self):
        # Stay under rust-toolchain.toml and let Cargo discover the parent config itself.
        with TemporaryDirectory(dir=build.top) as folder, patch.dict(os.environ):
            root = Path(folder)
            child = root / "app"
            child.mkdir()
            config = root / ".cargo"
            config.mkdir()
            os.environ["CARGO_HOME"] = str(root / "home")
            os.environ.pop("CARGO_BUILD_TARGET", None)
            with patch.object(build, "top", child), patch.object(build, "compiler_hosts", return_value=[GNU]):
                self.assertEqual(archive_name([]), LINUX)
                (config / "config.toml").write_text('include = ["target.toml"]\n')
                inherited = config / "target.toml"
                inherited.write_text(f'build.target = "{ARM}"\n')
                self.assertEqual(archive_name([]), SHARED)
                self.assertEqual(archive_name(["--target", GNU]), LINUX)
                self.assertEqual(archive_name(["--config", f'build.target="{GNU}"']), LINUX)
                os.environ["CARGO_BUILD_TARGET"] = GNU
                self.assertEqual(archive_name([]), LINUX)
                self.assertEqual(archive_name([f'--config=build.target="{ARM}"']), SHARED)
                os.environ["CARGO_BUILD_TARGET"] = ARM
                self.assertEqual(archive_name([]), SHARED)
                del os.environ["CARGO_BUILD_TARGET"]
                inherited.write_text(f'build.target = ["{GNU}"]\n')
                self.assertEqual(archive_name([]), LINUX)
                inherited.write_text(f'build.target = ["{GNU}", "{ARM}"]\n')
                self.assertEqual(archive_name([]), SHARED)
                inherited.write_text("invalid config\n")
                self.assertEqual(archive_name([]), SHARED)

    def test_other_platforms(self):
        self.assertEqual(select(platform="darwin", host="aarch64-apple-darwin"), SHARED)
        self.assertEqual(select("--target", GNU, platform="darwin"), SHARED)
        self.assertEqual(select(platform="win32", host=MSVC), WINDOWS)
        self.assertEqual(select(platform="win32", target=MSVC), WINDOWS)
        self.assertEqual(select("--target=" + MSVC, platform="win32"), WINDOWS)
        self.assertEqual(select("--target", GNU, platform="win32", host=MSVC), SHARED)
        self.assertEqual(select("--target", MSVC, "--target", ARM, platform="win32"), SHARED)


if __name__ == "__main__":
    unittest.main()
