"""Replay original PR 9 VM records and check each exact build's ordinary or recovery test receipts."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
from zipfile import ZipFile

from review_combined_calls import check
from review_release_variants import review

API = "repos/sanderlingbrowser/sanderling/actions/"
SUITES = "agent line_clamp root_container debugger recording selectors stylesheets moves fixed_tables resting_tabs".split()


def get(path):
    return json.loads(subprocess.check_output(["gh", "api", API + path]))


def collect(run_id):
    run = get(f"runs/{run_id}")
    check(run["id"] == run_id and run["event"] == "push" and
          run["head_branch"] == "bench/pr9-measure33", f"Wrong run {run_id}")
    jobs = get(f"runs/{run_id}/jobs?per_page=100")
    artifacts = get(f"runs/{run_id}/artifacts?per_page=100")
    return run, jobs, artifacts


def archive(folder, listing, name):
    item, = (a for a in listing["artifacts"] if a["name"] == name and not a["expired"])
    path = folder / (name + ".zip")
    data = subprocess.check_output(["gh", "api", API + f"artifacts/{item['id']}/zip"])
    check("sha256:" + sha256(data).hexdigest() == item["digest"], "GitHub archive digest " + name)
    path.write_bytes(data)
    return path, {"artifact": item["id"], "digest": item["digest"]}


def checked_suites(path, extra=()):
    counts = {}
    with ZipFile(path) as z:
        for suite in [*SUITES, *extra]:
            result = re.findall(rb"test result: ok\. (\d+) passed; 0 failed;", z.read(suite + ".log"))
            check(len(result) == 1 and int(result[0]) > 0, "Missing passing repository suite " + suite)
            counts[suite] = int(result[0])
    return counts


def evidence(builds, recoveries, folder, verified):
    result = {}
    for label, source in builds["spec"]["builds"].items():
        if label in ("W", "3"):
            continue
        run, jobs, artifacts = collect(source["run"])
        unit_step = "Run the compiler and executor unit suites"
        test_step = "Load preview resources and run the repository browser integration tests"
        build, = (j for j in jobs["jobs"] if j["name"] == "build / build")
        passed = {s["name"] for s in build["steps"] if s["conclusion"] == "success"}
        check(unit_step in passed, "Unit tests " + label)
        revision = source["revision"]
        digest = builds["hashes"][label]
        if test_step in passed and build["conclusion"] == "success":
            path, receipt = archive(folder, artifacts, source["artifact"] + "-test-logs")
            outcome = {"build_run": run["id"], **receipt}
        else:
            rescue = recoveries[revision]
            rerun, repaired, rart = collect(rescue["run"])
            job, = repaired["jobs"]
            recovery_name = source["artifact"].removeprefix("linux-")
            check(rerun["path"] == f".github/workflows/recover-{recovery_name}.yml" and
                  rescue["artifact"] == source["artifact"]+"-recovered", "Recovery workflow " + label)
            check(rerun["conclusion"] == job["conclusion"] == "success" and
                  {unit_step, test_step} <= {s["name"] for s in job["steps"] if s["conclusion"] == "success"},
                  "Replacement suite status " + label)
            path, receipt = archive(folder, rart, rescue["artifact"])
            with ZipFile(path) as z:
                check(z.read("revision.txt").decode().strip() == revision and
                      z.read("builds.sha256").decode().split() == [digest, "sanderling"], "Recovery binary " + label)
            outcome = {"build_run": run["id"], "recovery_run": rerun["id"], **receipt}
        if "filter_image" in source:
            from preview33_release import verify_filter_image
            with ZipFile(path) as z, ZipFile(verified) as checks:
                observed = json.loads(checks.read("filter-images.json"))[label]
                verify_filter_image(source, digest, z.read("filter-image.sha256"), observed)
                for name, required in (
                    ("filter-unit.log", ("bundled_index_preserves_every_rule",
                                         "an_old_or_damaged_index_falls_back_to_the_selected_lists")),
                    ("ad_blocking.log", ("ads_are_blocked_and_hidden",)),
                ):
                    log = z.read(name).decode()
                    check(re.search(r"test result: ok\. [1-9]\d* passed; 0 failed;", log) and
                          all(test + " ... ok" in log for test in required), "Filter coverage " + name)
            outcome["filter_image"] = source["filter_image"]
        if source.get("required_agent_tests"):
            with ZipFile(path) as z:
                log = z.read("agent.log").decode()
            for test in source["required_agent_tests"]:
                check(f"test {test} ... ok" in log, "Missing exact agent case " + test)
            outcome["required_agent_tests"] = source["required_agent_tests"]
        outcome.update(revision=revision, sha256=digest, suites=checked_suites(path, source.get("required_suites", ())))
        result[label] = outcome
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("study")
    parser.add_argument("run", type=int)
    parser.add_argument("manifest", type=Path)
    args = parser.parse_args()
    folder = Path("receipts")
    folder.mkdir()
    run, jobs, artifacts = collect(args.run)
    expected = ".github/workflows/measure-" + args.study.removeprefix("linux-") + ".yml"
    check(run["path"] == expected, "Wrong measurement workflow")
    for name, data in (("run",run),("jobs",jobs),("artifacts",artifacts)):
        Path(name + ".json").write_text(json.dumps(data,indent=2) + "\n")
    artifact, _ = archive(folder, artifacts, args.study+"-checks")
    with ZipFile(artifact) as z:
        builds = json.loads(z.read("builds.json"))
    for label in ("speed","pricing","reports"):
        if label == "speed" and builds["spec"].get("pages_only"):
            continue
        blocks = len(builds["hashes"]) if label=="speed" else 3
        for i in range(blocks * builds["spec"].get("cycles",1)):
            archive(folder, artifacts, f"{args.study}-{label}-{i}")
    result = review(folder, args.study, Path("."))
    result["tests"] = evidence(builds,json.loads(args.manifest.read_bytes()),folder,artifact)
    Path("summary.json").write_text(json.dumps(result,indent=2)+"\n")
    Path("receipts.sha256").write_text("".join(sha256(p.read_bytes()).hexdigest()+"  "+p.name+"\n"
                                               for p in sorted(folder.glob("*.zip"))))
    with Path("report.txt").open("w") as out:
        print(result["sessions"], "official sessions;", result["actions"], "replayed actions", file=out)
        for row in result["effects"]:
            if row["reference"] in ("3","W","X","0") and row["metric"] not in ("early","late"):
                print("{candidate}/{reference} {group} {metric} {pct:+.2f}% [{low:+.2f}, {high:+.2f}]".format(**row), file=out)
        for k, tests in result["tests"].items():
            print(k, sum(tests["suites"].values()), "integration tests", tests, file=out)


if __name__ == "__main__":
    main()
