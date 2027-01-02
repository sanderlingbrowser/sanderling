use j8bytecode::{Op, Unit};
use j8compiler::{Compile, DebugInfo};
use j8framework::{CodeKind, Source};
use std::{fs, io::Write};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let input = fs::read_to_string(&args[1]).unwrap();
    let source = Source { text: &input, file: "app.js" };
    for (name, mode) in [("debug", DebugInfo::Record), ("ordinary", DebugInfo::Omit)] {
        let unit = Unit::compile(&source, CodeKind::Script, mode).unwrap();
        let mut complete = std::io::BufWriter::new(fs::File::create(format!("{}.{}.txt", args[2], name)).unwrap());
        for f in &unit.functions {
            writeln!(complete, "{:?}", f).unwrap();
            if mode != DebugInfo::Omit || args[3] != "pricing" { continue; }
            let Some(id) = f.name.strip_prefix("check").and_then(|s| s.parse::<u32>().ok()) else { continue };
            let code = &f.code;
            let (at, residual) = if args[4] == "base" { (4, true) } else { (2, false) };
            assert_eq!(code.insns[at].op(), Some(if residual { Op::Mod } else { Op::LoadInt }));
            if !residual {
                assert_eq!(code.insns[at].imm32(), id % 4);
                assert!(code.insns.iter().all(|w| w.op() != Some(Op::Mod)));
            }
            println!("{id} {} {} {}", code.insns.len(), code.registers, code.position_at(at as u32).unwrap().source);
        }
    }
}
