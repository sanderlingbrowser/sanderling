"""Source, release assets and native build inputs for the PR 9 merge comparison."""
from hashlib import sha256

from review_combined_calls import check, parse
from preview28_release import PREVIEW28_INPUTS

PUBLISHED33 = {
    "tag": "v0.1.0-preview.33",
    "revision": "e67034cf5ce1c70aa956dec955122d30c4c7eb5c",
    "asset": "sanderling-0.1.0-preview.33-linux-x64.tar.xz",
    "asset_id": 987553547,
    "archive_sha256": "52c6e0e3d5a2fd4d1a1a4ea3019d588ba6e9ebccd514b5545a5f44babd52368f",
    "sha256": "15c88771a7751cea666f944a4a5e81a75e6630afba2b104617c286f77e4de0d9",
    "checksums_sha256": "ef65fca58019a3526ee503c98f4b231035ba8aeada6361c91b3be376d741699d",
}
PREVIEW33_INPUTS = {
    "lock": "55ddc4f8201d9e8909f1c6b31691c93ce6980593a42e5e1a3d0e02be7a9601af",
    "profile": "570aac9e89838b72dc7472216a6597bfc586f5b1d7b31a3e8d74afe0653b0d51",
    "resources": PREVIEW28_INPUTS["resources"],
}
FILTER_IMAGE_PATH = "lists/compiled-v1.bin"
FILTER_TEXT_PATHS = ("lists/easylist.txt", "lists/easyprivacy.txt")


def verify_filter_image(source, binary, manifest, observed):
    image = source["filter_image"]
    check(source["sha256"] == binary and len(image["sha256"]) == 64 and image["bytes"] > 0,
          "Invalid compiled-filter package pin")
    files = {path: PREVIEW33_INPUTS["resources"][path] for path in FILTER_TEXT_PATHS}
    files.update({"sanderling": binary, FILTER_IMAGE_PATH: image["sha256"]})
    rows = [line.split() for line in manifest.decode("ascii").splitlines()]
    check(sorted(rows) == sorted([value, path] for path, value in files.items()) and
          observed == {"bytes": image["bytes"], "seal": image["seal"], "files": files},
          "Compiled filter image or its source inputs differ")


REVISIONS33 = {
    ";": "5c91c81605473a7e04cefaab649ec891e25ad4b3",
    ",": "501baccf91a17ee2a180b2bfbdbdfe0ddc2c00f0",
    ")": "170743ec298c4beb7e69db9164181dd4500f2683",
    "(": "3334d2d841590006072028e72b0426dfcb011815",
    "]": "f4dd469808f1772f008d60ae331d4b0b45b645da",
    "[": "472b06c69460b03c77a2ad0d2c88f76929bf1a2c",
    "}": "90cb653cada6fd4def78af5cf6b345b546c67750",
    "{": "dc2930fe09e2e50e0d48304d973e8e6dfdf3e859",
    "-": "d36c7cf50ab0eadad0db7a84943a40ac4b703279",
    "@": "ab78daef3f912a43a65c4b240ba32f567aae01fc",
    "#": "a56fca46e6f798392681f037c9d592db17905225",
    "&": "81c223fbeaa55adc6fbc4f1a35da9b2accf82df6",
    "%": "d4270d57c0a9f8d58529a6982aceaf3c03a9c487",
    "^": "914f7008652503fa6a5fa9525a55a9e006b48c94",
    "!": "f06edc8ab8829fcba8b28f6bb455a6ae63068ebb",
    "~": "3d096012ea23faaaaaa32c64081aa1577f1cc3d9",
    "=": "d28cb123b664d03b5e10cfb15fb4de383571714f",
    "_": "4718ab0cd35b6c95b354b792460b8c771018e6a8",
    "+": "3d5e7fad2d2bdf5f08c33cf9f4983fd103e47190",
    "r": "14d5b19abee33c7924433beac6fa9a733471020a",
    "i": "ca73d742a269f540bfb250790c11bf6b3ba94d6a",
    "p": "3d91e2f968285672b9b14392797fe86fd903f285",
    "n": "cd9c1dced26bc4ebd3f81c231afc020aa1553178",
    "w": "b08327506642d3d891971f9bded46a93bb29f0c3",
    "a": "e7f9060dfab9c86a7d6d5be956e9946bfef52e42",
    "y": "ef17b04355d86a52d38dcb531d4f912fd917c7dc",
    "x": "b094b0e3d63f5ca8dbfb8cd0765787b3b29c6a5c",
    "z": "4826689ef2ad1128538e965518b45b15c0b1fc34",
    "O": "ed9708e776a0eeb71cdc7ce7a7ed3b3972124dde",
    "1": "03c75cef68563517104c413c90b3af34ae44c05b",
    "2": "1a92267a4cb2fba8fd3f2c3474270c7162df8622",
    "9": "176ee9b10157e121bdc48addb83de8f5853bc3fe",
    "7": "5ba3588eaae82416fd8b347580e42e805691a6ba",
    "6": "ad24ad878011f889d6093a37dfe022f51ead55a3",
    "5": "1a046504445fa5c5a39390742310899562b185fc",
    "4": "84c0848d2227b0e2e91da464c8b3f98ac490f205",
    "3": PUBLISHED33["revision"],
    "0": "c7c8cb551d60ea53be5d2e0e5adff9bd6ed862bd",
    "X": "1ad955cee212ed056e0666e54e1c7f52713c2bf2",
}
LINUX_PROFILES = {
    "a": "3dc26160db332153f8a411c10d9668c2c80dbeb7a59b93bbbd2e4069ba0f89e1",
    "y": "3dc26160db332153f8a411c10d9668c2c80dbeb7a59b93bbbd2e4069ba0f89e1",
    "z": "3dc26160db332153f8a411c10d9668c2c80dbeb7a59b93bbbd2e4069ba0f89e1",
    "1": "3dc26160db332153f8a411c10d9668c2c80dbeb7a59b93bbbd2e4069ba0f89e1",
    "2": "3dc26160db332153f8a411c10d9668c2c80dbeb7a59b93bbbd2e4069ba0f89e1",
    "9": "3dc26160db332153f8a411c10d9668c2c80dbeb7a59b93bbbd2e4069ba0f89e1",
    "7": "3dc26160db332153f8a411c10d9668c2c80dbeb7a59b93bbbd2e4069ba0f89e1",
    "6": "1ca3828cacafa4365d47deb77a48aa49149576f414e1c57154c32ccfa284128d",
    "5": "3dc26160db332153f8a411c10d9668c2c80dbeb7a59b93bbbd2e4069ba0f89e1",
    "4": "3dc26160db332153f8a411c10d9668c2c80dbeb7a59b93bbbd2e4069ba0f89e1",
    "X": "3dc26160db332153f8a411c10d9668c2c80dbeb7a59b93bbbd2e4069ba0f89e1",
}

