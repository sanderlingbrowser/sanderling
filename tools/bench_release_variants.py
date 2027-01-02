"""Measure locked Linux binaries on independent hosted VMs using the standard browser drivers."""
import argparse
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys

from preview27_cohorts import PREVIEW27_INPUTS, PUBLISHED27
from preview28_release import PREVIEW28_INPUTS, PUBLISHED28, REVISIONS28, verify_metadata
from preview33_release import PREVIEW33_INPUTS, PUBLISHED33, REVISIONS33, verify_metadata as verify_metadata33
from preview33_release import FILTER_IMAGE_PATH, FILTER_TEXT_PATHS, verify_filter_image

import bench_engine
import bench_images
import bench_shapes
import bench_speedometer
import bench_targeted
from review_combined_calls import check, check_page


OUT = Path("results")
RELEASE = "sanderling-0.1.0-preview.25-linux-x64.tar.xz"
RELEASE_SHA = "caf26c3413da9a7a10f5637a0e47ad2d321b7e9c5ee84053a7aefe9c574f4f7e"
STOCK = "2d64689924ac3515ffa772636fa3f5c1041e682397dc2bf839565459b049cf79"
PR_CONTROLS = {
    "45c4b10be6f8ce4ddcad5684e91c78c9f7a8ad81": "a7205d81debfd2a96c7b0b5b8265705b32691c3393979b09f82a7f417dc0348c",
    "5ad306456edb9e5407ea2d3be5456102018d737c": "3950059e83441a9f2bad4223b75efb2b973ddc3117cc8ac8a24eca77f0b045c6",
}


PREVIEW25_LOCK = "3f4032871a251642411c4dbbe04a54a7be7439e48a71830e233b6b695656b13e"
RELEASE_INPUTS = {
    **{sha: PREVIEW33_INPUTS for sha in REVISIONS33.values()},
    **{sha: PREVIEW28_INPUTS for sha in REVISIONS28.values()},
    "018a4c53c593a3bd04607b425f0d28be27245e22": PREVIEW27_INPUTS,
    "d93243f4207bdb5eec1b1006db56343eed6395af": PREVIEW27_INPUTS,
    "406093a88db420361ed0da219e4d4bbefcdefbdd": PREVIEW27_INPUTS,
    "ec20854a79b4d4df7a17783552354e2ffb9994a0": PREVIEW27_INPUTS,
    "41ca73a73ae87d3b919bb46b777c7b45a6707378": PREVIEW27_INPUTS,
    "cec0346fcba294b0bd430815aa52d6863a85bd40": PREVIEW27_INPUTS,
    "d9ed5e6977df00fe94768c5c070dfd92670c1115": PREVIEW27_INPUTS,
    "7b8d213285bc182a6ee864bac5a1eee9e66327d5": PREVIEW27_INPUTS,
    "8242efbf64fc7d8db7f30b94f8d2efa6f6ff19f6": PREVIEW27_INPUTS,
    "33b8a90bf1505937a6e4de63f547d1e0e1d196bd": PREVIEW27_INPUTS,
    "ccbc3310fec76f4492c25bbbd65f2717c1bc7b1f": PREVIEW27_INPUTS,
    "9b0a91640b2799a2930e94f52d353e6ca477ba76": PREVIEW27_INPUTS,
    "dd8edb8c20e4f30c2d035167d7db294645b5600c": PREVIEW27_INPUTS,
    "106361c387ee038aa06339f42010da6879d7ff9a": PREVIEW27_INPUTS,
    "0ec50c8dbf697ed7217f7ac93bbfc2d237360130": PREVIEW27_INPUTS,
    "8453966391d52a7aafa4d0ebf46041f6ee1e96cd": PREVIEW27_INPUTS,
    "c25b272b27225e622302891c704461ec8df175fd": PREVIEW27_INPUTS,
    "25df171fc9c3be3d6584560b3f9431cf8f40365b": PREVIEW27_INPUTS,
    "7cd6f7f30d186ba2ce2f9b0d5b4fff36229a8a7f": PREVIEW27_INPUTS,
    "408d052aad60d2ec8a91c783dad8cebb9dd78bc9": PREVIEW27_INPUTS,
    "93504c0422a164781e94bbc0ab24260437c03978": PREVIEW27_INPUTS,
}


def digest(path):
    with path.open("rb") as stream:
        return file_digest(stream, "sha256").hexdigest()


