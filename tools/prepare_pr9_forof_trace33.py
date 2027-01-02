"""Instrument the two existing interpreter fetch points in a disposable Actions checkout."""
from pathlib import Path
from hashlib import sha256
import sys
import bench_engine

product, evidence = map(Path, sys.argv[1:])
evidence.mkdir()
html = bench_engine.workload("reports")[0]
assert sha256(html).hexdigest() == "f1020c58a62618bd8376b1fd2d49837d79e8695e112fbe429f18302e550e0edb"
assert html.count(b"<script>") == html.count(b"</script>") == 1
(evidence / "page.sha256").write_text(sha256(html).hexdigest() + "\n")
(evidence / "input.js").write_bytes(html.partition(b"<script>")[2].partition(b"</script>")[0])

executor = product / "js/crates/j8executor/src"
def replace(file, old, new):
    path = executor / file
    text = path.read_text()
    assert text.count(old) == 1, (file, old)
    path.write_text(text.replace(old, new))

replace("lib.rs", "                f.insn = at;", "                pr9_add_pc(loaded, at);\n                f.insn = at;")
replace("interp.rs", "            frame.insn = at;", "            crate::pr9_add_pc(unsafe { frame.loaded.get() }, at);\n            frame.insn = at;")
with (executor / "lib.rs").open("a") as f:
    f.write("""
pub static PR9_ADD_PC: [core::sync::atomic::AtomicU64; 256] =
    [const { core::sync::atomic::AtomicU64::new(0) }; 256];
fn pr9_add_pc(loaded: &Loaded, at: usize) {
    if loaded.info.name.as_str() == "add" {
        PR9_ADD_PC[at].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
}
""")
