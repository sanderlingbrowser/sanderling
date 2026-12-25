/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Objects of a realm in a compartment of its own reach other realms only in wrappers.

use std::ptr;

use mozjs::context::JSContext;
use mozjs::glue::GetCrossCompartmentWrapper;
use mozjs::jsapi::{
    CompartmentSpecifier, GetArrayBufferByteLength, GetNonCCWObjectGlobal, GetObjectZone,
    GetScriptedCallerGlobal, IsDetachedArrayBufferObject,
    HandleObject as RawHandleObject, HideScriptedCaller, JSContext as RawJSContext, JSObject, JSWrapObjectCallbacks,
    OnNewGlobalHookOption, OpaqueCrossCompartmentWrapper_singleton, UnhideScriptedCaller,
};
use mozjs::jsval::{BooleanValue, JSVal, UndefinedValue};
use mozjs::realm::AutoRealm;
use mozjs::rooted;
use mozjs::rust::wrappers2::{
    ArrayBufferClone, CurrentGlobalOrNull, JS_DefineFunction, JS_DefineProperty,
    JS_GetArrayBufferViewBuffer, JS_GetProperty, JS_NewGlobalObject,
    JS_NewPlainObject, JS_SetWrapObjectCallbacks, JS_StructuredClone, JS_TransplantObject,
    JS_WrapValue, WrapperNew,
};
use mozjs::rust::{
    evaluate_script, CompileOptionsWrapper, Handle, HandleObject, JSEngine, RealmOptions, Runtime,
    SIMPLE_GLOBAL_CLASS,
};

fn run(cx: &mut JSContext, global: HandleObject, script: &str) -> bool {
    rooted!(&in(cx) let mut value = UndefinedValue());
    let options = CompileOptionsWrapper::new(cx, c"test".to_owned(), 1);
    let done = evaluate_script(cx, global, script, value.handle_mut(), options);
    done.is_ok() && value.is_boolean() && value.to_boolean()
}

/// Gives `to` the object that `script` makes in `from`.
fn give(cx: &mut JSContext, from: HandleObject, script: &str, to: HandleObject) {
    rooted!(&in(cx) let mut value = UndefinedValue());
    {
        let mut cx = AutoRealm::new_from_handle(cx, from);
        let options = CompileOptionsWrapper::new(&cx, c"test".to_owned(), 1);
        evaluate_script(&mut cx, from, script, value.handle_mut(), options).unwrap();
    }
    let mut cx = AutoRealm::new_from_handle(cx, to);
    unsafe {
        assert!(JS_WrapValue(&mut cx, value.handle_mut()));
        assert!(JS_DefineProperty(&mut cx, to, c"given".as_ptr(), value.handle(), 0));
    }
}

unsafe extern "C" fn wrap(
    cx: *mut RawJSContext,
    _: RawHandleObject,
    object: RawHandleObject,
) -> *mut JSObject {
    // Only the world has this, and only the page's objects are not opaque.
    let from_world = mozjs::rust::get_object_realm(object.get()) != WORLD.get();
    let handler = if from_world {
        GetCrossCompartmentWrapper()
    } else {
        (&raw const OpaqueCrossCompartmentWrapper_singleton).cast()
    };
    let mut cx = JSContext::from_ptr(ptr::NonNull::new(cx).unwrap());
    WrapperNew(&mut cx, Handle::from_raw(object), handler, ptr::null())
}

/// Whether a script of the world made the call.
unsafe extern "C" fn called_by_world(cx: *mut RawJSContext, _: u32, vp: *mut JSVal) -> bool {
    let caller = GetScriptedCallerGlobal(cx);
    assert!(!caller.is_null());
    *vp = BooleanValue(mozjs::rust::get_object_realm(caller) == WORLD.get());
    true
}

/// Hides the script that calls it, but not the one it runs.
unsafe extern "C" fn hide(cx: *mut RawJSContext, _: u32, vp: *mut JSVal) -> bool {
    HideScriptedCaller(cx);
    assert!(GetScriptedCallerGlobal(cx).is_null());
    let mut context = JSContext::from_ptr(ptr::NonNull::new(cx).unwrap());
    let context = &mut context;
    rooted!(&in(context) let global = CurrentGlobalOrNull(context));
    let result = run(context, global.handle(), "!calledByWorld()");
    UnhideScriptedCaller(cx);
    assert!(!GetScriptedCallerGlobal(cx).is_null());
    *vp = BooleanValue(result);
    true
}

static CALLBACKS: JSWrapObjectCallbacks = JSWrapObjectCallbacks { wrap: Some(wrap), preWrap: None };

thread_local! {
    static WORLD: std::cell::Cell<*mut mozjs::jsapi::Realm> =
        const { std::cell::Cell::new(ptr::null_mut()) };
}

