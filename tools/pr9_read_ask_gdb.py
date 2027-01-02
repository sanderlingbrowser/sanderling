"""Read the existing callback feedback when the unmodified browser requests compilation."""
import gdb
import json
import os
import traceback

cfg=json.loads(os.environ["TRACE_INPUT"])
L=cfg["layout"]
tools=cfg["codes"]
inf=gdb.selected_inferior()
stats={"jobs":0,"hot":0,"errors":[],"pending":0,"transitions":[],"unidentified":[]}


def read(at,size=8):
    return int.from_bytes(inf.read_memory(at,size),"little")


def reg(s):
    return int(gdb.parse_and_eval("$"+s))


def mapped(file):
    for line in open(f"/proc/{inf.pid}/maps"):
        fields=line.rstrip().split(None,5)
        if len(fields)!=6 or "x" not in fields[1] or fields[5]!=cfg["path"]:continue
        start,end=[int(s,16) for s in fields[0].split("-")]
        diff=file-int(fields[2],16)
        if 0<=diff<end-start:return start+diff
    raise ValueError(file)


class TierBoundary(gdb.Breakpoint):
    def __init__(self,name):
        super().__init__("*"+hex(mapped(cfg[name])),internal=True)
        self.method=name

    def stop(self):
        nonce=stats["jobs"]+stats["hot"]
        stats["jobs" if self.method=="ask" else "hot"]+=1
        try:
            exe=reg("rdi")
            loaded=reg("rsi")
            prepared=reg("rdx")
            threshold=read(exe+L["ask_threshold"],4)
            ident=read(loaded+L["ask_id"],4)
            is_twin=read(loaded+L["ask_twin"],1)
            body=read(loaded+L["ask_body"])
            code=read(body+L["ask_code"])
            n=read(code+L["count"])
            count=read(prepared+L["ask_handlers"]+L["ask_len"])
            if not 1<=n<30000 or n!=count or is_twin not in [0,1] or not 1<=threshold<=10000000:
                if len(stats["unidentified"])<3:stats["unidentified"].append([self.method,ident,is_twin,n,count,threshold])
                return False
            words=read(code+L["data"])
            matching=next((name for name,seq in tools.items() if n==len(seq) and all(read(words+8*i)==v for i,v in enumerate(seq))),None)
            if not matching and not is_twin:return False
            pos=read(prepared+L["ask_loops"]+L["ask_ptr"])
            loops_n=read(prepared+L["ask_loops"]+L["ask_len"])
            assert loops_n<=512
            loops=[read(pos+4*i,4) for i in range(loops_n)]
            where=prepared+L["ask_calls"];calls=read(where+L["ask_ptr"])
            entries=None
            if calls:
                ncalls=read(where+L["ask_len"]);assert ncalls<=512
                entries=[]
                for i in range(ncalls):
                    cell=calls+i*L["ask_entry_size"]
                    ic=cell+L["ask_entry_ic"]
                    tag=read(ic+L["ic_offset"],1)
                    kind=next((name for name in ("none","func","bound","native","many") if tag==L["ic_"+name]),None)
                    assert kind,(tag,ic)
                    index=read(ic+L["ic_offset"]+L["ic_id"],4) if kind in ("func","bound") else None
                    entries.append([read(cell+L["ask_entry_pc"],4),kind,index,read(ic+L["ic_ic_count"],4)])
            stats["transitions"].append({"method":self.method,"event":nonce,"id":ident,"body":matching,"is_twin":is_twin,"insns":n,"threshold":threshold,
                                         "loops":loops,"calls":entries,"samples":read(prepared+L["ask_samples"],4),"found":read(prepared+L["ask_found"],1),"better":read(prepared+L["ask_better"],1)})
        except BaseException:
            if len(stats["errors"])<4:stats["errors"].append(traceback.format_exc())
        return False


ask,hot=TierBoundary("ask"),TierBoundary("hot")
with open(cfg["ready"],"w") as f:f.write(str(inf.pid))
gdb.execute("continue")
with open(cfg["receipt"],"w") as f:json.dump(stats,f,indent=2)