# Independent final confirmation uses this unmodified main as its source control.
CURRENT_MAIN_LABELS = frozenset({"n","i","p","r","_","+","=","~","!","^","%","&","#","@","-","{","}","[","]","(",")",",",";"})


def verify_metadata(metadata):
    check(metadata["id"] == 507223795 and metadata["tag_name"] == PUBLISHED33["tag"] and
          metadata["target_commitish"] == PUBLISHED33["revision"] and not metadata["draft"],
          "Preview 33 release identity")
    for name, asset_id, size, digest in (
        (PUBLISHED33["asset"], 987553547, 57502284, PUBLISHED33["archive_sha256"]),
        ("SHA256SUMS.txt", 987553535, 2219, PUBLISHED33["checksums_sha256"]),
    ):
        asset, = (a for a in metadata["assets"] if a["name"] == name)
        check(asset["id"] == asset_id and asset["size"] == size and asset["digest"] == "sha256:" + digest
              and asset["state"] == "uploaded", "Preview 33 release asset identity")


def verify_receipts(receipts, builds):
    verify_metadata(parse(receipts["3-github-release.json"]))
    manifest = receipts["3-SHA256SUMS.txt"]
    check(sha256(manifest).hexdigest() == PUBLISHED33["checksums_sha256"] and
          [PUBLISHED33["archive_sha256"], PUBLISHED33["asset"]] in [r.split() for r in manifest.decode().splitlines()],
          "Preview 33 checksum entry")
    check(builds["spec"]["builds"]["3"] == PUBLISHED33 and builds["hashes"]["3"] == PUBLISHED33["sha256"]
          and parse(receipts["3-release.json"]) == dict(source=PUBLISHED33, resources=PREVIEW33_INPUTS["resources"]),
          "Preview 33 shipped browser and data")
    images = {k: v for k, v in builds["spec"]["builds"].items() if "filter_image" in v}
    if images:
        staged = parse(receipts["filter-images.json"])
        check(set(staged) == set(builds["hashes"]), "Missing staged filter checks")
        for label, image in staged.items():
            if label in images:
                archive = parse(receipts[label+"-archive.json"])
                source = images[label]
                check(archive["id"] == source["archive_id"] and archive["name"] == source["artifact"] and
                      archive["digest"] == "sha256:"+source["archive_sha256"] and
                      archive["workflow_run"]["id"] == source["run"] and not archive["expired"],
                      "Filter package build archive differs")
                verify_filter_image(images[label], builds["hashes"][label],
                                    receipts[label+"-filter-image.sha256"], image)
            else:
                check(image is None, "Unexpected compiled filters in a control")
    for label in set(builds["hashes"]) & (REVISIONS33.keys() - {"3"}):
        inputs = [line.split() for line in receipts[label+"-inputs.sha256"].decode().splitlines()]
        check([PREVIEW33_INPUTS["lock"], "Cargo.lock"] in inputs and
              [PREVIEW33_INPUTS["profile"], "packaging/profile/often.profdata.xz"] in inputs and
              builds["spec"]["builds"][label]["revision"] == REVISIONS33[label] ==
              receipts[label+"-revision.txt"].decode().strip() and
              receipts[label+"-builds.sha256"].decode().split() == [builds["hashes"][label], "sanderling"],
              "Preview 33 candidate provenance "+label)
        if label in LINUX_PROFILES:
            selected = receipts[label+"-selected-profile.sha256"].decode().splitlines()
            check(selected[0].split() == [LINUX_PROFILES[label], "packaging/profile/linux.profdata.xz"],
                  "Selected native profile "+label)