#[test]
fn compartments() {
    let engine = JSEngine::init().unwrap();
    let mut runtime = Runtime::new(engine.handle());
    let cx = runtime.cx();
    let hook = OnNewGlobalHookOption::FireOnNewGlobalHook;
    unsafe {
        JS_SetWrapObjectCallbacks(cx, &CALLBACKS);
        let class = &SIMPLE_GLOBAL_CLASS;
        let options = RealmOptions::default();
        rooted!(&in(cx) let page =
            JS_NewGlobalObject(cx, class, ptr::null_mut(), hook, &*options));
        let mut options = RealmOptions::default();
        options.creationOptions_.compSpec_ = CompartmentSpecifier::NewCompartmentInExistingZone;
        options.creationOptions_.__bindgen_anon_1.zone_ = GetObjectZone(page.get());
        rooted!(&in(cx) let world =
            JS_NewGlobalObject(cx, class, ptr::null_mut(), hook, &*options));
        WORLD.set(mozjs::rust::get_object_realm(world.get()));

        // An object keeps its side of the wall whatever its prototype is.
        for proto in ["Object.prototype", "null"] {
            let make = format!("Object.create({proto}, {{ secret: {{ value: 1 }} }})");
            give(cx, world.handle(), &make, page.handle());
            let mut cx = AutoRealm::new_from_handle(cx, page.handle());
            assert!(run(
                &mut cx,
                page.handle(),
                "given.secret === undefined && !('secret' in given) && typeof given === 'object' &&
                Object.getPrototypeOf(given) === null && Reflect.ownKeys(given).length === 0 &&
                (given.secret = 2, given.secret === undefined)",
            ));
        }
        give(cx, world.handle(), "(() => 1)", page.handle());
        {
            let mut cx = AutoRealm::new_from_handle(cx, page.handle());
            assert!(run(&mut cx, page.handle(), "typeof given === 'object'"));
        }

        give(
            cx,
            page.handle(),
            "var last;
            var object = {
                list: [1, 2, 3],
                make: class { constructor(a) { this.a = a } },
                self(x) { last = x; return this === object ? x : 'not this' },
                fail() { throw new TypeError('no') },
                get computed() { return this.list },
            };
            object",
            world.handle(),
        );
        {
            let mut cx = AutoRealm::new_from_handle(cx, world.handle());
            assert!(run(
                &mut cx,
                world.handle(),
                "var own = { own: 1 };
                var error;
                try { given.fail() } catch (e) { error = e }
                given.list === given.list && given.computed === given.list &&
                Array.isArray(given.list) && !(given.list instanceof Array) &&
                [...given.list].join() === '1,2,3' && JSON.stringify(given.list) === '[1,2,3]' &&
                given.self(own) === own && given.self(given.list) === given.list &&
                typeof given.self === 'function' && new given.make(5).a === 5 &&
                error.message === 'no' && !(error instanceof TypeError) &&
                (given.added = own, given.added === own) &&
                Object.keys(given).join() === 'list,make,self,fail,computed,added' &&
                Object.getOwnPropertyDescriptor(given, 'list').value === given.list &&
                delete given.added && given.added === undefined",
            ));

            // A copy belongs to the realm it is made for.
            rooted!(&in(cx) let mut list = UndefinedValue());
            let options = CompileOptionsWrapper::new(&cx, c"test".to_owned(), 1);
            evaluate_script(&mut cx, world.handle(), "given.list", list.handle_mut(), options)
                .unwrap();
            rooted!(&in(cx) let mut copy = UndefinedValue());
            assert!(JS_StructuredClone(
                &mut cx,
                list.handle(),
                copy.handle_mut(),
                ptr::null(),
                ptr::null_mut(),
            ));
            assert_eq!(GetNonCCWObjectGlobal(copy.to_object()), world.get());
            let flags = 0;
            assert!(JS_DefineProperty(&mut cx, world.handle(), c"copy".as_ptr(), copy.handle(), flags));
            assert!(run(&mut cx, world.handle(), "copy instanceof Array && copy.length === 3"));
        }
        // The bytes of a view can be read from the other side.
        give(cx, page.handle(), "bytes = new Uint8Array([1, 2, 3])", world.handle());
        {
            let mut cx = AutoRealm::new_from_handle(cx, world.handle());
            rooted!(&in(cx) let mut view = UndefinedValue());
            assert!(JS_GetProperty(&mut cx, world.handle(), c"given".as_ptr(), view.handle_mut()));
            rooted!(&in(cx) let view = view.to_object());
            let mut shared = true;
            let buffer = JS_GetArrayBufferViewBuffer(&mut cx, view.handle(), &mut shared);
            rooted!(&in(cx) let buffer = buffer);
            assert!(!shared && !IsDetachedArrayBufferObject(buffer.get()));
            assert_eq!(GetArrayBufferByteLength(buffer.get()), 3);
            let copy = ArrayBufferClone(&mut cx, buffer.handle(), 1, 2);
            assert_eq!(GetNonCCWObjectGlobal(copy), world.get());
            assert_eq!(GetArrayBufferByteLength(copy), 2);
        }
        {
            let mut cx = AutoRealm::new_from_handle(cx, page.handle());
            assert!(run(&mut cx, page.handle(), "last === object.list"));
            let name = c"calledByWorld".as_ptr();
            let made =
                JS_DefineFunction(&mut cx, page.handle(), name, Some(called_by_world), 0, 0);
            assert!(!made.is_null());
            let name = c"hide".as_ptr();
            assert!(!JS_DefineFunction(&mut cx, page.handle(), name, Some(hide), 0, 0).is_null());
            assert!(run(&mut cx, page.handle(), "!calledByWorld() && hide()"));
        }

        // The caller is the script that runs, also where the call goes through a wrapper.
        let make = "({ direct: calledByWorld, between: () => calledByWorld() })";
        give(cx, page.handle(), make, world.handle());
        let mut cx = AutoRealm::new_from_handle(cx, world.handle());
        assert!(run(&mut cx, world.handle(), "given.direct() && !given.between()"));

        // An object that stands for another one from now on is of that one's realm.
        rooted!(&in(cx) let new = JS_NewPlainObject(&mut cx));
        let mut cx = AutoRealm::new_from_handle(&mut cx, page.handle());
        rooted!(&in(cx) let old = JS_NewPlainObject(&mut cx));
        assert_eq!(GetNonCCWObjectGlobal(old.get()), page.get());
        assert_eq!(JS_TransplantObject(&mut cx, old.handle(), new.handle()), old.get());
        assert_eq!(GetNonCCWObjectGlobal(old.get()), world.get());
        assert_eq!(GetNonCCWObjectGlobal(new.get()), page.get());
    }
}
