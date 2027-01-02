"""Pinned source and compatibility groups shared by capture and offline replay."""
from preview28_release import REVISIONS28
from preview33_release import CURRENT_MAIN_LABELS, REVISIONS33

PREVIEW27_INPUTS = {
    "lock": "4f517b7f04943f0f39af36f09a3477c92d28217df380bd7a03535b6aa1a4a715",
    "resources": {
        "lists/easylist.txt": "5e7ce5b85bbead7c716f55c8ee1f56df58ad1c09c936efbd9ebc399dfa216552",
        "lists/easyprivacy.txt": "32dcf24e22c96b641ce7a18702334dd826151389bdc9f473cadc6e123985db58",
        "lists/README.txt": "49212ab986a2b4add8e0d14086d079a2dced69ca5b49f25efd24fc312fb9c6bb",
        "extensions/README.txt": "0a41613dbe48be6743218abd7189464657b809bcdf85568eaa8bc79a8393cfc2",
    },
}

PUBLISHED27 = {
    "tag": "v0.1.0-preview.27",
    "revision": "60d2606b1d9f82caa37f3301f97b9e381631c309",
    "asset": "sanderling-0.1.0-preview.27-linux-x64.tar.xz",
    "asset_id": 979937676,
    "archive_sha256": "f848af188b83b623ba66137fbc5e109a4f416e19c715bda5b4b19c9f55a293c5",
    "sha256": "06110d72f568674b10eead230aaa4b8e2bbd86a08eb3ceed2af0a52246205a3f",
    "checksums_sha256": "6a383d04e7d6c086aac8a2c5d993a62e88742394079aa5c7149597d0f6fac666"
}

REVISIONS = {
    **REVISIONS33,
    **REVISIONS28,
    "c": "018a4c53c593a3bd04607b425f0d28be27245e22",
    "S": "d93243f4207bdb5eec1b1006db56343eed6395af",
    "T": "406093a88db420361ed0da219e4d4bbefcdefbdd",
    "N": "ec20854a79b4d4df7a17783552354e2ffb9994a0",
    "P": "41ca73a73ae87d3b919bb46b777c7b45a6707378",
    "D": "cec0346fcba294b0bd430815aa52d6863a85bd40",
    "L": "d9ed5e6977df00fe94768c5c070dfd92670c1115",
    "U": "7b8d213285bc182a6ee864bac5a1eee9e66327d5",
    "I": "8242efbf64fc7d8db7f30b94f8d2efa6f6ff19f6",
    "G": "33b8a90bf1505937a6e4de63f547d1e0e1d196bd",
    "C": PUBLISHED27["revision"],
    "Q": "ccbc3310fec76f4492c25bbbd65f2717c1bc7b1f",
    "E": "9b0a91640b2799a2930e94f52d353e6ca477ba76",
    "A": "dd8edb8c20e4f30c2d035167d7db294645b5600c",
    "Z": "106361c387ee038aa06339f42010da6879d7ff9a",
    "W": "5ad306456edb9e5407ea2d3be5456102018d737c",
    "V": "bc814c5513e34ce88f1eb15756bf1b88374352f0",
    "Y": "0ec50c8dbf697ed7217f7ac93bbfc2d237360130",
    "M": "8453966391d52a7aafa4d0ebf46041f6ee1e96cd",
    "J": "93504c0422a164781e94bbc0ab24260437c03978",
    "B": "408d052aad60d2ec8a91c783dad8cebb9dd78bc9",
    "F": "7cd6f7f30d186ba2ce2f9b0d5b4fff36229a8a7f",
    "K": "25df171fc9c3be3d6584560b3f9431cf8f40365b",
    "H": "c25b272b27225e622302891c704461ec8df175fd",
}

PREVIEW27_LABELS = frozenset("YMJBFKH")


