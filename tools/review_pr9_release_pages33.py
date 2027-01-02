"""Replay the two-host Preview 25–33 diagnostic against each preceding published package."""
from collections import Counter
import json
import math
from pathlib import Path
import statistics
import sys
import zipfile


def review(paths):
    records = {}
    identities = None
    fixtures = set()
    versions = [25, 27, 28, 29, 30, 31, 32, 33]
    for worker, path in enumerate(paths):
        with zipfile.ZipFile(path) as archive:
            ids = json.loads(archive.read("packages.json"))
            if identities is not None and identities != ids:
                raise ValueError("Workers used different binaries.")
            identities = ids
            positions = Counter()
            for line in archive.read("visits.jsonl").splitlines():
                row = json.loads(line)
                page, v, block = row["page"], row["version"], row["block"]
                key = worker, page, v, block
                data = row["data"]
                expected = [1771685,35433700] if page == "pricing" else [[6000,1000,2000,600]]
                if (key in records or v not in versions or page not in ("pricing","reports")
                        or row["worker"] != worker or data["results"] != expected):
                    raise ValueError("Unexpected observation")
                fixtures.add((page, row["fixture"]))
                records[key] = {"load_ms":data["load_ms"], **data["ms"]}
                positions[page, v, row["position"]] += 1
            if len(positions) != 128 or set(positions.values()) != {1}:
                raise ValueError("Missing or duplicated release order positions")
    if len(records) != 256 or len(fixtures) != 2 or len(identities) != len(versions):
        raise ValueError("Incomplete chronology")
    print("from,to,page,metric,paired_pct,worker0_pct,worker1_pct")
    for earlier, version in zip(versions, versions[1:]):
        for page, metric in (("pricing","load_ms"),("pricing","calls"),("pricing","repeated"),("reports","load_ms"),("reports","metrics")):
            hosts = []
            for worker in (0,1):
                ratios = [records[worker,page,version,b][metric]/records[worker,page,earlier,b][metric] for b in range(8)]
                hosts.append(statistics.mean(math.log(ratio) for ratio in ratios))
            delta = lambda log: f"{100*math.expm1(log):+.2f}"
            print(",".join(map(str,[earlier,version,page,metric,delta(statistics.mean(hosts)),*map(delta,hosts)])))


if __name__ == "__main__":
    review([Path(x) for x in sys.argv[1:]])
