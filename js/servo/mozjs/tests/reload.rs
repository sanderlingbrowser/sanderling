/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this file,
 * You can obtain one at http://mozilla.org/MPL/2.0/. */

//! A script that a page loads again must do what it did the first time.

use std::ptr;

use mozjs::jsapi::OnNewGlobalHookOption;
use mozjs::jsval::UndefinedValue;
use mozjs::realm::AutoRealm;
use mozjs::rooted;
use mozjs::rust::wrappers2::JS_NewGlobalObject;
use mozjs::rust::{
    evaluate_script, CompileOptionsWrapper, JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS,
};

/// Its value in a new realm, or none if it does not compile or throws.
fn run(runtime: &mut Runtime, scripts: &[&str]) -> Option<i32> {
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
        let (global, context) = realm.global_and_reborrow();
        rooted!(&in(context) let mut rval = UndefinedValue());
        for (line, script) in scripts.iter().enumerate() {
            let options =
                CompileOptionsWrapper::new(&context, c"reload.js".to_owned(), line as u32 + 1);
            evaluate_script(context, global, script, rval.handle_mut(), options).ok()?;
        }
        Some(rval.to_int32())
    }
}

#[test]
fn reload() {
    let engine = JSEngine::init().unwrap();
    let mut runtime = Runtime::new(engine.handle());
    // Long enough to be kept.
    let long = |s: &str| format!("{s}\n//{}", "x".repeat(5000));
    let library = long(
        "var made = 0; var api = (function () {
            let n = 0;
            class Counter { #by = 2; up() { return n += this.#by; } }
            function nested() { return () => { made++; return new Counter().up(); }; }
            const o = { get next() { return nested()(); }, late(x) { return [x].map((v) => v + n)[0]; } };
            return o;
        })(); api.next;",
    );
    for _ in 0..3 {
        // Nothing of an earlier page is left: neither what the closures keep nor the globals.
        assert_eq!(run(&mut runtime, &[&library]), Some(2));
        assert_eq!(run(&mut runtime, &[&library, "api.next; api.next + made"]), Some(9));
        // `late` is compiled in a later page than the rest.
        assert_eq!(run(&mut runtime, &[&library, "api.late(40)"]), Some(42));
    }
    // The same text further down a page, and twice in one.
    assert_eq!(run(&mut runtime, &["1", "1", &library]), Some(2));
    assert_eq!(run(&mut runtime, &[&library, &library]), Some(2));
    // One that differs in a letter.
    let other = library.replace("#by = 2", "#by = 3");
    assert_eq!(run(&mut runtime, &[&other]), Some(3));
    assert_eq!(run(&mut runtime, &[&library]), Some(2));
    // What does not compile does not the second time either.
    let wrong = long("var a = ;");
    assert_eq!(run(&mut runtime, &[&wrong]), None);
    assert_eq!(run(&mut runtime, &[&wrong]), None);
}