def filter_record(exe, files, source):
    path = exe.parent / FILTER_IMAGE_PATH
    with path.open("rb") as image, exe.open("rb") as elf:
        header = image.read(72)
        elf.seek(-48, 2)
        seal = sha256(header).digest()
        check(header[:8] == b"SLRULE1\0" and header[40:] == file_digest(image, "sha256").digest()
              and elf.read(48) == b"SanderlingRules1"+seal and seal.hex() == source["filter_image"]["seal"],
              "Staged browser and filter image seal differ")
    return {"bytes": path.stat().st_size, "seal": seal.hex(), "files": files}


def save(path, obj):
    path.write_text(json.dumps(obj, indent=2) + "\n", encoding="utf8")


def published_release(source, label):
    pin, inputs, version = {"3": (PUBLISHED33, PREVIEW33_INPUTS, "33"),
                            "8": (PUBLISHED28, PREVIEW28_INPUTS, "28"),
                            "C": (PUBLISHED27, PREVIEW27_INPUTS, "27")}[label]
    check(source == pin, "Wrong published package")
    directory = Path("release"+version)
    directory.mkdir()
    if label in ("3", "8"):
        metadata = json.loads(subprocess.check_output(["gh","api","repos/sanderlingbrowser/sanderling/releases/tags/"+source["tag"]]))
        (verify_metadata33 if label == "3" else verify_metadata)(metadata)
        save(OUT / (label+"-github-release.json"),metadata)
    url = "https://github.com/sanderlingbrowser/sanderling/releases/download/" + source["tag"] + "/"
    archive = directory / source["asset"]
    checksums = OUT / (label+"-SHA256SUMS.txt")
    for destination, name, expected in (
        (archive, source["asset"], source["archive_sha256"]),
        (checksums, "SHA256SUMS.txt", source["checksums_sha256"]),
    ):
        subprocess.run(["curl", "-fsSL", "--retry", "3", url + name, "-o", destination], check=True)
        check(digest(destination) == expected, "Published asset digest: " + name)
    entry = [source["archive_sha256"], source["asset"]]
    check(entry in [line.split() for line in checksums.read_text().splitlines()], "Release checksum entry")
    subprocess.run(["tar", "-xJf", archive, "-C", directory], check=True)
    binary, = [p for p in directory.rglob("sanderling") if p.is_file()]
    check(digest(binary) == source["sha256"], "Published executable checksum")
    resources = {name: digest(binary.parent / name) for name in inputs["resources"]}
    check(resources == inputs["resources"], "Published runtime resources")
    save(OUT / (label+"-release.json"), dict(source=source, resources=resources))
    return binary


