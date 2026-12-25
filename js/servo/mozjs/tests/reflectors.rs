/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Objects for the elements of a page: they keep their data in a reserved slot, survive with it
//! and with what scripts give them, and tell when they are gone.

use std::ffi::{CStr, CString};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicUsize, Ordering};

use mozjs::context::JSContext;
use mozjs::conversions::jsstr_to_string;
use mozjs::glue::{CallObjectTracer, JS_GetReservedSlot};
use mozjs::jsapi::{
    GCContext, GCReason, GCTraceKindToAscii, HandleValueArray, Heap, JSClass, JSClassOps, JSObject, JSTracer, JS_SetReservedSlot, OnNewGlobalHookOption, TraceKind, JSCLASS_FOREGROUND_FINALIZE,
    JSCLASS_RESERVED_SLOTS_MASK, JSCLASS_RESERVED_SLOTS_SHIFT, JSPROP_ENUMERATE,
};
use mozjs::jsval::{ObjectValue, PrivateValue, StringValue, UndefinedValue};
use mozjs::realm::AutoRealm;
use mozjs::gc::ValueArray;
use mozjs::rooted;
use mozjs::rust::wrappers2::{JS_DefineProperty, JS_DefineProperty3, JS_NewGlobalObject, JS_NewObjectWithGivenProto, JS_NewPlainObject, JS_NewStringCopyZ, JS_GC, NewArrayObject};
use mozjs::rust::{evaluate_script, get_object_class, CompileOptionsWrapper, JSEngine, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS};

struct Node {
    number: i32,
    next: Heap<*mut JSObject>,
}

static GONE: AtomicUsize = AtomicUsize::new(0);

unsafe fn node<'a>(object: *mut JSObject) -> Option<&'a Node> {
    let mut slot = UndefinedValue();
    JS_GetReservedSlot(object, 0, &mut slot);
    (!slot.is_undefined()).then(|| &*slot.to_private().cast())
}

unsafe extern "C" fn trace(trc: *mut JSTracer, object: *mut JSObject) {
    if let Some(node) = node(object) {
        let kind = GCTraceKindToAscii(TraceKind::Object);
        CallObjectTracer(trc, ptr::from_ref(&node.next).cast_mut(), kind);
    }
}

unsafe extern "C" fn finalize(_: *mut GCContext, object: *mut JSObject) {
    if let Some(node) = node(object) {
        drop(Box::from_raw(ptr::from_ref(node).cast_mut()));
        GONE.fetch_add(1, Ordering::Relaxed);
    }
}

static OPS: JSClassOps = JSClassOps {
    addProperty: None,
    delProperty: None,
    enumerate: None,
    newEnumerate: None,
    resolve: None,
    mayResolve: None,
    finalize: Some(finalize),
    call: None,
    construct: None,
    trace: Some(trace),
};

const fn class(name: &'static CStr, slots: u32) -> JSClass {
    JSClass { name: name.as_ptr(), flags: JSCLASS_FOREGROUND_FINALIZE | slots << JSCLASS_RESERVED_SLOTS_SHIFT, cOps: &OPS, spec: ptr::null(), ext: ptr::null(), oOps: ptr::null() }
}

/// Classes by the number of slots of their objects. The last slot holds the number as a string,
/// if it is not the first.
static CLASSES: [JSClass; 4] = [class(c"Text", 1), class(c"Element", 2), class(c"Form", 3), class(c"Document", 9)];

fn slot_count(class: &JSClass) -> u32 {
    class.flags >> JSCLASS_RESERVED_SLOTS_SHIFT & JSCLASS_RESERVED_SLOTS_MASK
}

unsafe fn is_right(context: &JSContext, object: *mut JSObject, number: i32) -> bool {
    let class = &CLASSES[number as usize % CLASSES.len()];
    let slots = slot_count(class);
    let mut last = UndefinedValue();
    JS_GetReservedSlot(object, slots - 1, &mut last);
    let mut none = UndefinedValue();
    JS_GetReservedSlot(object, slots, &mut none);
    let text = || jsstr_to_string(context, NonNull::new(last.to_string()).unwrap());
    ptr::eq(get_object_class(object), class) && node(object).unwrap().number == number && none.is_undefined() && (slots == 1 || text() == number.to_string())
}

