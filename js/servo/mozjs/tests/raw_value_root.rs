/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Rust keeps the address of an object next to its root, for example in a callback, and only a
//! write barrier would tell where the object went. So what is rooted in this way must not move.

use std::ptr;

use mozjs::jsapi::{GCReason, Heap, JSObject, OnNewGlobalHookOption};
use mozjs::jsval::{JSVal, ObjectValue, UndefinedValue};
use mozjs::realm::AutoRealm;
use mozjs::rooted;
use mozjs::rust::wrappers2::{
    AddRawValueRoot, JS_GetElement, JS_NewGlobalObject, RemoveRawValueRoot, JS_GC,
};
use mozjs::rust::{evaluate_script, CompileOptionsWrapper};
use mozjs::rust::{JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS};

#[test]
fn stay_in_place() {
    let engine = JSEngine::init().unwrap();
    let mut runtime = Runtime::new(engine.handle());
    let context = runtime.cx();

    unsafe {
        rooted!(&in(context) let global = JS_NewGlobalObject(
            context,
            &SIMPLE_GLOBAL_CLASS,
            ptr::null_mut(),
            OnNewGlobalHookOption::FireOnNewGlobalHook,
            &*RealmOptions::default(),
        ));
        let mut realm = AutoRealm::new_from_handle(context, global.handle());
        let context = &mut realm;

        // Few of many functions stay, so the collector moves those together.
        rooted!(&in(context) let mut kept = UndefinedValue());
        let options = CompileOptionsWrapper::new(context, c"kept.js".to_owned(), 1);
        let source = "const all = [];
            for (let i = 0; i < 200000; i++) all.push(() => i);
            all.filter((_, i) => i % 100 === 0)";
        evaluate_script(context, global.handle(), source, kept.handle_mut(), options).unwrap();
        rooted!(&in(context) let kept = kept.get().to_object());

        let mut roots: Vec<(Box<Heap<JSVal>>, *mut JSObject)> = Vec::new();
        let mut others = Vec::new();
        for i in 0..2000 {
            rooted!(&in(context) let mut function = UndefinedValue());
            assert!(JS_GetElement(context, kept.handle(), i, function.handle_mut()));
            let function = function.get().to_object();
            if i % 10 != 0 {
                others.push(function);
                continue;
            }
            let root = Box::new(Heap::default());
            root.set(ObjectValue(function));
            assert!(AddRawValueRoot(context, root.get_unsafe(), c"test".as_ptr()));
            roots.push((root, function));
        }

        for _ in 0..3 {
            rooted!(&in(context) let mut none = UndefinedValue());
            let options = CompileOptionsWrapper::new(context, c"drop.js".to_owned(), 1);
            evaluate_script(context, global.handle(), "all.length = 0", none.handle_mut(), options)
                .unwrap();
            JS_GC(context, GCReason::API);
        }

        for (root, function) in &roots {
            assert_eq!(root.get().to_object(), *function);
        }
        let moved = (0..2000).filter(|i| i % 10 != 0).zip(&others).filter(|(i, function)| {
            rooted!(&in(context) let mut now = UndefinedValue());
            assert!(JS_GetElement(context, kept.handle(), *i, now.handle_mut()));
            now.get().to_object() != **function
        });
        println!("{} of {} others moved", moved.count(), others.len());

        for (root, _) in &roots {
            RemoveRawValueRoot(context, root.get_unsafe());
        }
    }
}
