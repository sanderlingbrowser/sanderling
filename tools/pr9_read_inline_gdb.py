"""Diagnostic GDB commands, loaded by probe_pr9_inline_metadata.py after starti."""
import gdb
import json
import os
import traceback

cfg = json.loads(os.environ["TRACE_INPUT"])
layout = cfg["layout"]
expected = cfg["codes"]
inf = gdb.selected_inferior()
returns = {}
active = {}
stats = {"jobs":0,"offers":0,"selected":0,"recognized_callees":{},"predicate_sites":[],"errors":[]}


def integer(at, n=8):
    return int.from_bytes(inf.read_memory(at,n),"little")


def register(name):
    return int(gdb.parse_and_eval("$"+name))


def code_at(called):
    body = integer(called+layout["child"])
    n = integer(body+layout["count"])
    if n not in {len(w) for w in expected.values()}:
        return None
    words = integer(body+layout["data"])
    seq = list(int.from_bytes(inf.read_memory(words+i*8,8),"little") for i in range(n))
    return next((name for name,known in expected.items() if known==seq),None)


class Return(gdb.Breakpoint):
    def stop(self):
        try:
            tid = gdb.selected_thread().ptid
            if tid not in active:
                return False
            pc,out,offers = active[tid]
            if pc != register("pc"):
                return False
            del active[tid]
            n = integer(out+layout["vlen"])
            vec = integer(out+layout["vptr"])
            assert n <= 4096,n
            stats["selected"] += n
            entries = []
            for i in range(n):
                p = vec+i*layout["stride"]
                called = integer(p+layout["called"])
                name = code_at(called)
                if name:
                    tags = stats["recognized_callees"]
                    tags[name] = tags.get(name,0)+1
                entries.append((name,called,integer(p+layout["up"],4)))
            for called,pc in offers:
                match = next(((j,up) for j,(name,at,up) in enumerate(entries) if at==called and name=="predicate"),None)
                parent = None
                if match and match[1]:
                    assert match[1] <= match[0]
                    parent = entries[match[0]-match[1]][0] or "other"
                stats["predicate_sites"].append({"pc":pc,"included":match is not None,"enclosing":parent})
        except BaseException:
            stats["errors"].append(traceback.format_exc())
        return False


class Enter(gdb.Breakpoint):
    def stop(self):
        try:
            stats["jobs"] += 1
            tid = gdb.selected_thread().ptid
            assert tid not in active
            n = register("rdx")
            base = register("rsi")
            assert n <= 4096,n
            stats["offers"] += n
            matches = []
            for i in range(n):
                at = base+i*296
                if code_at(at) == "predicate":
                    matches.append((at,integer(at+layout["pc"],4)))
            ret = integer(register("rsp"))
            active[tid] = ret,register("rdi"),matches
            if ret not in returns:
                returns[ret] = Return("*"+hex(ret),internal=True)
        except BaseException:
            stats["errors"].append(traceback.format_exc())
        return False


address = None
with open(f"/proc/{inf.pid}/maps") as handle:
    for line in handle:
        f = line.split(None,5)
        if len(f)!=6 or f[5].strip()!=cfg["path"] or "x" not in f[1]:
            continue
        start,end = [int(p,16) for p in f[0].split("-")]
        pos = cfg["offset"]-int(f[2],16)
        if 0 <= pos < end-start:
            address = start+pos
            break
assert address, cfg["path"]
entry = Enter("*"+hex(address),internal=True)
with open(cfg["ready"],"w") as status:
    status.write(str(inf.pid))
gdb.execute("continue")
stats["pending"] = len(active)
with open(cfg["receipt"],"w") as receipt:
    json.dump(stats,receipt,indent=2)