#[test]
fn reflectors() {
    const COUNT: i32 = 3000;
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
        let (global, context) = realm.global_and_reborrow();

        // A chain, of which the script only holds the last one.
        rooted!(&in(context) let proto = JS_NewPlainObject(context));
        rooted!(&in(context) let mut last = ptr::null_mut::<JSObject>());
        for number in 0..COUNT {
            let class = &CLASSES[number as usize % CLASSES.len()];
            rooted!(&in(context) let object = JS_NewObjectWithGivenProto(context, class, proto.handle()));
            assert!(node(object.get()).is_none());
            let slots = slot_count(class);
            if slots > 1 {
                let text = CString::new(number.to_string()).unwrap();
                let text = StringValue(&*JS_NewStringCopyZ(context, text.as_ptr()));
                JS_SetReservedSlot(object.get(), slots - 1, &text);
            }
            let data = Box::new(Node { number, next: Heap::default() });
            data.next.set(last.get());
            JS_SetReservedSlot(object.get(), 0, &PrivateValue(Box::into_raw(data).cast()));
            assert!(is_right(context, object.get(), number));
            last.set(object.get());
        }
        // Whichever way the engine gets one that no script has seen, it is one object.
        {
            rooted!(&in(context) let pair = ValueArray::<3>::new([ObjectValue(last.get()), ObjectValue(last.get()), ObjectValue(node(last.get()).unwrap().next.get())]));
            rooted!(&in(context) let array = NewArrayObject(context, &HandleValueArray::from(&pair)));
            assert!(JS_DefineProperty3(context, global, c"three".as_ptr(), array.handle(), JSPROP_ENUMERATE.into()));
        }
        rooted!(&in(context) let mut held = ObjectValue(last.get()));
        let name = c"last".as_ptr();
        assert!(JS_DefineProperty(context, global, name, held.handle(), JSPROP_ENUMERATE.into()));

        let run = |context: &mut JSContext, script: &str| {
            rooted!(&in(context) let mut rval = UndefinedValue());
            let options = CompileOptionsWrapper::new(context, c"reflectors.js".to_owned(), 1);
            evaluate_script(context, global, script, rval.handle_mut(), options).unwrap();
            rval.to_int32()
        };
        assert_eq!(run(context, "three.push(last); three.indexOf(last) + new Set(three).size * 10 + three.lastIndexOf(last)"), 23);
        assert_eq!(run(context, "three = null; 1"), 1);
        // More properties than an object has room for, of all kinds, and another object like it.
        let given = run(
            context,
            "var mark = Symbol(); for (let i = 0; i < 9; i++) last['p' + i] = { i };
            Object.defineProperty(last, 'sum', { get() { return this.p8.i + this[mark]; } });
            last[mark] = 30; last[4] = 'four'; Object.keys(last).length;",
        );
        assert_eq!(given, 10);

        for round in 0..3 {
            JS_GC(context, GCReason::API);
            assert_eq!(GONE.load(Ordering::Relaxed), 0, "round {round}");
            assert_eq!(run(context, "last.sum + last[4].length"), 42);
            // The chain is whole.
            let mut at = last.get();
            for number in (0..COUNT).rev() {
                assert!(is_right(context, at, number));
                at = node(at).unwrap().next.get();
            }
            assert!(at.is_null());
        }
        assert_eq!(run(context, "delete last.p0; Object.freeze(last); last.p0 = 1; Object.keys(last).length"), 9);

        // Without its end, all of the chain is garbage, but for the half that the middle holds.
        let mut middle = last.get();
        while node(middle).unwrap().number >= COUNT / 2 {
            middle = node(middle).unwrap().next.get();
        }
        last.set(middle);
        held.set(UndefinedValue());
        assert_eq!(run(context, "last = null; 1"), 1);
        JS_GC(context, GCReason::API);
        assert_eq!(GONE.load(Ordering::Relaxed) as i32, COUNT - COUNT / 2);
        assert_eq!(node(last.get()).unwrap().number, COUNT / 2 - 1);
    }
    drop(runtime);
    assert_eq!(GONE.load(Ordering::Relaxed) as i32, COUNT);
}