def stage_binaries(spec, apps):
    release = Path("release")
    release.mkdir()
    url = f"https://github.com/sanderlingbrowser/sanderling/releases/download/v0.1.0-preview.25/{RELEASE}"
    subprocess.run(["curl", "-fsSL", "--retry", "3", url, "-o", RELEASE], check=True)
    check(digest(Path(RELEASE)) == RELEASE_SHA, "Unexpected release archive")
    subprocess.run(["tar", "-xJf", RELEASE, "-C", release], check=True)
    stock, = [p for p in release.rglob("sanderling") if p.is_file()]
    check(digest(stock) == STOCK, "Unexpected released executable")
    hashes = {}
    filter_images = {}
    for label, exe in apps.items():
        exe.parent.mkdir(parents=True)
        release_inputs = {}
        binary = stock
        resource_root = stock.parent
        if label in ("C","8","3"):
            binary = published_release(spec["builds"][label],label)
            resource_root = binary.parent
            release_inputs = RELEASE_INPUTS.get(spec["builds"][label]["revision"], PREVIEW27_INPUTS)
        elif label != "R":
            data = spec["builds"][label]
            src = Path("inputs") / label
            if "filter_image" in data:
                metadata = json.loads(subprocess.check_output(
                    ["gh","api",f"repos/sanderlingbrowser/sanderling/actions/artifacts/{data['archive_id']}"]))
                check(not metadata["expired"] and metadata["name"] == data["artifact"] and
                      metadata["workflow_run"]["id"] == data["run"] and
                      metadata["digest"] == "sha256:"+data["archive_sha256"], "Filter package archive identity")
                save(OUT / (label+"-archive.json"), metadata)
            subprocess.run(["gh", "run", "download", str(data["run"]), "-R",
                            "sanderlingbrowser/sanderling", "-n", data["artifact"], "-D", src], check=True)
            binary = src / "sanderling"
            check((src / "revision.txt").read_text().strip() == data["revision"], f"Source mismatch {label}")
            first = (src / "builds.sha256").read_text().splitlines()[0].split()
            check(first == [digest(binary), "sanderling"], f"Build manifest mismatch {label}")
            if "sha256" in data:
                check(digest(binary) == data["sha256"], f"Candidate binary mismatch {label}")
            if label == "W":
                check(digest(binary) == PR_CONTROLS.get(data["revision"]), "Unexpected PR control")
            for name in ("inputs.sha256", "rust.txt", "builds.sha256", "revision.txt"):
                shutil.copyfile(src / name, OUT / f"{label}-{name}")
            if (src / "selected-profile.sha256").is_file():
                shutil.copyfile(src / "selected-profile.sha256", OUT / f"{label}-selected-profile.sha256")
            check("09a4ad6b65feb4e363c5625faf96a1e53db026b5" in (src / "rust.txt").read_text(),
                  f"Compiler revision differs for {label}")
            release_inputs = RELEASE_INPUTS.get(data["revision"], {})
            if label in REVISIONS33:
                resource_root = apps["3"].parent
                check(data["revision"] == REVISIONS33[label] and resource_root.is_dir() and
                      [PREVIEW33_INPUTS["profile"], "packaging/profile/often.profdata.xz"] in
                      [r.split() for r in (src/"inputs.sha256").read_text().splitlines()], "Preview 33 build inputs")
            if label in REVISIONS28:
                resource_root = apps["8"].parent
                check(data["revision"] == REVISIONS28[label] and resource_root.is_dir() and
                      [PREVIEW28_INPUTS["profile"],"packaging/profile/often.profdata.xz"] in
                      [r.split() for r in (src/"inputs.sha256").read_text().splitlines()], "Preview 28 profile or resource base")
            check((src / "inputs.sha256").read_text().splitlines()[0].split() ==
                  [release_inputs.get("lock", PREVIEW25_LOCK), "Cargo.lock"],
                  f"Dependency lock differs for {label}")
        shutil.copyfile(binary, exe)
        exe.chmod(0o755)
        for item in ("lists", "extensions"):
            if (resource_root / item).is_dir():
                shutil.copytree(resource_root / item, exe.parent / item)
        for relative, expected in release_inputs.get("resources", {}).items():
            check(digest(exe.parent / relative) == expected, f"Resource mismatch for {label}: {relative}")
        hashes[label] = digest(exe)
        data = spec["builds"].get(label, {})
        image_path = exe.parent / FILTER_IMAGE_PATH
        check(not image_path.exists(), f"Unexpected compiled filter image in base resources for {label}")
        filter_images[label] = None
        if "filter_image" in data:
            check(label in REVISIONS33 and data["revision"] == REVISIONS33[label], "Unpinned filter build")
            for name in FILTER_TEXT_PATHS:
                check(digest(src / name) == digest(exe.parent / name), f"Packaged filter input differs: {name}")
            shutil.copyfile(src / FILTER_IMAGE_PATH, image_path)
            receipt = src / "filter-image.sha256"
            observed = {name: digest(exe.parent / name) for name in (*FILTER_TEXT_PATHS, FILTER_IMAGE_PATH)}
            observed["sanderling"] = hashes[label]
            record = filter_record(exe, observed, data)
            verify_filter_image(data, hashes[label], receipt.read_bytes(), record)
            shutil.copyfile(receipt, OUT / f"{label}-filter-image.sha256")
            filter_images[label] = record
    if any(filter_images.values()):
        save(OUT / "filter-images.json", filter_images)
    check(len(set(hashes.values())) == len(hashes), "Duplicate executable in cohort")
    save(Path("engines") / "hashes.json", hashes)
    save(OUT / "builds.json", dict(spec=spec, hashes=hashes, release_sha256=RELEASE_SHA))


def compositor_checks(apps):
    from review_compositor28 import capture as capture_compositor, scene_labels
    if scene_labels(apps):
        capture_compositor(apps)
    if {"v","u"}.intersection(apps):
        from review_retained_backdrop28 import capture as capture_retained
        capture_retained(apps)
    if "u" in apps:
        from review_tile_depth28 import capture as capture_depth
        capture_depth(apps)


