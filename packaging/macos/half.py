"""Prints what `cargo test` needs to run one half of the browser's tests, so that two machines share them.

    python3 packaging/macos/half.py 1|2|""

Nothing for "", which means all. The halves are of different size, because the first machine also
tests what is not the browser: see .github/workflows/mac.yml. Each test is in exactly one of them.
"""

import json
import subprocess
import sys

# One of so many goes to the first machine.
EACH = 4


def halves(names):
    names = sorted(names)
    first = names[::EACH]
    return first, [name for name in names if name not in first]


def main(half):
    if not half:
        return
    output = subprocess.run(
        ("cargo", "metadata", "--format-version", "1", "--locked", "--no-deps"), check=True, stdout=subprocess.PIPE
    ).stdout
    (package,) = [p for p in json.loads(output)["packages"] if p["name"] == "sanderling"]
    first, second = halves(t["name"] for t in package["targets"] if t["kind"] == ["test"])
    # A new kind of target must not stay untested unseen.
    others = {kind for t in package["targets"] for kind in t["kind"]} - {"test", "lib", "rlib", "bin", "custom-build"}
    if others or any(t["doctest"] and t["kind"] != ["lib"] for t in package["targets"]):
        sys.exit(f"this does not know how to test {others}")
    chosen = {"1": first, "2": second}[half]
    print(" ".join((["--lib", "--bins"] if half == "2" else []) + [f"--test {name}" for name in chosen]))


if __name__ == "__main__":
    main(sys.argv[1])
