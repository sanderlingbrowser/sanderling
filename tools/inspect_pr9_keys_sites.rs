use j8bytecode::{Constant, Unit};
use j8compiler::{Compile, DebugInfo};
use j8framework::{CodeKind, Source};

fn main() {
    let input = std::fs::read_to_string(std::env::args().nth(1).unwrap()).unwrap();
    let unit = Unit::compile(&Source { text: &input, file: "report.js" }, CodeKind::Script, DebugInfo::Omit).unwrap();
    let mut functions = 0;
    for f in &unit.functions {
        if !matches!(f.name.as_str(), "read" | "add") {
            continue;
        }
        functions += 1;
        println!("function {} registers {} params {}", f.name.as_str(), f.code.registers, f.code.params);
        for (i, constant) in f.code.constants.iter().enumerate() {
            if let Constant::String(s) = constant {
                println!("constant {i} = {s:?}");
            }
        }
        for (pc, w) in f.code.insns.iter().enumerate() {
            println!("{pc:3}: {:?} {} {} {}", w.op().unwrap(), w.d(), w.a(), w.b());
        }
    }
    assert_eq!(functions, 2, "expected read and add from the original report");
}
