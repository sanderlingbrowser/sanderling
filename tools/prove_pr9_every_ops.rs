use j8bytecode::{Op, Unit};
use j8compiler::{Compile, DebugInfo};
use j8framework::{CodeKind, Source};
use std::fs;

fn main() {
    let twin = fs::read_to_string("crates/j8executor/src/twins.js").unwrap();
    let code = |text: &str| Unit::compile(&Source {text,file:"code.js"}, CodeKind::Script, DebugInfo::Omit).unwrap();
    let find = |f: &j8bytecode::Function| matches!(&*f.name,"every"|"everyValue");
    let mut found=0;
    for f in code(&twin).functions.iter().filter(|f| find(f)) {
        let nargs: Vec<_> = f.code.insns.iter().filter(|w| w.op()==Some(Op::Call)).map(|w|w.a()).collect();
        assert_eq!(nargs,if &*f.name=="every" {vec![3]} else {vec![1]});
        println!("{} params {} regs {} insns {} argc {:?}", &*f.name,f.code.params,f.code.registers,f.code.insns.len(),nargs);
        for (i,w) in f.code.insns.iter().enumerate() {println!("{i:3} {:?} {} {} {}",w.op().unwrap(),w.d(),w.a(),w.b());}
        found+=1;
    }
    assert_eq!(found,2);
    let report=fs::read_to_string(std::env::args().nth(1).unwrap()).unwrap();
    let unit=code(&report);
    let callbacks:Vec<_>=unit.functions.iter().filter(|f|f.source.clone().and_then(|r|report.get(r.start as usize..r.end as usize)).is_some_and(|s|s.len()<120 && s.contains("typeof report[flag]"))).collect();
    assert_eq!(callbacks.len(),1);
    let cb=callbacks[0];
    assert_eq!(cb.code.params,1);
    println!("original callback {:?} params {} regs {} body {:?}",cb.kind,cb.code.params,cb.code.registers,&report[cb.source.as_ref().unwrap().start as usize..cb.source.as_ref().unwrap().end as usize]);
}
