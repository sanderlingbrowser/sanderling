use j8bytecode::{Insn, Op, Unit};
use j8compiler::{Compile, DebugInfo};
use j8framework::{CodeKind, ScriptText, Source};
use std::{collections::BTreeMap, fs, io::Write};

type Validators = BTreeMap<u32, (Vec<Insn>, u16, Vec<(u32, u32)>)>;

fn validators(unit: Unit, result: &mut Validators) {
    for f in unit.functions {
        if f.waits() {
            validators(f.deferred.as_ref().unwrap().compile(), result);
        } else if let Some(rule) = f.name.strip_prefix("check").and_then(|s| s.parse::<u32>().ok()) {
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
            validators(unit.clone(), &mut eager);
            let mut deferred = BTreeMap::new();
            let script = ScriptText::below(0, &input);
            let lazy = Unit::compile_lazily(&script, "app.js", mode).unwrap();
            assert!(lazy.functions.iter().any(|f| f.waits()));
            validators(lazy, &mut deferred);
            assert_eq!(deferred.len(), 128);
            assert_eq!(eager, deferred, "browser's deferred validator code must match the eager dump");
            fs::write(format!("{}.lazy.txt", args[2]), "All 128 deferred validators match eager code, registers and source positions.\n").unwrap();
        }
        for f in &unit.functions {
            writeln!(complete, "{:?}", f).unwrap();
            if mode != DebugInfo::Omit || args[3] != "pricing" { continue; }
            let Some(id) = f.name.strip_prefix("check").and_then(|s| s.parse::<u32>().ok()) else { continue };
            let code = &f.code;
            let op = if args[4] == "base" { Op::Sgt } else { Op::JumpIfNotGtImm };
            let at = code.insns.iter().position(|w| w.op() == Some(op)).expect("validator comparison");
            if args[4] != "base" {
                assert_eq!(u32::from(code.insns[at].b()), id % 4);
                assert!(!code.insns.iter().any(|w| matches!(w.op(), Some(Op::Sgt | Op::JumpIfFalse))));
            }
            println!("{id} {} {} {}", code.insns.len(), code.registers, code.position_at(at as u32).unwrap().source);
        }
    }
}
