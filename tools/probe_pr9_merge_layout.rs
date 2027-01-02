#[cfg(test)]
mod pr9_merge_layout {
    use super::*;
    use j8bytecode::{Code, Insn, Table, Unit};
    use j8compiler::{Compile, DebugInfo};
    use j8executor::{Called, MachineJob, Source as Input};

    #[test]
    fn exact() {
        use std::{mem::{MaybeUninit,offset_of,size_of,size_of_val},sync::Arc};
        let inner=Arc::new(Code::default());
        let raw=unsafe {std::mem::transmute_copy::<Arc<Code>,usize>(&inner)};
        let head=Arc::as_ptr(&inner) as usize-raw;
        let mut vec=Vec::<MaybeUninit<Merged<'static>>>::with_capacity(7);
        vec.extend([MaybeUninit::uninit(); 2]);
        assert_eq!(size_of_val(&vec),24);
        let fields=unsafe{std::mem::transmute_copy::<_,[usize;3]>(&vec)};
        let vptr=8*fields.iter().position(|&v|v==vec.as_ptr() as usize).unwrap();
        let vlen=8*fields.iter().position(|&v|v==2).unwrap();
        assert_eq!(size_of::<Table<Insn>>(),16);
        println!("LAYOUT job={} child={} pc={} data={} count={} vptr={vptr} vlen={vlen} stride={} called={} up={}",
            offset_of!(MachineJob,source)+offset_of!(Input,code),offset_of!(Called,source)+offset_of!(Input,code),offset_of!(Called,pc),
            head+offset_of!(Code,insns)+Table::<Insn>::START,head+offset_of!(Code,insns)+8-Table::<Insn>::START,
            size_of::<Merged>(),offset_of!(Merged,called),offset_of!(Merged,up));
        for (kind,text) in [("twins",std::fs::read_to_string(std::env::var("TWIN_SOURCE").unwrap()).unwrap()),
                            ("report",std::fs::read_to_string(std::env::var("REPORT_SOURCE").unwrap()).unwrap())] {
            let unit=Unit::compile(&j8framework::Source{text:&text,file:""},j8framework::CodeKind::Script,DebugInfo::Omit).unwrap();
            for f in &unit.functions {
                let source=f.source.clone().and_then(|r|text.get(r.start as usize..r.end as usize));
                let key=if kind=="twins" && matches!(&*f.name,"every"|"everyValue") {&*f.name}
                    else if kind=="report" && source.is_some_and(|s|s.len()<120 && s.contains("typeof report[flag]")) {"predicate"}
                    else {continue};
                println!("CODE {key} {}",f.code.insns.iter().map(|w|format!("{:x}",w.bits())).collect::<Vec<_>>().join(","));
            }
        }
    }
}
