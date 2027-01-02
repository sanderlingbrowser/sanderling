/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

use std::ptr;

use mozjs::conversions::{ConversionBehavior, FromJSValConvertible};
use mozjs::jsapi::OnNewGlobalHookOption;
use mozjs::jsval::UndefinedValue;
use mozjs::realm::AutoRealm;
use mozjs::rooted;
use mozjs::rust::wrappers2::JS_NewGlobalObject;
use mozjs::rust::{evaluate_script, CompileOptionsWrapper};
use mozjs::rust::{JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS};

/// Arrays are read without an iterator, and no script can tell.
#[test]
fn arrays_without_iterators() {
    let engine = JSEngine::init().unwrap();
    let mut runtime = Runtime::new(engine.handle());
    let context = runtime.cx();
    let h_option = OnNewGlobalHookOption::FireOnNewGlobalHook;
    let c_option = RealmOptions::default();
    unsafe {
        rooted!(&in(context) let global = JS_NewGlobalObject(
            context,
            &SIMPLE_GLOBAL_CLASS,
            ptr::null_mut(),
            h_option,
            &*c_option,
        ));
        let mut realm = AutoRealm::new_from_handle(context, global.handle());
        let context = &mut realm;
        rooted!(&in(context) let mut rval = UndefinedValue());
        for (script, numbers) in [
            ("[]", &[][..]),
            ("[4, '5', 6.7]", &[4, 5, 6]),
            // Holes are looked up in the prototype.
            ("[1, , 3]", &[1, 0, 3]),
            ("var a = new Array(3); a[2] = 9; a", &[0, 0, 9]),
            ("new Float32Array([1.5, 2])", &[1, 2]),
            ("'12'.split('')", &[1, 2]),
            ("(function() { return arguments })(7, 8)", &[7, 8]),
            // Elements change while others are converted.
            ("var b = [{ valueOf() { b[1] = 20; b.push(30); return 10 } }, 2]; b", &[10, 20, 30]),
            ("var c = [{ valueOf() { c.length = 1; return 1 } }, 2, 3]; c", &[1]),
            ("Object.defineProperty([1, 2], 1, { get() { return 5 } })", &[1, 5]),
            ("Object.assign([1, 2], { [Symbol.iterator]: () => [3].values() })", &[3]),
            ("class D extends Array { *[Symbol.iterator]() { yield 6 } } D.of(1, 2)", &[6]),
            // A new `next` counts from the next iteration on.
            ("var P = Object.getPrototypeOf([].values()), old = P.next; \
                [{ valueOf() { P.next = () => ({ done: true }); return 1 } }, 2]", &[1, 2]),
            ("[1, 2]", &[]),
            ("P.next = old; [1, 2]", &[1, 2]),
            ("Array.prototype[Symbol.iterator] = function* () { yield this.length }; [5, 5]", &[2]),
        ] {
            let options = CompileOptionsWrapper::new(&context, c"test".to_owned(), 1);
            let result =
                evaluate_script(context, global.handle(), script, rval.handle_mut(), options);
            assert!(result.is_ok(), "{script}");
            let converted =
                Vec::<i32>::from_jsval(context, rval.handle(), ConversionBehavior::Default);
            let converted = converted.unwrap();
            assert_eq!(converted.get_success_value().map(Vec::as_slice), Some(numbers), "{script}");
        }
    }
}
