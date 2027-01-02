"""The release report and observers; the read and add function definitions stay byte-identical."""
from pathlib import Path
from hashlib import sha256
from bench_engine import workload

ORIGINAL,_,EXPECTED=workload("reports")
assert sha256(ORIGINAL).hexdigest()=="f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb"
PREFIX=[0x143ff431,0xc3881931,0x6261b781,0x84b52821,0x127ef641,0xc52159f1,0x3864233b,0xba9176cd]
SUFFIX=[0xb79ddc11,0x4e3bb32c]
SEED=b"const totals=emptyDay();"
READ=b"const report=read(inputs[i%120]);"
ADD=b"if(report!==null) add(totals,report);"

def change(data,old,new):
    assert data.count(old)==1,old
    return data.replace(old,new)

def observer():
    words=PREFIX+[0,0xffffffff]+SUFFIX
    init=("globalThis.__tierState=new Uint32Array(["+",".join(map(str,words))+"]);").encode()
    data=change(ORIGINAL,SEED,init+SEED)
    mark=lambda k:("globalThis.__tierState[8]=4*i+"+str(k)+";globalThis.__tierState[9]=~(4*i+"+str(k)+");").encode()
    return change(change(data,READ,mark(1)+READ),ADD,mark(2)+ADD)

def timed(offset):
    data=change(ORIGINAL,SEED,b"const stats=Array.from({length:24},()=>[0,0,0]);"+SEED)
    head=f"const sample=(i&15)==={offset};const t0=sample?performance.now():0;".encode()
    data=change(data,READ,head+READ+b"const mid=sample?performance.now():0;")
    data=change(data,ADD,ADD+b"if(sample){const end=performance.now(), bin=stats[Math.floor(i/250)];bin[0]++;bin[1]+=mid-t0;bin[2]+=end-mid;}")
    return change(data,b"return [totals.daily,",b"globalThis.__tierTimes=stats;return [totals.daily,").replace(b"performance.now()-t,value",b"performance.now()-t,value,globalThis.__tierTimes")

if __name__=="__main__":
    for name,html in [("original",ORIGINAL),("observer",observer())]:
        Path("receipt",name+".js").write_bytes(html.partition(b"<script>")[2].partition(b"</script>")[0])