def prepare(spec, apps):
    stage_binaries(spec, apps)
    compositor_checks(apps)
    if list(apps) == list("RWCET"):
        from review_inline_text27 import capture as capture_inline
        capture_inline(apps)
    if list(apps) == list("RWCAQ"):
        from review_stylo_release import capture
        capture(spec, apps)
    within_release = spec.get("preview27_parity", False)
    if spec.get("servo_parity") and not within_release:
        from bench_servo_parity import compare
        compare(apps)
    bench_shapes.CASES.extend([("j8-keys-length.js", "keys length ok"), ("j8-numeric-names.js", "numeric names ok")])
    bench_shapes.CASES.extend(spec.get("cases", []))
    bench_shapes.SNAPSHOTS.extend(spec.get("snapshots", []))
    save(OUT / "cases.json", bench_shapes.CASES)
    if within_release:
        from preview27_parity import prepare as verify_by_release
        return verify_by_release(spec, apps)
    bench_targeted.compare(apps, rgb=True)
    bench_shapes.verify_apps(apps)
    bench_images.compare(apps)


def measure(spec, apps, block):
    hashes = json.loads(Path("engines/hashes.json").read_text())
    check(hashes == {k: digest(v) for k, v in apps.items()}, "Transferred executables differ")
    check(hashes["R"] == STOCK and hashes["W"] == PR_CONTROLS.get(spec["builds"]["W"]["revision"]), "Control executables differ")
    if any("filter_image" in source for source in spec["builds"].values()):
        images = {}
        for label, exe in apps.items():
            source = spec["builds"].get(label, {})
            image = exe.parent / FILTER_IMAGE_PATH
            texts = {name: digest(exe.parent / name) for name in FILTER_TEXT_PATHS}
            if "filter_image" in source:
                texts.update({"sanderling": hashes[label], FILTER_IMAGE_PATH: digest(image)})
                images[label] = filter_record(exe, texts, source)
            else:
                check(not image.exists(), f"Compiled filters in control {label}")
                images[label] = None
        save(OUT / "filter-images.json", images)
    keys = list(apps)
    save(OUT / "job.json", dict(block=block, sha=os.environ["GITHUB_SHA"], host=socket.gethostname(),
         image=os.environ["ImageVersion"], run=os.environ["GITHUB_RUN_ID"], hashes=hashes, spec=spec))
    (OUT / "cpu.txt").write_bytes(subprocess.check_output(["lscpu"]))
    if block.startswith("speed-"):
        host = int(block.split("-")[1])
        # Williams orders balance both position and carryover. Reverse on the same machine.
        count = len(keys)
        offsets = [0] + [(i+1)//2 if i % 2 else count-i//2 for i in range(1, count)]
        labels = [keys[(host + i) % count] for i in offsets]
        ordered = []
        for lap, order in enumerate((labels, labels[::-1])):
            for k in order:
                folder = OUT / f"round-{lap+1}-{k}"
                bench_speedometer.run(apps[k], Path("benchmark"), folder)
                score = json.loads((folder / "score.json").read_text())
                check(score["sha256"] == hashes[k] and score["viewport"] == [1280, 900, 1] and
                      score["revision"] == bench_speedometer.REVISION, f"Unexpected scored inputs {k}")
                ordered.append(dict(lap=lap, label=k, score=score["score"]))
                save(OUT / "order.json", ordered)
    else:
        page, host = block.split("-")
        count = {"pricing": 60, "reports": 40}[page]
        offset = int(host) % len(keys)
        order = keys[offset:] + keys[:offset]
        data = OUT / (page + ".jsonl")
        bench_engine.compare({k: (apps[k], {}) for k in order}, count, data, page_name=page)
        check_page({data.name: data.read_bytes()}, page, socket.gethostname(), "".join(order))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("spec", type=Path)
    parser.add_argument("block")
    args = parser.parse_args()
    check(sys.platform == "linux" and os.getenv("RUNNER_ENVIRONMENT") == "github-hosted", "Hosted Linux only")
    spec = json.loads(args.spec.read_text())
    apps = {k: Path("engines") / k / "sanderling" for k in ["R", *spec["builds"]]}
    OUT.mkdir(exist_ok=True)
    if args.block == "prepare":
        prepare(spec, apps)
    elif args.block == "compositor-parity":
        stage_binaries(spec, apps)
        compositor_checks(apps)
    elif args.block == "servo-parity":
        from bench_servo_parity import compare
        stage_binaries(spec, apps)
        compare(apps, strict=False)
    else:
        measure(spec, apps, args.block)
