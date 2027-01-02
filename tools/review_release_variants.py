"""Replay each official action and estimate paired effects, treating the host as the sampling unit."""
import argparse
from collections import Counter, defaultdict
from itertools import pairwise
import json
import math
from pathlib import Path
from statistics import mean, median, stdev

from review_combined_calls import check, check_page, parse, read_zip, session


# Two-sided 95% Student t critical values by host count. A second complete
# rotation doubles the independent score blocks and the three page blocks.
HOST_CRITICAL_VALUES = {
    3: 4.302652730, 4: 3.182446305, 5: 2.776445105, 6: 2.570581836,
    8: 2.364624252, 10: 2.262157163, 12: 2.200985160,
}


def review(folder, name, workflow):
    run = parse((workflow / "run.json").read_bytes())
    jobs = parse((workflow / "jobs.json").read_bytes())["jobs"]
    branch = "bench/pr9-measure33" if name.startswith("linux-pr9-") else "bench/speedometer-windows"
    check(run["repository"]["full_name"] == "sanderlingbrowser/sanderling" and
          run["head_branch"] == branch, "Unexpected measurement run")
    assigned = {j["name"]: j for j in jobs if j["name"].startswith("compare / measure (")}
    check(len(assigned) == len([j for j in jobs if j["name"].startswith("compare / measure (")]),
          "Duplicate measurement jobs")
    checked = read_zip(folder / f"{name}-checks.zip")
    builds = parse(checked["builds.json"])
    hashes, spec = builds["hashes"], builds["spec"]
    parity = None
    if spec.get("preview27_parity"):
        from preview27_cohorts import release_name
        from review_preview27 import verify
        parity = verify(checked)
    labels = list(hashes)
    samples = defaultdict(lambda: defaultdict(dict))
    scores = defaultdict(list)
    seen, hosts, positions, edges = {}, set(), [], Counter()
    runs = set()
    n = len(labels)
    cycles = spec.get("cycles", 1)
    check(cycles in (1, 2), "Unknown replication count")
    score_hosts = 0 if spec.get("pages_only") else n * cycles
    for group, count in (("speed", score_hosts), ("pricing", 3 * cycles), ("reports", 3 * cycles)):
        for host in range(count):
            block = f"{group}-{host}"
            files = read_zip(folder / f"{name}-{block}.zip")
            if "filter-images.json" in checked:
                check(parse(files["filter-images.json"]) == parse(checked["filter-images.json"]),
                      f"Transferred filter package differs on {block}")
            job = parse(files["job.json"])
            check(job["block"] == block and job["hashes"] == hashes and job["spec"] == spec,
                  f"Input mismatch {block}")
            measured = assigned[f"compare / measure ({block})"]
            check(measured["run_id"] == run["id"] == int(job["run"]) and run["head_sha"] == job["sha"]
                  and measured["conclusion"] == "success" and "ubuntu-24.04" in measured["labels"],
                  f"Wrong hosted measurement {block}")
            runner = measured["runner_id"]
            check(type(runner) is int and runner > 0 and runner not in hosts, f"Repeated GitHub runner {block}")
            hosts.add(runner)
            runs.add((job["sha"], job["run"]))
            if group == "speed":
                orders = parse(files["order.json"])
                check(len(orders) == 2*n, f"Session count {block}")
                first = []
                for lap in (0, 1):
                    batch = orders[n*lap:n*(lap+1)]
                    sequence = [x["label"] for x in batch]
                    check(Counter(sequence) == Counter(labels), f"Build coverage {block}")
                    if lap == 0:
                        first = sequence
                    else:
                        check(sequence == first[::-1], f"Reverse order {block}")
                    positions.append(sequence)
                    edges.update(pairwise(sequence))
                    for pos, row in enumerate(batch, 1):
                        k = row["label"]
                        check(row["lap"] == lap, f"Wrong lap {block}")
                        summary, _ = session(files, host, lap+1, pos, k, row, hashes[k], seen)
                        scores[k].append(summary["score"])
                        for metric in ("score", "early", "late"):
                            samples[group, metric][host][lap, k] = summary[metric]
            else:
                offset = host % n
                order = labels[offset:] + labels[:offset]
                rows = check_page(files, group, job["host"], "".join(order))
                for key, v in rows.items():
                    for metric in (("load_ms", "calls", "repeated") if group == "pricing" else ("load_ms", "metrics")):
                        samples[group, metric][host][key] = v[metric]
    check(len(hosts) == len(assigned), "Incomplete runner assignment")
    check(len(runs) == 1, "Archives from different measurement runs")
    if score_hosts:
        check(all(Counter(col) == Counter(labels*(2*cycles)) for col in zip(*positions, strict=True)), "Position imbalance")
        check(edges == Counter({(a,b): 2*cycles for a in labels for b in labels if a != b}), "Carryover imbalance")
    effects = []
    for key in labels:
        references = ["R", "W", *spec.get("extra_references", {}).get(key, [])]
        check(len(set(references)) == len(references) and set(references) <= set(labels), "Invalid reference")
        for reference in references:
            if key == reference or key == "R":
                continue
            for (group, metric), groups in samples.items():
                means, wins, total = [], 0, 0
                for rows in groups.values():
                    rounds = sorted({r for r, _ in rows})
                    log_ratios = [math.log(rows[r, key] / rows[r, reference]) for r in rounds]
                    means.append(mean(log_ratios))
                    sign = 1 if group == "speed" else -1
                    wins += sum(sign * ratio > 0 for ratio in log_ratios)
                    total += len(rounds)
                m = mean(means)
                t = HOST_CRITICAL_VALUES[len(means)]
                half = t * stdev(means) / math.sqrt(len(means))
                effects.append(dict(candidate=key, reference=reference, group=group, metric=metric,
                                    pct=100*math.expm1(m), low=100*math.expm1(m-half), high=100*math.expm1(m+half),
                                    wins=wins, pairs=total, hosts=len(means)))
    result = dict(run=list(runs)[0][1], runner_ids=sorted(hosts), sessions=len(seen), actions=580*len(seen), builds=builds,
                medians={k: median(rows) for k,rows in scores.items()}, effects=effects)
    if parity:
        result["parity"] = parity
        for effect in effects:
            a, b = effect["candidate"], effect["reference"]
            left,right=release_name(a),release_name(b)
            effect["comparison"]=("descriptive cross-version" if left!=right else "within "+left)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("name")
    parser.add_argument("out", type=Path)
    parser.add_argument("--workflow", type=Path, default=Path("."), help="Directory containing GitHub run.json and jobs.json")
    args = parser.parse_args()
    data = review(args.folder, args.name, args.workflow)
    args.out.write_text(json.dumps(data, indent=2) + "\n", encoding="utf8")
    print(data["actions"], "verified actions;", data["medians"])
    if "parity" in data:
        print(data["parity"])
    for effect in data["effects"]:
        if effect["metric"] not in ("early", "late"):
            print((effect["comparison"] + " " if "comparison" in effect else "") + "{candidate}/{reference} {group} {metric}: {pct:+.2f}% [{low:+.2f}, {high:+.2f}]".format(**effect))
