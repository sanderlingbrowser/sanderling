"""Wait for the exact binaries' repository suites and record their original or recovered evidence."""
import argparse
import base64
import json
from pathlib import Path
import subprocess
import time
from zipfile import ZipFile

from replay_pr9_study import archive, evidence, get
from review_combined_calls import check

REPO = "sanderlingbrowser/sanderling"
BRANCH = "bench/pr9-measure33"


def recovery_manifest():
    path = f"repos/{REPO}/contents/tools/pr9-test-recoveries33.json?ref={BRANCH}"
    record = json.loads(subprocess.check_output(["gh", "api", path]))
    return json.loads(base64.b64decode(record["content"]))


def ready(builds, recoveries):
    pending = []
    for label, source in builds["spec"]["builds"].items():
        if label in ("W", "3"):
            continue
        run = get(f"runs/{source['run']}")
        if run["conclusion"] == "success":
            continue
        rescue = recoveries.get(source["revision"])
        if run["status"] == "completed" and rescue:
            replacement = get(f"runs/{rescue['run']}")
            if replacement["conclusion"] == "success":
                continue
        pending.append(label)
    return pending


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("spec", type=Path)
    parser.add_argument("run", type=int)
    args = parser.parse_args()
    spec = json.loads(args.spec.read_bytes())
    folder = Path("suite-archives")
    folder.mkdir()
    listing = get(f"runs/{args.run}/artifacts?per_page=100")
    verified, _ = archive(folder, listing, args.spec.stem+"-checks")
    with ZipFile(verified) as archive_file:
        builds = json.loads(archive_file.read("builds.json"))
    check(builds["spec"] == spec, "Different measured specification")
    previous = None
    deadline = time.monotonic() + 200 * 60
    while time.monotonic() < deadline:
        recoveries = recovery_manifest()
        missing = ready(builds, recoveries)
        if not missing:
            tests = evidence(builds, recoveries, folder, verified)
            Path("verified-suites.json").write_text(json.dumps(tests, indent=2)+"\n")
            return
        if missing != previous:
            print("Waiting on original or recovered suites for", ", ".join(missing), flush=True)
            previous = missing
        time.sleep(55)
    raise TimeoutError("Incomplete source-matched suites for " + ", ".join(previous or []))


if __name__ == "__main__":
    main()
