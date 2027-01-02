"""Wait for exact build artifacts or their successful build and integration receipts."""
import argparse
import json
from pathlib import Path
import subprocess
import time


def get(endpoint):
    result = subprocess.check_output(
        ["gh", "api", "repos/sanderlingbrowser/sanderling/actions/" + endpoint], text=True)
    return json.loads(result)


def wait(data, mode, deadline):
    run = str(data["run"])
    while time.monotonic() < deadline:
        receipt = get("runs/" + run)
        if receipt["id"] != data["run"]:
            raise ValueError("Wrong build receipt")
        if mode == "artifact":
            artifacts = get(f"runs/{run}/artifacts?per_page=100")["artifacts"]
            if any(a["name"] == data["artifact"] and not a["expired"] for a in artifacts):
                return
        if receipt["status"] == "completed":
            if receipt["conclusion"] != "success" or mode == "artifact":
                raise RuntimeError(f"Build {run} ended with {receipt['conclusion']} without the requested gate")
            return
        time.sleep(30)
    raise TimeoutError(f"Build {run} did not reach {mode}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("study", type=Path)
    parser.add_argument("mode", choices=["artifact", "complete"])
    args = parser.parse_args()
    spec = json.loads(args.study.read_text())
    minutes = spec.get("build_wait_minutes", 75)
    if type(minutes) is not int or not 1 <= minutes <= 150:
        raise ValueError("Invalid build wait")
    deadline = time.monotonic() + minutes * 60
    builds = spec["builds"]
    for name, data in builds.items():
        if name == "3":
            from preview33_release import PUBLISHED33
            if data != PUBLISHED33:
                raise ValueError("Wrong published Preview 33 asset")
        elif name == "8":
            from preview28_release import PUBLISHED28
            if data != PUBLISHED28:
                raise ValueError("Wrong published Preview 28 asset")
        elif name == "C":
            from preview27_cohorts import PUBLISHED27
            if data != PUBLISHED27:
                raise ValueError("Wrong published asset")
        elif name != "W":
            wait(data, args.mode, deadline)
