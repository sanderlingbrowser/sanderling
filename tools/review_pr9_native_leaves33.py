"""Look up both browsers' sampled script leaves, after validating the measured ELF sections."""
from bisect import bisect_left
from collections import Counter, defaultdict
import csv
import gzip
import hashlib
import json
import lzma
from pathlib import Path, PurePosixPath
import re
import sys
from zipfile import ZipFile

from profile_pr9_navigation33 import MAP, PERIOD, SAMPLE

NAV = "4cc883020237cae7f8b322bfd9fe16d99053e7ae140f5515e81715cbcb4ec3b1"
WEXE = "3950059e83441a9f2bad4223b75efb2b973ddc3117cc8ac8a24eca77f0b045c6"
WTEXT = "6f0f44659c9808c60e9a1abf768732d1662cc7399dab77ad9eb6778f00ea3d37"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def matches(data, addresses, demangled, gate=None):
    pcs = sorted(addresses)
    hits = defaultdict(set)
    for line in lzma.decompress(data).decode(errors="replace").splitlines():
        row = line.split(maxsplit=3)
        if len(row) != 4 or row[2] not in ("t", "T", "w", "W"):
            continue
        start, size = int(row[0], 16), int(row[1], 16)
        first, end = bisect_left(pcs,start), bisect_left(pcs,start+size)
        if first == end: continue
        verified = gate is None or gate(start,size)
        for i in range(first, end):
            raw = row[3].strip()
            name = demangled[raw] if demangled is not None else raw
            # rustc puts a build-specific disambiguator after each crate name.
            name = re.sub(r"\[[0-9a-f]{16}\]|::h[0-9a-f]{16}$", "", name)
            hits[pcs[i]].add((start,size,name if verified else ""))
    return {pc: next(iter(rows))[2] for pc,rows in hits.items() if len(rows) == 1 and next(iter(rows))[2]}


def group(name):
    lower = name.lower()
    if name.startswith("["): return name
    if "::json::" in lower: return "JSON"
    if any(x in lower for x in ("regexp","regex::","regress::")): return "regular expressions"
    if "j8executor::interp::" in lower: return "interpreter dispatch"
    if "j8executor" in lower: return "other JS executor"
    if "j8builtins" in lower: return "other JS builtins"
    if "j8framework" in lower: return "other JS runtime"
    if any(x in lower for x in ("j8gc","::gc::","allocator","malloc","::alloc::")): return "allocation or GC"
    if "j8compiler" in lower or "oxc_" in lower: return "JS frontend"
    if any(x in lower for x in ("cranelift", "regalloc2")): return "native compiler"
    return "other native"


def section(raw, identity):
    require(hashlib.sha256(raw).hexdigest() == identity["executable_sha256"], "different whole executable")
    record = identity["text"]
    start = record["offset"]
    text = raw[start:start+record["size"]]
    require(hashlib.sha256(text).hexdigest() == record["sha256"], "different section")
    return text


