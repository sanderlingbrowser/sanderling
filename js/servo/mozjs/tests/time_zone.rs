/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Dates are in the time zone that Windows is set to.

#![cfg(windows)]

use std::ffi::c_void;
use std::ptr;

use mozjs::jsapi::OnNewGlobalHookOption;
use mozjs::jsval::UndefinedValue;
use mozjs::realm::AutoRealm;
use mozjs::rooted;
use mozjs::rust::wrappers2::JS_NewGlobalObject;
use mozjs::rust::{evaluate_script, CompileOptionsWrapper, JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS};

#[repr(C)]
#[derive(Default)]
struct SystemTime {
    parts: [u16; 8],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemTime(time: *mut SystemTime);
    fn SystemTimeToTzSpecificLocalTime(zone: *const c_void, time: *const SystemTime, local: *mut SystemTime) -> i32;
}

/// Minutes since the start of the month.
fn minutes(time: &SystemTime) -> i32 {
    let [_, _, _, day, hour, minute, ..] = time.parts.map(i32::from);
    (day * 24 + hour) * 60 + minute
}

#[test]
fn time_zone() {
    // This would come first.
    unsafe { std::env::remove_var("TZ") };
    let (mut time, mut local) = (SystemTime::default(), SystemTime::default());
    unsafe {
        GetSystemTime(&mut time);
        // In the middle of a month, so that both are in the same one.
        time.parts[3] = 15;
        assert_ne!(SystemTimeToTzSpecificLocalTime(ptr::null(), &time, &mut local), 0);
    }
    let [year, month, _, day, ..] = time.parts;
    let expected = minutes(&time) - minutes(&local);

    let engine = JSEngine::init().unwrap();
    let mut runtime = Runtime::new(engine.handle());
    let context = runtime.cx();
    unsafe {
        rooted!(&in(context) let global = JS_NewGlobalObject(context, &SIMPLE_GLOBAL_CLASS, ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*RealmOptions::default()));
        let mut realm = AutoRealm::new_from_handle(context, global.handle());
        let (global, context) = realm.global_and_reborrow();
        rooted!(&in(context) let mut rval = UndefinedValue());
        let options = CompileOptionsWrapper::new(context, c"time_zone.js".to_owned(), 1);
        let script = format!("new Date(Date.UTC({year}, {month} - 1, {day}, 12)).getTimezoneOffset()");
        evaluate_script(context, global, &script, rval.handle_mut(), options).unwrap();
        assert!(rval.is_number());
        assert_eq!(rval.to_number() as i32, expected);
        println!("{expected} minutes");
    }
}
