"""Exercise both upstream and candidate native-cache readers and compare all original ABI offsets."""
import json
import os
from pathlib import Path
import re
import subprocess

ROOT = Path.cwd()
OUT = ROOT / "receipt"
REVISIONS = {"old":"4718ab0cd35b6c95b354b792460b8c771018e6a8","new":"81c223fbeaa55adc6fbc4f1a35da9b2accf82df6"}

TEST = r"""
#[cfg(test)]
mod keys_abi_audit {
    use super::*;

    #[test]
    fn exchange() {
        let dir = PathBuf::from(std::env::var_os("KEYS_ABI_OUT").unwrap());
        let own = std::env::var("KEYS_ABI_LABEL").unwrap();
        let peer = if own == "old" { "new" } else { "old" };
        let file = |what: &str, who: &str| dir.join(format!("{what}-{who}"));
        let abi = [
            ("size", size_of::<Helpers>()),
            OFFSETS
        ];
        let table = abi.iter().map(|(name, n)| format!("{name} {n}\n")).collect::<String>();
        fs::write(file("offsets", &own), table).unwrap();
        let mut bundle = build().unwrap().to_vec();
        Again::add(&mut bundle, 4096, (19,2048), 0, &[]);
        fs::write(file("gift", &own), bundle).unwrap();
        let valid_empty_shelf = mark(&[]).unwrap();
        fs::write(file("shelf", &own), valid_empty_shelf).unwrap();
        assert!(Kept::read(&file("shelf",&own)).is_some());
        let read_gift = |who| Given::new(Box::new(fs::read(file("gift",who)).unwrap())).scripts;
        assert_eq!(read_gift(&own).len(), 1);
        if std::env::var_os("KEYS_ABI_READ_PEER").is_some() {
            assert!(Kept::read(&file("shelf",peer)).is_none());
            assert!(read_gift(peer).is_empty());
        }
    }
}
"""


def main():
    OUT.mkdir()
    shared = dict(os.environ, CARGO_TARGET_DIR=str(ROOT/"target"), CARGO_PROFILE_TEST_DEBUG="0",
                  CARGO_PROFILE_DEV_DEBUG="0",CARGO_INCREMENTAL="0")
    bins={}
    for label, rev in REVISIONS.items():
        tree=ROOT/label
        assert subprocess.check_output(["git","rev-parse","HEAD"],cwd=tree,text=True).strip()==rev
        machine=(tree/"js/crates/j8executor/src/machine.rs").read_text()
        impl=machine.split("impl Helpers {",1)[1].split("\n}",1)[0]
        constants=re.findall(r"pub const (\w+): usize = core::mem::offset_of!\(Self,",impl)
        assert len(constants)>25 and len(set(constants))==len(constants)
        with (tree/"js/crates/j8cranelift/src/kept.rs").open("a") as f:
            f.write(TEST.replace("OFFSETS", "\n".join(f'("{k}",Helpers::{k}),' for k in constants)))
        (tree/"js/Cargo.lock").write_bytes((tree/"Cargo.lock").read_bytes())
        with (OUT/(label+"-build.jsonl")).open("wb") as out:
            subprocess.run(["cargo","test","--manifest-path","js/Cargo.toml","-p","j8cranelift","-p","j8framework","-p","j8executor",
                            "--features","j8framework/whole,hashbrown/default-hasher","--lib","--no-run","--message-format=json"],cwd=tree,env=shared,stdout=out,check=True)
        lines=[json.loads(i) for i in (OUT/(label+"-build.jsonl")).read_text().splitlines()]
        exe,=[e["executable"] for e in lines if e.get("target",{}).get("name")=="j8cranelift" and e.get("executable")]
        bins[label]=ROOT/(label+"-test")
        Path(exe).rename(bins[label])
    size=max(p.stat().st_size for p in bins.values())
    for path in bins.values():
        with path.open("ab") as dest: dest.truncate(size)
        os.utime(path,ns=(1700000000000000000,1700000000000000000))
    for phase in ("write","read-peer"):
        for label,path in bins.items():
            cfg=dict(shared,KEYS_ABI_LABEL=label,KEYS_ABI_OUT=str(OUT))
            if phase=="read-peer": cfg["KEYS_ABI_READ_PEER"]="1"
            result=subprocess.run([str(path),"--exact","kept::keys_abi_audit::exchange","--nocapture"],cwd=ROOT,env=cfg,capture_output=True,text=True)
            (OUT/(phase+"-"+label+".log")).write_text(result.stdout+result.stderr)
            print(result.stdout, result.stderr, flush=True)
            assert result.returncode==0 and "1 passed; 0 failed" in result.stdout
    abi={label:{k:int(v) for k,v in [line.split() for line in (OUT/("offsets-"+label)).read_text().splitlines()]} for label in REVISIONS}
    previous,now=abi["old"],abi["new"]
    assert set(now)-set(previous)=={"KEYS_LENGTH"}
    assert all(now[k]==v for k,v in previous.items() if k!="size")
    assert now["KEYS_LENGTH"]==previous["size"] and now["size"]==previous["size"]+8
    (OUT/"result.json").write_text(json.dumps(dict(revisions=REVISIONS,original_offsets=len(previous)-1,abi=abi,
        same_metadata=dict(size=size,mtime_ns=bins["old"].stat().st_mtime_ns),raw="both accepted own, rejected peer",
        shared="both accepted own, rejected peer"),indent=2))


if __name__=="__main__":
    main()
