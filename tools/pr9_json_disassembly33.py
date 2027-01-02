"""List direct calls in the original optimized JSON parser and annotate the disassembly."""
import csv
import hashlib
import json
import lzma
from pathlib import Path
import re
import subprocess
from zipfile import ZipFile

out = Path("result")
out.mkdir()
with ZipFile("package.zip") as package:
    assert package.read("revision.txt").decode().strip() == "84c0848d2227b0e2e91da464c8b3f98ac490f205"
    exe = package.read("sanderling")
    binary_hash = hashlib.sha256(exe).hexdigest()
    assert binary_hash == "1e6563c63ac1a38b4eb403f6d1d4dde6e2a97184ebcf2f1beff470babf842f9a"
    Path("browser").write_bytes(exe)
with ZipFile("symbols.zip") as symbols:
    identity = json.loads(symbols.read("identity.json"))
    assert identity["executable_sha256"] == binary_hash
    info = identity["text"]
    # Older build receipts record the section VMA and size but omit the file offset.
    sections = subprocess.check_output(["objdump","-h","browser"],text=True)
    hit = re.search(r"^\s*\d+\s+\.text\s+([0-9a-f]+)\s+([0-9a-f]+)\s+[0-9a-f]+\s+([0-9a-f]+)",sections,re.M)
    assert hit and (int(hit[1],16),int(hit[2],16)) == (info["size"], info["vma"])
    offset=int(hit[3],16)
    assert hashlib.sha256(exe[offset:offset+info["size"]]).hexdigest() == info["sha256"]
    lines = lzma.decompress(symbols.read("nm.txt.xz")).decode().splitlines()
named = {}
units = []
for line in lines:
    parts = line.split(maxsplit=3)
    if len(parts) != 4 or parts[2] not in ("T","t","W","w"):
        continue
    address, size, symbol = int(parts[0],16),int(parts[1],16),parts[3]
    named.setdefault(address, []).append(symbol)
    if "j8builtins4json" in symbol and "Parser" in symbol and size > 0:
        units.append((address,size,symbol))
assert any("5value" in s for _,_,s in units), units
targets = {p for p,ns in named.items() if any("storage5shape" in s and "5Shape3key" in s for s in ns)}
assert len(targets) == 1, [(hex(p),named[p]) for p in targets]
key, = targets
print("Shape::key",hex(key),named[key])
callsite = re.compile(r"^\s*([a-f0-9]+):\s+(callq?|j[a-z]+)\s+(?:0x)?([0-9a-f]+)\b")
indirect = re.compile(r"^\s*([a-f0-9]+):\s+(callq?|jmp)\s+QWORD PTR \[rip[^]]*\]\s+#\s*([0-9a-f]+)\b")
relocs = {}
for line in subprocess.check_output(["readelf","-rW","browser"],text=True).splitlines():
    cols=line.split()
    if len(cols)>=4 and cols[2]=="R_X86_64_RELATIVE":
        relocs[int(cols[0],16)]=int(cols[-1],16)
regions=[]
for name,size,vma,fileoff in re.findall(r"^\s*\d+\s+(\S+)\s+([a-f0-9]+)\s+([a-f0-9]+)\s+[a-f0-9]+\s+([a-f0-9]+)",sections,re.M):
    if name in (".got",".got.plt",".data.rel.ro"):
        regions.append(tuple(int(v,16) for v in (vma,size,fileoff)))
def destination(address):
    if address in relocs:
        return relocs[address]
    for low,size,fileoff in regions:
        if low<=address and address+8<=low+size:
            at=fileoff+address-low
            return int.from_bytes(exe[at:at+8],"little")
    return 0
found, all_calls = [], []
for start, size, name in units:
    asm = subprocess.check_output(["objdump","-d","--no-show-raw-insn","-M","intel",f"--start-address={start}",f"--stop-address={start+size}","browser"],text=True)
    pretty = []
    hit = False
    for line in asm.splitlines():
        m = callsite.match(line) or indirect.match(line)
        if m:
            pc,opcode,target = int(m[1],16),m[2],int(m[3],16)
            if m.re is indirect:
                target=destination(target)
            dest = ",".join(named.get(target,[]))
            if opcode.startswith("call"):
                all_calls.append([name,hex(pc),dest,hex(target)])
            if target == key:
                hit = True
                found.append([name,hex(pc),hex(pc-start)])
            if dest:
                line += " # "+dest
        pretty.append(line)
    if hit or "expected_object" in name or "5value" in name or "6object" in name:
        (out/f"{start:x}.s").write_text("\n".join(pretty)+"\n")
with (out/"shape-key-calls.csv").open("w",newline="") as f:
    writer=csv.writer(f); writer.writerow(["source","address","offset"]); writer.writerows(found)
with (out/"parser-calls.csv").open("w",newline="") as f:
    writer=csv.writer(f); writer.writerow(["source","address","target","target_address"]); writer.writerows(all_calls)
for name,pc,pos in found:
    print(name,pc,pos)
(out/"identity.json").write_text(json.dumps(identity,indent=2))
