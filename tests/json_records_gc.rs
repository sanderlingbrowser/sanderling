use std::ptr;

use js::jsapi::{GCReason, JSGCParamKey, OnNewGlobalHookOption};
use js::jsval::UndefinedValue;
use js::realm::AutoRealm;
use js::rooted;
use js::rust::wrappers2::{JS_GetGCParameter, JS_NewGlobalObject, JS_GC};
use js::rust::{evaluate_script, CompileOptionsWrapper, JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS};

#[test]
fn short_json_views_do_not_keep_their_parent_buffers() {
    let engine = JSEngine::init().unwrap();
    let mut runtime = Runtime::new(engine.handle());
    let context = runtime.cx();
    unsafe {
        rooted!(&in(context) let global = JS_NewGlobalObject(context, &SIMPLE_GLOBAL_CLASS, ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*RealmOptions::default()));
        let mut realm = AutoRealm::new_from_handle(context, global.handle());
        let (global, context) = realm.global_and_reborrow();
        let mut after_gc = |script: &str| {
            rooted!(&in(context) let mut result = UndefinedValue());
            let options = CompileOptionsWrapper::new(context, c"json-records.js".to_owned(), 1);
            evaluate_script(context, global, script, result.handle_mut(), options).expect("script completes");
            JS_GC(context, GCReason::API);
            JS_GetGCParameter(context, JSGCParamKey::JSGC_BYTES)
        };
        let baseline = after_gc("1");
        let kept = after_gc(r#"
            for (let i=0; i<96; ++i) {
                let text = JSON.stringify({name:"retained field "+i, score:i});
                let view = ("x".repeat(1 << 20) + text).slice(1 << 20);
                for (let j=0; j<3; ++j) {
                    let row = JSON.parse(view);
                    if (row.name !== "retained field "+i || row.score !== i) throw 1;
                    row.name = "changed";
                }
            } 1
        "#);
        assert!(kept.saturating_sub(baseline) < 12 << 20, "kept {} MiB", kept >> 20);
        after_gc(r#"
            for (let i=95; i>=0; --i) {
                let row = JSON.parse(JSON.stringify({name:"retained field "+i, score:i}));
                if (row.name !== "retained field "+i || row.score !== i) throw 2;
            } 1
        "#);
    }
}