def main(navigation, symbols, folder, measured_zip=None):
    out = Path(folder)
    out.mkdir(parents=True, exist_ok=True)
    with Path(navigation).open("rb") as f:
        require(hashlib.file_digest(f, "sha256").hexdigest() == NAV, "unrecognised navigation receipt")
    with ZipFile(navigation) as nav, ZipFile(symbols) as recovery:
        identity = json.loads(recovery.read("identity.json"))
        measured = identity["measured"]
        require(measured["executable_sha256"] == WEXE and measured["text"]["sha256"] == WTEXT, "different W control")
        whole = identity["rebuilt"]["text"] == measured["text"]
        require(whole == identity["whole_text_match"], "inconsistent symbol receipt")
        gate = None
        if not whole:
            require(measured_zip is not None,"W .text differs; the measured binary is required for per-function validation")
            with ZipFile(measured_zip) as archive:
                old_text = section(archive.read("sanderling"),measured)
            rebuilt = identity["rebuilt"]
            new_text = section(lzma.decompress(recovery.read("rebuilt-with-symbols.elf.xz")),rebuilt)
            def gate(start,size):
                pos = start - rebuilt["text"]["vma"]
                if size < 16 or pos < 0 or pos+size > min(len(new_text),len(old_text)):
                    return False
                fn = new_text[pos:pos+size]
                return old_text[pos:pos+size] == fn and all(s.find(fn)==s.rfind(fn)==pos for s in (old_text,new_text))
        x = json.loads(nav.read("symbols/layout.json"))
        x_id = json.loads(nav.read("symbols/identity.json"))
        hashes = json.loads(nav.read("builds.json"))["hashes"]
        require(hashes["X"] == x_id["executable_sha256"] and hashes["W"] == WEXE, "different measured binaries")
        tables = {"W":recovery.read("nm.txt.xz"),"X":nav.read("symbols/nm.txt.xz")}
        for key,digest in (("W",identity["map_sha256"]), ("X",x["symbols_sha256"])):
            require(hashlib.sha256(tables[key]).hexdigest() == digest, "different symbol map")
        layouts = {"W":measured["text"], "X":x}
        rows, addresses = [], defaultdict(set)
        for path in sorted(p for p in nav.namelist() if p.endswith("/visit.json")):
            meta = json.loads(nav.read(path))
            page,key,block = meta["page"],meta["label"],meta["block"]
            require(meta["sha256"] == hashes[key], "different per-visit binary")
            mappings = defaultdict(list)
            layout = layouts[key]
            for line in gzip.decompress(nav.read(path.replace("visit.json","samples.txt.gz"))).decode(errors="replace").splitlines():
                if "PERF_RECORD_MMAP" in line:
                    m = MAP.search(line)
                    if m and m[5].strip() == meta["exe"]:
                        start,size,offset = (int(m[i],16) for i in (2,3,4))
                        mappings[int(m[1])].append((start,start+size,offset))
                    continue
                match = SAMPLE.match(line)
                if not match: continue
                comm,pid,_,sec,ns,ip,perf_name,dso = match.groups()
                delta = int(sec)*10**9 + int(ns) - meta["response"]
                if comm.strip() != "Script#1" or not 0 <= delta < 250_000_000: continue
                pc = None
                module = PurePosixPath(dso).name
                if module == "sanderling":
                    addr = int(ip,16)
                    for start,end,offset in reversed(mappings[int(pid)]):
                        pos = offset + addr - start - layout["offset"]
                        if start <= addr < end and 0 <= pos < layout["size"]:
                            # For a different link, only equal, unique function bodies at the
                            # same section offset are eligible for W attribution.
                            vma = identity["rebuilt"]["text"]["vma"] if key=="W" else layout["vma"]
                            pc = vma + pos
                            addresses[key].add(pc)
                            break
                fallback = "[executable gaps or aliases]" if module == "sanderling" else f"[{module}]"
                rows.append((page,key,block,pc,fallback))
        names = {"W":matches(tables["W"],addresses["W"],None,gate),
                 "X":matches(tables["X"],addresses["X"],json.loads(nav.read("symbols/demangled.json")))}
        (out/"attribution.json").write_text(json.dumps(dict(whole_W_text=whole,measured=measured,
            addresses={k:len(v) for k,v in addresses.items()},resolved={k:len(v) for k,v in names.items()}),indent=2))
    leaves, groups, per_visit = Counter(),Counter(),Counter()
    for page,key,block,pc,fallback in rows:
        leaf = names[key].get(pc,fallback)
        leaves[page,leaf,key] += 1
        groups[page,group(leaf),key] += 1
        per_visit[page,block,group(leaf),key] += 1
    for filename,counts in (("groups",groups),("leaves",leaves),("by-pair",per_visit)):
        with (out/(filename+".csv")).open("w",newline="",encoding="utf8") as f:
            writer = csv.writer(f)
            writer.writerow((("page","pair","name") if filename=="by-pair" else ("page","name"))+("W samples","X samples","W core-ms","X core-ms","X minus W ms"))
            for prefix in sorted({idx[:-1] for idx in counts}):
                w,x = (counts[(*prefix,k)] for k in "WX")
                scale = PERIOD / 1e6 / (1 if filename=="by-pair" else 6)
                writer.writerow((*prefix,w,x,f"{w*scale:.3f}",f"{x*scale:.3f}",f"{(x-w)*scale:.3f}"))


if __name__ == "__main__":
    main(*sys.argv[1:])