def release_name(label):
    if label in CURRENT_MAIN_LABELS:
        return "main at cd9c1dce"
    if label == "3":
        return "shipped Preview 33"
    if label in REVISIONS33:
        return "main at c7c8cb55"
    if label in REVISIONS28:
        return "published Preview 28"
    if label in ("C", "Z", "A", "E", "Q", "G", "I", "U", "L", "P", "D", "N", "T", "S", "c"):
        return "final Preview 27"
    return "initial Preview 27" if label in PREVIEW27_LABELS else "Preview 25"


def stocks(labels):
    names={"25":"R"}
    if "3" in labels:
        names["33-shipped"] = "3"
    if "0" in labels:
        names["33-main"] = "0"
    if "n" in labels:
        names["33-current-main"] = "n"
    if "Y" in labels:
        names["27" if "Z" not in labels else "27-initial"]="Y"
    if "C" in labels:
        names["27-shipped"] = "C"
    elif "Z" in labels:
        names["27-final"]="Z"
    if "8" in labels:
        names["28-shipped"] = "8"
    return names


def stock_pairs(labels):
    refs=list(stocks(labels).values())
    return [(trial,base) for i,trial in enumerate(refs) for base in refs[:i]]


def exact_references(labels):
    if "3" in labels:
        check_labels = set(REVISIONS33) | {"R", "W"}
        if not labels.startswith("RW3") or set(labels) - check_labels or len(set(labels)) != len(labels):
            raise ValueError("Unrecognized Preview 33 comparison "+labels)
        pairs = {"W": "R", **{k: ("n" if k in CURRENT_MAIN_LABELS else "0") for k in labels
                              if k in REVISIONS33 and k not in "03n"}}
        if not set(pairs.values()) <= set(labels):
            raise ValueError("Missing source-matched control")
        return pairs
    if "8" in labels:
        controls = {"W": "R", "E": "C", **{k: "8" for k in REVISIONS28 if k != "8"}}
        required = {k: controls[k] for k in labels if k not in "RC8" and k in controls}
        if (not labels.startswith("RW") or len(set(labels)) != len(labels) or
                any(k not in "RC8" and k not in controls for k in labels) or
                any(v not in labels for v in required.values())):
            raise ValueError("Unrecognized Preview 28 comparison "+labels)
        return required
    if labels == "RWYMZ":
        return {"W":"R", "M":"Y"}
    if labels in ("RWCZAE", "RWCAQ", "RWCEG", "RWCEI", "RWCEU", "RWCEL", "RWCEP", "RWCED", "RWCEN", "RWCET", "RWCES", "RWCEc"):
        return {key: ("R" if key == "W" else "C") for key in labels if key not in "RC"}
    if labels == "RWZAQ":
        return {"W":"R", "A":"Z", "Q":"Z"}
    if labels == "RWZAE":
        return {"W":"R", "A":"Z", "E":"Z"}
    if labels == "RWZA":
        return {"W":"R", "A":"Z"}
    if labels == "RWVY":
        return {"W": "R", "V": "R"}
    if labels in ("RWYM", "RWYMJ", "RWYMB", "RWYMF", "RWYMK", "RWYMH"):
        return {key: ("R" if key == "W" else "Y") for key in labels if key not in "RY"}
    raise ValueError(f"Unrecognized browser study order {labels}")


