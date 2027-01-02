use j8builtins::Builtins;
use j8cranelift::Cranelift;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, ObjectBrand, Source};
use j8platform::DefaultPlatform;

#[test]
fn callback_closures_are_not_retained_by_the_local_twin_or_its_shared_shelf() {
    let platform = DefaultPlatform::default();
    let executor = Executor::default().with_wasm_tier(Cranelift::after(400));
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let first = isolate.create_context(&Builtins);
    let second = isolate.create_context(&Builtins);
    let warm = Source { file:"", text:r#"
        globalThis.keys = ["a","b","c","d","e"];
        globalThis.make = row => key => typeof row[key] === "boolean";
        globalThis.callback = make({a:false,b:false,c:true,d:true,e:false});
        for (let n=0;n<10000;n++) {
            if (!keys.every(callback)) throw Error("bad callback");
        }
    "# };
    executor.eval(&mut isolate,&first,&warm).unwrap();
    let old = isolate.enter(&first,&executor,|a| {
        let cb = a.get_named(a.context.global.into(),"callback").unwrap().as_object().unwrap();
        a.mc.weak::<ObjectBrand>(cb)
    });
    executor.eval(&mut isolate,&first,&Source {file:"",text:"callback=null;"}).unwrap();
    for _ in 0..3 { isolate.collect(); }
    assert!(old.is_cleared(), "compiled code kept the former callback's closure alive");
    let replace = Source {file:"",text:r#"
        const yes = make({a:true,b:true,c:false,d:false,e:false});
        const no = make({a:true,b:1,c:true,d:true,e:true});
        for (let n=0;n<1200;n++) {
            if (!keys.every(yes) || keys.every(no)) throw Error("wrong captured row after collection");
        }
        const boom = {};
        try { keys.every(() => { throw boom; }); throw Error("lost throw"); } catch (e) { if (e!==boom) throw e; }
        const later={test(v,i,xs) {return xs===keys && xs[i]===v;}};
        if (!keys.every(later.test)) throw Error("stale target");
    "# };
    executor.eval(&mut isolate,&first,&replace).unwrap();
    executor.eval(&mut isolate,&second,&warm).unwrap();
    for _ in 0..2 { isolate.collect(); }
    executor.eval(&mut isolate,&second,&replace).unwrap();
}
