"""Verify exact release groups and cross-version differences from a checks ZIP."""
from hashlib import sha256
from pathlib import Path
import sys
import zlib

from review_combined_calls import check, parse, read_zip
from preview27_cohorts import PREVIEW27_INPUTS, PUBLISHED27, REVISIONS, cases_digest, exact_references, stock_pairs, stocks


def verify(checked):
    builds = parse(checked["builds.json"])
    hashes = builds["hashes"]
    labels = "".join(hashes)
    if "3" in labels:
        from preview33_release import verify_receipts
        verify_receipts(checked, builds)
    if "8" in labels:
        from preview28_release import verify_receipts
        verify_receipts(checked, builds)
    if "C" in labels:
        receipt = parse(checked["C-release.json"])
        manifest = checked["C-SHA256SUMS.txt"]
        check(receipt["source"] == builds["spec"]["builds"]["C"] == PUBLISHED27 and
              hashes["C"] == PUBLISHED27["sha256"] and
              sha256(manifest).hexdigest() == PUBLISHED27["checksums_sha256"] and
              [PUBLISHED27["archive_sha256"], PUBLISHED27["asset"]] in
              [line.split() for line in manifest.decode().splitlines()], "Published package identity")
        check(receipt["resources"] == PREVIEW27_INPUTS["resources"], "Published runtime resource hashes")
    pairs = exact_references(labels)
    check(builds["spec"]["preview27_parity"] is True and
          all(builds["spec"]["builds"][k]["revision"] == REVISIONS[k] for k in labels[1:]), "Wrong release cohorts")
    release = stocks(labels)
    stock_labels = list(release.values())
    refs = parse(checked["references27.json"])
    check(refs["release"]==release and refs["exact_pairs"]==pairs and
          refs["executables"]=={k:hashes[k] for k in stock_labels} and len(set(hashes.values()))==len(labels),
          "Reference identity")
    check(sha256(checked["cases.json"]).hexdigest()==cases_digest(labels)
          and sha256(checked["targeted/fixture.html"]).hexdigest()=="d6e6b541463ac6a110a79b311ad137b58e4e24df91ee8f90012cba91a72135f3"
          and parse(checked["targeted/builds.json"])==hashes, "Fixture identity")
    names = ["servo-parity/{}/state.json", "servo-parity/{}/frame.rgb.zlib", "{}-answers.json",
             "{}-geometry.json", "{}-fragment.json", "{}-fragment.jpg", "{}-stacking-mutations.json"]
    names += [f"targeted/{{}}/{i}.{ext}" for i in range(3) for ext in ("json","jpg","rgb.zlib")]
    names += [f"mixed/{{}}/{i}.{ext}" for i in range(3) for ext in ("json","jpg")]
    records, digests = {}, {}
    for k in labels:
        rows = records[k] = {name:checked[name.format(k)] for name in names}
        check(all(rows.values()), "Empty record "+k)
        digests[k] = {name:sha256(data).hexdigest() for name,data in rows.items()}
        outcomes = parse(rows["{}-answers.json"])
        check(outcomes["answers"]==parse(checked["cases.json"]) and outcomes["loads"]==[
            "line_clamp lines ready", "root_container container ready", *[f"tiers ok {i}" for i in range(6)]],
            "JS results "+k)
        check(len(parse(rows["{}-geometry.json"])["rows"])==59 and
              len(parse(rows["{}-stacking-mutations.json"])["rows"])==18, "Geometry cases "+k)
        for i, count in enumerate((104,160,244)):
            stage = parse(rows[f"targeted/{{}}/{i}.json"])
            check(stage["stage"]==i and stage["open"]==(i==1) and len(stage["singles"])==16 and
                  len(parse(rows[f"mixed/{{}}/{i}.json"]))==count, "Incomplete stage "+k)
        for name, data in rows.items():
            if name.endswith(".jpg"):
                check(data.startswith(b"\xff\xd8") and data.endswith(b"\xff\xd9"), "Incomplete JPEG")
            if name.endswith(".rgb.zlib"):
                check(len(zlib.decompress(data))==1280*900*3, "Incomplete frame")
    report = parse(checked["parity27.json"])
    check(report["reference_files"]==refs["frozen"]=={k:digests[k] for k in stock_labels}
          and not report["failures"], "Unfrozen reference or failed gate")
    for trial, base in [*stock_pairs(labels), *pairs.items()]:
        pair = base+"-"+trial
        row = report["pairs"][pair]
        changed = [k for k in names if records[base][k]!=records[trial][k]]
        check(row==parse(checked[f"comparison-{pair}.json"]) and row["reference"]==base and row["trial"]==trial
              and row["hashes"]==digests[trial] and row["required"]==(trial in pairs)
              and row["changed"]==changed and (trial not in pairs or not changed), "Wrong pair "+pair)
        for name in names:
            info = row["comparisons"][name]
            check(info["exact"]==(name not in changed), "Wrong comparison "+name)
            if name.endswith(".json"):
                continue
            if name not in changed:
                check(info["pixels"]==0 and info["bounds"] is None, "Unequal picture "+name)
                continue
            spans = parse(zlib.decompress(checked[info["inclusive_y_x0_x1"]]))
            check(sum(x1-x0+1 for y,x0,x1 in spans)==info["pixels"] and spans==sorted(spans), "Bad map")
            if name.endswith(".rgb.zlib"):
                a, b = (zlib.decompress(records[k][name]) for k in (base,trial))
                check(all(0<=y<900 and 0<=x0<=x1<1280 for y,x0,x1 in spans), "Outside frame")
                changed_pixels = {i for i in range(1280*900) if a[3*i:3*i+3]!=b[3*i:3*i+3]}
                check(changed_pixels=={y*1280+x for y,x0,x1 in spans for x in range(x0,x1+1)}, "RGB map")
    result=dict(exact_pairs=pairs, files_per_build=len(names))
    if "Y" in labels:
        result["descriptive_Y_vs_R"]=report["pairs"]["R-Y"]["changed"]
    if any(k in labels for k in "ZC83"):
        result["cross_version"]={base+"-"+trial:report["pairs"][base+"-"+trial]["changed"]
                                 for trial,base in stock_pairs(labels)}
    from review_compositor28 import scene_labels, verify as verify_compositor
    if scene_labels(hashes):
        result["compositor"] = verify_compositor(checked,hashes)
    if {"v","u"}.intersection(hashes):
        from review_retained_backdrop28 import verify as verify_retained
        result["retained_backdrop"] = verify_retained(checked,scene_labels(hashes))
    if "u" in hashes:
        from review_tile_depth28 import verify as verify_depth
        result["tile_depth"] = verify_depth(checked,scene_labels(hashes))
    if labels == "RWCET":
        from review_inline_text27 import verify as verify_inline
        result["inline_text"] = verify_inline(checked,hashes)
    if labels == "RWCAQ":
        from review_stylo_release import verify as verify_shadow
        result["shadow"] = verify_shadow(builds["spec"], checked, hashes)
    return result


if __name__ == "__main__":
    print(verify(read_zip(Path(sys.argv[1]))))