def cases_digest(labels):
    if ";" in labels:
        return "30bb72a9f052cd1accc55f2c43dccc88cc31295361e44332d7b21554fbfe9178"
    if "," in labels:
        return "3a0deb21dcce74c5e995435e12290e4f97a959f12d6639ae747da5e95e97c7ce"
    if ")" in labels:
        return "2ba93fbd4c98f2fecaad53533673c8be653084f1ae473572111b7a0be7cf7e6c"
    if "(" in labels:
        return "981c2ac43f1325e93f99ab7c391db0d096a326ce18c9c6bf3483721fd615112f"
    if "]" in labels:
        return "d0d6d3f44d77b9ba7050a045adde3f367139b5d2ca0766a1cbc0084aea926f7f"
    if "[" in labels:
        return "a305de4e08529a99e7d20ec75a39c206b7bc294d5f1a0df81ed4b1c29f4aeafb"
    if "}" in labels:
        return "06b893a627e08e91b3c5e60840e5c087876dee2f6153634e2cd83bdab27d7586"
    if "{" in labels:
        return "429d9ca2cf6dfdfe3dd5da6c91af272120e6d4ac70faf7463cc81f92eddeeba0"
    if "-" in labels:
        return "f1c938862486b4932f4ea473836be6cde1951db7d08bc0300924c96be4cd428e"
    if "&" in labels:
        return "cc549e94f4810f414980a5a81e3e026002a540d6da5b23fdc5975c3f580c4c9d"
    if "%" in labels:
        return "7454ca056bf7da96adc12e4833c505fccd94baaf87303a3c4f2bfad60da044aa"
    if "^" in labels:
        return "8436d238c405d1ca73b77c9959d79fecae68e0ab6d171bb601de8b8dd9c404bb"
    if "!" in labels:
        return "98f738115153e96f26556d024da06a48ba8464c813278adb229b43e09c6bf055"
    if "k" in labels:
        return "2f02d1696f7f590ce2584bf3895c89fdd304c6275bba62710338b8834df66908"
    if "f" in labels:
        return "8952fc8239128cb7e31b550825f6ce723ce39657854524f48dc4c79935f8d26b"
    if "t" in labels:
        return "eac5db92988b30639d7a772550d691e34bb34af292d05bb2c7bf9d6bc177a68d"
    if "q" in labels:
        return "220ead0b25b135bc47c1ac518c74f6364e019ad3a5e1162dcdd0718438d9e797"
    if "d" in labels:
        return "2f02d1696f7f590ce2584bf3895c89fdd304c6275bba62710338b8834df66908"
    if "o" in labels:
        return "a51af4702cf0a4e080fc4325264af0abd1c746b97f149336f95df8e0ef92e8ea"
    if "j" in labels:
        return "ef74b0a404010d3be2306128898119b68775daaf4dd5a36ad0df13955c729058"
    if "h" in labels:
        return "97d7a37d89325c9954df0717c84802099ee9dc05a56e423494c423250bf8192b"
    if "b" in labels:
        return "ee9b6eeed10e928a7c8dc1398b78a7ced908bc741a7ef84dacb8409bf0fb2da1"
    if "c" in labels:
        return "eac5db92988b30639d7a772550d691e34bb34af292d05bb2c7bf9d6bc177a68d"
    if "S" in labels or "s" in labels:
        return "2345e1bfb356a62ccc97fa38bd8e1556996d9bcac0eefedac20ce2df8206a988"
    if "N" in labels:
        return "439e0209b903098463a6664ae37047449724b59d0025388c5b1073afbe7b88c9"
    if "P" in labels:
        return "a1429e4148c686043f9ee28c8ee71acdeee3bbda84547799b425f753ea5a272c"
    if "D" in labels:
        return "2f02d1696f7f590ce2584bf3895c89fdd304c6275bba62710338b8834df66908"
    if "L" in labels:
        return "caaab8108ef13e98c8cc232839133d6767d76f2391a7b436929ede3260211764"
    if "U" in labels:
        return "cbc892e020a32ed7cf1e28be2ee123eaa4060c2e7422cd4d61904df7d7723cfb"
    if "I" in labels:
        return "c662c31edc9372f90385092687fd3df7f3bccbfb4a6bfc67c8c7d00572288e42"
    if "G" in labels:
        return "9f6b5c32e1e7ed4acb98dc76d4ac7755b47f89031212f918ab0cf2027666a5c5"
    if "H" in labels:
        return "ef5686654107f487b53cb5cae95efcb68e72997a2673423e3bcf6d2019a86438"
    if "K" in labels:
        return "4c3b8e6e513a7910c2361a1451ae7404e1567753a72236afc73614eec5ffb1fd"
    if "J" in labels:
        return "40d6803647484d1cf412766caa3046cf4ed12ad4967bab252c1b65cdc3091930"
    return "1ffb42ef0b43f2ebb96ea61d73196d538dc98da22a4b1d90745d87971f4b4faf"
