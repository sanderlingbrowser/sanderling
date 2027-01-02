use std::{collections::BTreeMap, env, fs, fmt::Write, path::Path};
use j8::builtins::Builtins;
use j8::bytecode::Unit;
use j8::compiler::{Compile, DebugInfo};
use j8::executor::{Executor, PR9_ADD_PC};
use j8::frame::{CodeKind, CreateParams, Isolate, ScriptText, Source};
use j8::platform::DefaultPlatform;

fn find(unit: &Unit, out: &mut Vec<j8::bytecode::Function>) {
    for f in &unit.functions {
        if f.waits() {
            find(&f.deferred.as_ref().unwrap().compile(), out);
        } else if &*f.name == "add" {
            out.push(f.clone());
        }
    }
}

fn dump(unit: Unit, dir: &Path, label: &str) -> Vec<String> {
    let mut found = Vec::new();
    find(&unit, &mut found);
    assert_eq!(found.len(), 1, "expected one original add body in {label}");
    let f = &found[0];
    let mut rows = String::new();
    let mut ops = Vec::new();
    for (pc, w) in f.code.insns.iter().enumerate() {
        let op = format!("{:?}", w.op().unwrap());
        writeln!(&mut rows, "{pc}\t{op}\t{}\t{}\t{}", w.d(), w.a(), w.b()).unwrap();
        ops.push(op);
    }
    fs::write(dir.join(format!("{label}.tsv")), rows).unwrap();
    fs::write(dir.join(format!("{label}.code")), format!("{:#?}", f.code)).unwrap();
    ops
}

fn main() {
    let args: Vec<_> = env::args().collect();
    let dir = Path::new(&args[1]);
    let text = fs::read_to_string(dir.join("input.js")).unwrap();
    let src = Source { text: &text, file: "reports.js" };
    let script = ScriptText::from(&*text);
    let mut actual = Vec::new();
    for (name, mode) in [("omit", DebugInfo::Omit), ("record", DebugInfo::Record)] {
        dump(Unit::compile(&src, CodeKind::Script, mode).unwrap(), dir, &format!("eager-{name}"));
        let ops = dump(Unit::compile_lazily(&script, "reports.js", mode).unwrap(), dir, &format!("lazy-{name}"));
        if mode == DebugInfo::Omit { actual = ops; }
    }
    let platform = DefaultPlatform::default();
    let executor = Executor::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let realm = isolate.create_context(&Builtins);
    executor.eval(&mut isolate, &realm, &Source { text: "globalThis.document={};globalThis.performance={now:()=>0};", file: "host.js" }).unwrap();
    executor.eval(&mut isolate, &realm, &src).unwrap();
    let title = isolate.enter(&realm, &executor, |a| {
        let global = a.context.global;
        let doc = a.get_named(global.into(), "document").unwrap();
        let title = a.get_named(doc, "title").unwrap();
        String::from(&**a.to_string(title).unwrap())
    });
    fs::write(dir.join("title.json"), &title).unwrap();
    assert_eq!(title, "[[0,[6000,1000,2000,600]]]");
    let mut counts = String::new();
    let mut ops = BTreeMap::<&str,u64>::new();
    for (pc, cell) in PR9_ADD_PC.iter().enumerate() {
        let hits = cell.load(std::sync::atomic::Ordering::Relaxed);
        if pc >= actual.len() { assert_eq!(hits, 0, "unknown executed pc {pc}"); continue; }
        let op = &*actual[pc];
        *ops.entry(op).or_default() += hits;
        writeln!(&mut counts, "{pc}\t{op}\t{hits}").unwrap();
    }
    fs::write(dir.join("counts.tsv"), counts).unwrap();
    println!("per-op {ops:?}");
    // Later calls may enter past ContextOf. Every call starts this iterator and returns.
    assert_eq!(ops["IteratorStart"], 6000);
    assert_eq!(ops["Return"], 6000);
    assert_eq!(ops["IteratorNext"], 36000);
}
