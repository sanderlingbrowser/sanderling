use j8bytecode::{Op, Unit};
use j8compiler::{Compile, DebugInfo};
use j8framework::{CodeKind, Source};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let text = std::fs::read_to_string(&args[1]).unwrap();
    let debug = if args[2] == "debug" { DebugInfo::Record } else { DebugInfo::Omit };
    let unit = Unit::compile(&Source { text: &text, file: "report.js" }, CodeKind::Script, debug).unwrap();
    let mut tests = [0; 8];
    for f in &unit.functions {
        println!("function {} {} {}", &*f.name, f.code.registers, f.code.params);
        for (pc, w) in f.code.insns.iter().enumerate() {
            println!("{pc}: {:?} {} {} {}", w.op().unwrap(), w.d(), w.a(), w.b());
            if w.op() == Some(Op::TestTypeOf) {
                tests[usize::from(w.b())] += 1;
            }
        }
    }
    eprintln!("type tests by bytecode operand: {tests:?}");
    if args[3] == "direct" {
        assert!(tests[1] > 0 && tests[3] > 0, "expected a string and boolean check from the actual page");
    } else {
        assert_eq!(tests, [0; 8], "the original compiler materializes type names");
    }
}
