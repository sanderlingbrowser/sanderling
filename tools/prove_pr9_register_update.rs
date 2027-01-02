use j8bytecode::{Insn, Op, Unit};
use j8compiler::{Compile, DebugInfo};
use j8framework::{CodeKind, ScriptText, Source};
use std::{collections::BTreeMap, fs, io::Write};

type PricingLoops = BTreeMap<u32, (Vec<Insn>, u16, Vec<(u32, u32)>)>;

fn pricing_loops(unit: Unit, result: &mut PricingLoops) {
    for f in unit.functions {
        if f.waits() {
            pricing_loops(f.deferred.as_ref().unwrap().compile(), result);
        } else if let Some(rule) = f.name.strip_prefix("run").and_then(|s| s.parse::<u32>().ok()) {
            let code = &f.code;
            let positions = code.positions.iter().map(|at| (at.offset, at.source)).collect();
            assert!(result.insert(rule, (code.insns.to_vec(), code.registers, positions)).is_none());
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let input = fs::read_to_string(&args[1]).unwrap();
    let source = Source { text: &input, file: "app.js" };
    for (name, mode) in [("debug", DebugInfo::Record), ("ordinary", DebugInfo::Omit)] {
        let unit = Unit::compile(&source, CodeKind::Script, mode).unwrap();
        let mut complete = std::io::BufWriter::new(fs::File::create(format!("{}.{}.txt", args[2], name)).unwrap());
        if mode == DebugInfo::Omit && args[3] == "pricing" {
            let mut eager = BTreeMap::new();
            pricing_loops(unit.clone(), &mut eager);
            let mut deferred = BTreeMap::new();
            let script = ScriptText::below(0, &input);
            let lazy = Unit::compile_lazily(&script, "app.js", mode).unwrap();
            assert!(lazy.functions.iter().any(|f| f.waits()));
            pricing_loops(lazy, &mut deferred);
            assert_eq!(deferred.len(), 128);
            assert_eq!(eager, deferred, "browser's deferred loop code must match the eager dump");
            fs::write(format!("{}.lazy.txt", args[2]), "All 128 deferred pricing loops match eager code, registers and source positions.\n").unwrap();
        }
        for f in &unit.functions {
            writeln!(complete, "{:?}", f).unwrap();
            if mode != DebugInfo::Omit || args[3] != "pricing" { continue; }
            let Some(id) = f.name.strip_prefix("run").and_then(|s| s.parse::<u32>().ok()) else { continue };
            let code = &f.code;
            let call = code.insns.iter().position(|i| i.op() == Some(Op::Call)).expect("call in the loop");
            let add = &code.insns[call + 1];
            assert_eq!(add.op(), Some(Op::Add));
            if args[4] == "candidate" {
                assert_eq!(add.d(), add.a(), "accumulate into the local");
                assert_ne!(code.insns[call + 2].op(), Some(Op::Mov));
            } else {
                assert_eq!(code.insns[call + 2].op(), Some(Op::Mov));
            }
            let position = |at: usize| code.position_at(at as u32).unwrap().source;
            println!("{id} {} {} {} {}", code.insns.len(), code.registers, position(call), position(call + 1));
        }
    }
}
