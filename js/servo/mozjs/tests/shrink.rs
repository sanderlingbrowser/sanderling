/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! One collection gives the memory back when most objects are gone, also if a few are left all over it.

use std::ptr;

use mozjs::jsapi::{GCReason, JSGCParamKey, OnNewGlobalHookOption};
use mozjs::jsval::UndefinedValue;
use mozjs::realm::AutoRealm;
use mozjs::rooted;
use mozjs::rust::wrappers2::{JS_GetGCParameter, JS_NewGlobalObject, JS_GC};
use mozjs::rust::{evaluate_script, CompileOptionsWrapper, JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS};

#[test]
fn shrink() {
    let engine = JSEngine::init().unwrap();
    let mut runtime = Runtime::new(engine.handle());
    let context = runtime.cx();
    unsafe {
        rooted!(&in(context) let global = JS_NewGlobalObject(context, &SIMPLE_GLOBAL_CLASS, ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*RealmOptions::default()));
        let mut realm = AutoRealm::new_from_handle(context, global.handle());
        let (global, context) = realm.global_and_reborrow();
        let mut after = |script: &str| {
            rooted!(&in(context) let mut rval = UndefinedValue());
            let options = CompileOptionsWrapper::new(context, c"shrink.js".to_owned(), 1);
            evaluate_script(context, global, script, rval.handle_mut(), options).unwrap();
            JS_GC(context, GCReason::API);
            JS_GetGCParameter(context, JSGCParamKey::JSGC_BYTES) >> 20
        };
        let all = after("var all = Array.from({ length: 200000 }, (_, i) => ({ i })); 1");
        assert!(all > 16, "{all}");
        let few = after("all = all.filter((_, i) => i % 500 === 0); 1");
        assert!(few < 6, "{few}");
        assert_eq!(after("if (all.length !== 400 || all.some((o, i) => o.i !== i * 500)) throw 1; 1"), few);
    }
}
