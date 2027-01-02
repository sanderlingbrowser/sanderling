#[cfg(test)]
mod pr9_report_tier_layout {
    use super::*;
    use j8bytecode::{Code,Insn,Table,Unit};
    use j8compiler::{Compile,DebugInfo};
    use core::mem::{offset_of,size_of};

    #[test]
    fn exact() {
        let c=Arc::new(Code::default());
        let raw=unsafe {core::mem::transmute_copy::<_,usize>(&c)};
        let header=Arc::as_ptr(&c) as usize-raw;
        assert_eq!(size_of::<Option<Enter>>(),8);
        println!("LAYOUT body={} code={} enter={} id={} words={} length={} handlers={} prepared={} loops={} ptr={} len={} threshold={}",
                 offset_of!(Loaded,body),offset_of!(crate::Body,code),offset_of!(ExecutionData,heat)+offset_of!(Heat,enter),offset_of!(Loaded,id),
                 header+offset_of!(Code,insns)+Table::<Insn>::START,header+offset_of!(Code,insns)+8-Table::<Insn>::START,
                 offset_of!(ExecutionData,handlers),offset_of!(Loaded,prepared),offset_of!(ExecutionData,loops),Table::<Insn>::START,8-Table::<Insn>::START,
                 offset_of!(Executor,machine_threshold));
        for label in ["original","observer"] {
            let text=std::fs::read_to_string(std::path::Path::new(&std::env::var("REPORTS").unwrap()).join(format!("{label}.js"))).unwrap();
            let unit=Unit::compile(&j8framework::Source{text:&text,file:""},j8framework::CodeKind::Script,DebugInfo::Omit).unwrap();
            for f in &unit.functions {
                if matches!(&*f.name,"read"|"add") {
                    println!("CODE {label} {} {}",&*f.name,f.code.insns.iter().map(|w|format!("{:x}",w.bits())).collect::<Vec<_>>().join(","));
                }
            }
        }
    }
}
