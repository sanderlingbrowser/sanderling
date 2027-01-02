import gdb,json,os,time,traceback

C=json.loads(os.environ["TRACE_INPUT"]); L=C["layout"]; codes=C["codes"]
inf=gdb.selected_inferior()
mem=os.open(f"/proc/{inf.pid}/mem",os.O_RDONLY)
cursor=None
stats={"events":[],"boundaries":0,"errors":[]}
watched={}; native={}
prefix=b"".join(n.to_bytes(4,"little") for n in C["prefix"])
suffix=b"".join(n.to_bytes(4,"little") for n in C["suffix"])

def num(p,n=8):
    return int.from_bytes(os.pread(mem,n,p),"little")

def reg(name):
    return int(gdb.parse_and_eval("$"+name))

def fields():
    with open(f"/proc/{inf.pid}/maps") as f:
        return [line.rstrip().split(None,5) for line in f]

def mapped(file):
    for row in fields():
        if len(row)!=6 or "x" not in row[1] or row[5]!=C["path"]: continue
        start,end=[int(s,16) for s in row[0].split("-")];diff=file-int(row[2],16)
        if 0<=diff<end-start:return start+diff
    raise ValueError(file)

def read_cursor():
    global cursor
    if C["kind"]=="original":return None
    if cursor is None:
        pages=os.open(f"/proc/{inf.pid}/pagemap",os.O_RDONLY)
        matches=[]
        try:
            for row in fields():
                if row[1][:2]!="rw" or len(row)==6 and not row[5].startswith(("[heap]","[anon")):continue
                start,end=[int(s,16) for s in row[0].split("-")]
                for at in range(start,end,2**22):
                    limit=min(at+2**22,end); count=(limit-at)//4096
                    residency=os.pread(pages,count*8,(at//4096)*8)
                    present=lambda i:i<count and residency[8*i+7]&128
                    i=0
                    while i<count:
                        if not present(i):i+=1;continue
                        first=i
                        while present(i):i+=1
                        lo=at+first*4096;hi=min(end,at+i*4096+len(prefix)+16)
                        try: buf=os.pread(mem,hi-lo,lo)
                        except OSError:continue
                        offset=buf.find(prefix)
                        while offset>=0:
                            word=lo+offset+len(prefix)
                            if os.pread(mem,len(suffix),word+8)==suffix and (num(word,4)^num(word+4,4))==0xffffffff:matches.append(word)
                            offset=buf.find(prefix,offset+1)
        finally:os.close(pages)
        unique=set(matches)
        if len(unique)!=1:raise ValueError(("cursor buffers",unique))
        cursor=unique.pop()
    value=num(cursor,4)
    assert num(cursor+4,4)==(value^0xffffffff)
    assert value//4<6000 and value%4 in [1,2],value
    return [value//4,value%4]

def capture(kind,name,**info):
    stats["events"].append(dict(kind=kind,func=name,cursor=read_cursor(),mono=time.monotonic_ns(),**info))

class Executed(gdb.Breakpoint):
    def __init__(self,name,at,owner):
        super().__init__("*"+hex(at),internal=True)
        self.name_=name;self.owner=owner;self.n=0

    def stop(self):
        try:
            n=reg("rsi")&0xffffffff
            capture("entered",self.name_,number=n,prepared_match=reg("rdx")==self.owner,ip=hex(reg("pc")))
            self.n+=1
            if self.n>=3:self.enabled=False
        except BaseException:
            stats["errors"].append(traceback.format_exc());self.enabled=False
        return False

class Published(gdb.Breakpoint):
    def __init__(self,name,owner):
        super().__init__("*((unsigned long long *)"+hex(owner+L["enter"])+")",gdb.BP_WATCHPOINT,gdb.WP_WRITE,internal=True)
        self.name_=name;self.owner=owner

    def stop(self):
        try:
            addr=num(self.owner+L["enter"])
            if addr:
                capture("published",self.name_,address=hex(addr))
                self.enabled=False
                native[self.name_]=Executed(self.name_,addr,self.owner)
        except BaseException:
            stats["errors"].append(traceback.format_exc());self.enabled=False
        return False

class Boundary(gdb.Breakpoint):
    def __init__(self,kind):
        super().__init__("*"+hex(mapped(C[kind])),internal=True);self.kind=kind
    def stop(self):
        try:
            stats["boundaries"]+=1
            loaded,prepared=reg("rsi"),reg("rdx")
            body=num(loaded+L["body"]);code=num(body+L["code"])
            n=num(code+L["length"])
            if n not in [len(v) for v in codes.values()]:return False
            if num(prepared+L["handlers"]+L["len"])!=n:return False
            ins=num(code+L["words"])
            raw=os.pread(mem,n*8,ins)
            name=next((key for key,words in codes.items() if raw==b"".join(x.to_bytes(8,"little") for x in words)),None)
            if not name:return False
            capture(self.kind,name,id=num(loaded+L["id"],4),threshold=num(reg("rdi")+L["threshold"],4))
            if name not in watched:
                addr=num(prepared+L["enter"])
                if addr:
                    native[name]=Executed(name,addr,prepared);watched[name]=None
                    capture("already-published",name,address=hex(addr))
                else:watched[name]=Published(name,prepared)
        except BaseException:
            if len(stats["errors"])<4:stats["errors"].append(traceback.format_exc())
        return False

hot,ask=Boundary("hot"),Boundary("ask")
with open(C["ready"],"w") as out:out.write(str(inf.pid))
gdb.execute("continue")
with open(C["receipt"],"w") as out:json.dump(stats,out,indent=2)
