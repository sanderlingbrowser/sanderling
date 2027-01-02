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
stats = {"jobs":0,"offers":0,"selected":0,"recognized_callees":{},"predicate_sites":[],"errors":[],
         "runtime_site_calls":0,"runtime_predicate":0,"runtime_read":[],"runtime_other":[]}


def integer(at, n=8):
    return int.from_bytes(inf.read_memory(at,n),"little")


def register(name):
    return int(gdb.parse_and_eval("$"+name))


def code_at(called):
    body = integer(called+layout["child"])
    return identify(body)


def identify(body):
    n = integer(body+layout["count"])
    if n not in {len(w) for w in expected.values()}:
        return None
    words = integer(body+layout["data"])
    seq = list(int.from_bytes(inf.read_memory(words+i*8,8),"little") for i in range(n))
    return next((name for name,known in expected.items() if known==seq),None)


def mapping(pc):
    with open(f"/proc/{inf.pid}/maps") as handle:
        for line in handle:
            fields=line.rstrip().split(None,5)
            first,last=[int(a,16) for a in fields[0].split("-")]
            if first<=pc<last:
                return fields
    return []


class AcceptedRead(gdb.Breakpoint):
    def __init__(self,address,slot,at):
        super().__init__("*((unsigned long long *)"+hex(address)+")",gdb.BP_WATCHPOINT,gdb.WP_READ,internal=True)
        self.slot=slot
        self.site=at

    def stop(self):
        try:
            pc=register("pc")
            region=mapping(pc)
            if len(region)>=5 and "x" in region[1] and (len(region)==5 or "/memfd:" in region[5] or region[5].startswith("[anon")):
                stats["runtime_read"].append({"pc":hex(pc),"site":hex(self.site),"field":self.slot,"mapping":region,
                                              "bytes":inf.read_memory(pc-16,24).tobytes().hex()})
                for watch in watches: watch.enabled=False
        except BaseException:
            stats["errors"].append(traceback.format_exc())
        return False


watches=[]
class RuntimeSite(gdb.Breakpoint):
    def stop(self):
        try:
            stats["runtime_site_calls"]+=1
            ctx=register("rdi")
            number=register("rsi") & 0xffffffff
            prepared=integer(ctx+layout["site_ctx"])
            site=integer(prepared+layout["site_sites"])+number*layout["site_stride"]
            pc=integer(site+layout["site_pc"],4)
            addr=integer(site+layout["site_merged"])
            name=identify(integer(addr)) if addr>4096 else None
            if name=="predicate":
                stats["runtime_predicate"]+=1
                if not watches:
                    # The compiler reads these only from the block reached after
                    # the target code and current collection generation agree.
                    for field in ("ics","strings","data"):
                        watches.append(AcceptedRead(site+layout["site_"+field],field,site))
            elif len(stats["runtime_other"])<8:
                stats["runtime_other"].append({"number":number,"site":hex(site),"pc":pc,"name":name})
        except BaseException:
            if len(stats["runtime_other"])<8:stats["runtime_other"].append(traceback.format_exc())
        return False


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


def mapped(offset):
    with open(f"/proc/{inf.pid}/maps") as handle:
        for line in handle:
            f = line.split(None,5)
            if len(f)!=6 or f[5].strip()!=cfg["path"] or "x" not in f[1]:
                continue
            start,end = [int(p,16) for p in f[0].split("-")]
            pos = offset-int(f[2],16)
            if 0<=pos<end-start:return start+pos
    raise ValueError((cfg["path"],offset))


entry = Enter("*"+hex(mapped(cfg["offset"])),internal=True)
runtime = RuntimeSite("*"+hex(mapped(cfg["runtime_site"])),internal=True)
with open(cfg["ready"],"w") as status:
    status.write(str(inf.pid))
gdb.execute("continue")
stats["pending"] = len(active)
with open(cfg["receipt"],"w") as receipt:
    json.dump(stats,receipt,indent=2)
