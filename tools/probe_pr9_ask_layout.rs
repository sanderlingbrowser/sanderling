#[cfg(test)]
mod pr9_ask_layout {
    use super::*;

    #[test]
    fn exact() {
        use core::cell::{Cell,OnceCell};
        use core::mem::{offset_of,size_of};
        use j8bytecode::Table;
        type Calls = Table<(u32,ic::CallIc)>;
        let table: Calls = [(14,ic::CallIc::default())].into_iter().collect();
        let cell = OnceCell::from(table);
        let start = cell.get().unwrap() as *const Calls as usize - &raw const cell as usize;
        assert_eq!(size_of::<OnceCell<Calls>>(),size_of::<Calls>());
        assert_eq!(size_of::<crate::Lent<Arc<j8bytecode::Code>>>(),8);
        assert_eq!(size_of::<OnceCell<Box<crate::Body>>>(),8);
        println!("ASK body={} code={} twin={} id={} calls={} entry_pc={} entry_ic={} entry_size={} loops={} handlers={} ptr={} len={} count={} samples={} found={} better={} threshold={}",
                 offset_of!(Loaded,body),offset_of!(crate::Body,code),offset_of!(Loaded,twin),offset_of!(Loaded,id),
                 offset_of!(ExecutionData,calls)+start,offset_of!((u32,ic::CallIc),0),offset_of!((u32,ic::CallIc),1),size_of::<(u32,ic::CallIc)>(),
                 offset_of!(ExecutionData,loops),offset_of!(ExecutionData,handlers),Table::<Cell<u32>>::START,8-Table::<Cell<u32>>::START,
                 offset_of!(ExecutionData,heat)+offset_of!(Heat,count), offset_of!(ExecutionData,heat)+offset_of!(Heat,samples),
                 offset_of!(ExecutionData,heat)+offset_of!(Heat,found),offset_of!(ExecutionData,heat)+offset_of!(Heat,better),offset_of!(Executor,machine_threshold));
        crate::ic::pr9_ask_ic();
    }
}
