//! What pages must not be able to do to the program around the engine: each of these once crashed it, read what it should not, or ran what it should not.

use ::std::ffi::{c_char, c_void};
use ::std::ptr;
use mozjs::context::JSContext;
use mozjs::jsapi::{CloneDataPolicy, ColumnNumberOneOrigin, CompartmentSpecifier, CheckedUnwrapStatic, GetArrayBufferByteLength, GetObjectZone, IsDetachedArrayBufferObject, Handle, JSObject, JSScript, JSStructuredCloneCallbacks, JS_STRUCTURED_CLONE_VERSION, MutableHandle, OnNewGlobalHookOption, OpaqueCrossCompartmentWrapper_singleton, SetScriptPrivate, StructuredCloneScope, SupportUnscopables, TransferableOwnership, Value};
use mozjs::jsval::{ObjectValue, UndefinedValue};
use mozjs::realm::AutoRealm;
use mozjs::rooted;
use mozjs::rust::wrappers2 as w;
use mozjs::rust::{evaluate_script, transform_str_to_source_text, transform_u16_to_source_text, CompileOptionsWrapper, EnvironmentChain, HandleObject, HandleValue, JSAutoStructuredCloneBufferWrapper, JSEngine, JSEngineHandle, MutableHandleValue, RealmOptions, Runtime, SIMPLE_GLOBAL_CLASS};

fn with(f: impl FnOnce(&mut JSContext, HandleObject)) {
    with_engine(engine(), f);
}

/// There is one for all tests.
fn engine() -> JSEngineHandle {
    static ENGINE: ::std::sync::LazyLock<JSEngineHandle> = ::std::sync::LazyLock::new(|| {
        let engine = JSEngine::init().unwrap();
        let handle = engine.handle();
        ::std::mem::forget(engine);
        handle
    });
    ENGINE.clone()
}

fn with_engine(h: JSEngineHandle, f: impl FnOnce(&mut JSContext, HandleObject)) {
    let mut runtime = Runtime::new(h);
    let cx = runtime.cx();
    unsafe {
        (*w::ContextOptionsRef(cx)).set_wasm_(true);
        let options = RealmOptions::default();
        rooted!(&in(cx) let global = w::JS_NewGlobalObject(cx, &SIMPLE_GLOBAL_CLASS, ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*options));
        let mut realm = AutoRealm::new_from_handle(cx, global.handle());
        f(&mut realm, global.handle());
    }
}
fn eval(cx: &mut JSContext, g: HandleObject, s: &str, out: MutableHandleValue) -> bool {
    let options = CompileOptionsWrapper::new(cx, c"test".to_owned(), 1);
    evaluate_script(cx, g, s, out, options).is_ok()
}
fn yes(cx: &mut JSContext, g: HandleObject, s: &str) -> bool {
    rooted!(&in(cx) let mut v = UndefinedValue());
    eval(cx, g, s, v.handle_mut()) && v.is_boolean() && v.to_boolean()
}

unsafe extern "C" fn free(_: u32, _: TransferableOwnership, _: *mut c_void, _: u64, _: *mut c_void) {}
unsafe extern "C" fn report(_: *mut mozjs::jsapi::JSContext, _: u32, _: *mut c_void, _: *const c_char) {
}
static CB: JSStructuredCloneCallbacks = JSStructuredCloneCallbacks {
    read: None, write: None, reportError: Some(report), readTransfer: None, writeTransfer: None,
    freeTransfer: Some(free), canTransfer: None, sabCloned: None,
};
const POLICY: CloneDataPolicy = CloneDataPolicy { allowIntraClusterClonableSharedObjects_: false, allowSharedMemoryObjects_: false };

unsafe fn write(cx: &mut JSContext, v: HandleValue, t: HandleValue) -> Option<Vec<u8>> {
    let b = JSAutoStructuredCloneBufferWrapper::new(StructuredCloneScope::DifferentProcess, &CB);
    let d = &mut (*b.as_raw_ptr()).data_;
    if !w::JS_WriteStructuredClone(cx, v, d, StructuredCloneScope::DifferentProcess, &POLICY, &CB, ptr::null_mut(), t) { return None; }
    let n = mozjs::glue::GetLengthOfJSStructuredCloneData(d);
    let mut bytes = vec![0u8; n];
    mozjs::glue::CopyJSStructuredCloneData(d, bytes.as_mut_ptr());
    Some(bytes)
}
unsafe fn read(cx: &mut JSContext, bytes: &[u8], out: MutableHandleValue) -> bool {
    let b = JSAutoStructuredCloneBufferWrapper::new(StructuredCloneScope::DifferentProcess, &CB);
    let d = &mut (*b.as_raw_ptr()).data_;
    mozjs::glue::WriteBytesToJSStructuredCloneData(bytes.as_ptr(), bytes.len(), d);
    w::JS_ReadStructuredClone(cx, d, JS_STRUCTURED_CLONE_VERSION, StructuredCloneScope::DifferentProcess, out, &POLICY, &CB, ptr::null_mut())
}

/// Clones the first of the two that `script` gives, transferring the second. Then `check` must hold, where the clone is `copy`.
fn clones(script: &str, check: &str) -> bool {
    let mut done = false;
    with(|cx, g| unsafe {
        rooted!(&in(cx) let mut v = UndefinedValue());
        assert!(eval(cx, g, script, v.handle_mut()), "{script}");
        rooted!(&in(cx) let pair = v.to_object());
        rooted!(&in(cx) let mut a = UndefinedValue());
        rooted!(&in(cx) let mut t = UndefinedValue());
        assert!(w::JS_GetElement(cx, pair.handle(), 0, a.handle_mut()));
        assert!(w::JS_GetElement(cx, pair.handle(), 1, t.handle_mut()));
        if let Some(bytes) = write(cx, a.handle(), t.handle()) {
            rooted!(&in(cx) let mut c = UndefinedValue());
            done = read(cx, &bytes, c.handle_mut());
            assert!(w::JS_DefineProperty(cx, g, c"copy".as_ptr(), c.handle(), 0));
            assert!(yes(cx, g, check), "{script}: {check}");
        }
    });
    done
}

#[test]
fn a_detached_buffer_is_not_transferred() {
    assert!(!clones("var b = new ArrayBuffer(8); b.transfer(); [0, [b]]", "true"));
    assert!(!clones("var b = new ArrayBuffer(8); [{ get x() { b.transfer(); return 1 } }, [b]]", "true"));
}

#[test]
fn the_memory_of_webassembly_stays_where_it_is() {
    assert!(!clones("var m = new WebAssembly.Memory({ initial: 1 }); [m.buffer, [m.buffer]]", "true"));
    assert!(clones("var m = new WebAssembly.Memory({ initial: 1 }); [m.buffer, undefined]", "copy.byteLength === 65536 && m.buffer.byteLength === 65536"));
}

#[test]
fn a_buffer_is_transferred() {
    assert!(clones("var b = new Uint8Array([1, 2, 3]).buffer; [[b, b], [b]]", "b.detached && copy[0] === copy[1] && String(new Uint8Array(copy[0])) === '1,2,3'"));
}

#[test]
fn buffers_that_can_grow_do_so_in_the_clone() {
    assert!(clones(
        "var b = new ArrayBuffer(8, { maxByteLength: 1 << 20 }); [[b, new Uint8Array(b)], undefined]",
        "copy[0].resize(1 << 20); copy[1][100000] = 7; new Uint8Array(copy[0])[100000] === 7 && copy[1].length === 1 << 20",
    ));
    clones("var b = new ArrayBuffer(8, { maxByteLength: 100 }); var u = new Uint32Array(b, 4); b.resize(2); [u, undefined]", "copy.length === 0");
}

#[test]
fn halves_of_pairs_are_kept() {
    assert!(clones("var o = {}; o['\\ud800'] = '\\udc00a'; [o, undefined]", "copy['\\ud800'] === '\\udc00a'"));
}

#[test]
fn a_clone_beyond_two_gib_is_refused() {
    assert!(!clones("[Array(1000).fill('x'.repeat(1 << 28)), undefined]", "true"));
}

/// On another thread, as its stack is smaller there.
#[test]
fn deep_values_end_in_an_error() {
    let all = ["o = { o }", "o = [o]", "o = new Map([[o, o]])", "o = new Error('x', { cause: o })"];
    std::thread::Builder::new().stack_size(4 << 20).spawn(move || {
        for one in all {
            assert!(!clones(&format!("var o = {{}}; for (let i = 0; i < 200000; i++) {one}; [o, undefined]"), "true"), "{one}");
        }
    }).unwrap().join().unwrap();
}

/// What a thread with a large stack wrote is read on one with a small stack.
#[test]
fn deep_values_end_in_an_error_when_read() {
    for one in ["o = new Error('x', { cause: o })", "o = [o]", "o = new Map([[1, o]])"] {
        let h = engine();
        let bytes = std::thread::Builder::new().stack_size(8 << 20).spawn(move || {
            let mut bytes = None;
            with_engine(h, |cx, g| unsafe {
                for depth in [8000, 4000, 2000, 1000, 200] {
                    rooted!(&in(cx) let mut v = UndefinedValue());
                    assert!(eval(cx, g, &format!("var o = 1; for (let i = 0; i < {depth}; i++) {one}; o"), v.handle_mut()));
                    rooted!(&in(cx) let none = UndefinedValue());
                    bytes = write(cx, v.handle(), none.handle());
                    if bytes.is_some() {
                        break;
                    }
                    w::JS_ClearPendingException(cx);
                }
            });
            bytes
        }).unwrap().join().unwrap().expect("some depth can be written");
        for size in [4, 2, 1] {
            let (h, bytes) = (engine(), bytes.clone());
            std::thread::Builder::new().stack_size(size << 20).spawn(move || with_engine(h, |cx, _| unsafe {
                rooted!(&in(cx) let mut c = UndefinedValue());
                read(cx, &bytes, c.handle_mut());
            })).unwrap().join().expect("the stack is enough");
        }
    }
}

/// The text of an event handler attribute may not close the function and begin something else.
#[test]
fn handlers_are_all_of_their_text() {
    for (body, made) in [
        ("}, Number()\n{", false), ("}, (globalThis.ran = 1, {})\n{", false), ("}, eval('globalThis.ran = 1')\n{", false), ("}, Object()\n{", false),
        ("}, eval(x = 'globalThis.ran = 1; (function(){})')\n{", false), ("return '}{'", true), ("if (event) { return 1 }", true), ("", true), ("// }", true),
    ] {
        with(|cx, g| unsafe {
            let chain = EnvironmentChain::new(cx, SupportUnscopables::Yes);
            chain.append(g.get());
            let options = CompileOptionsWrapper::new(cx, c"test".to_owned(), 1);
            let args = [c"event".as_ptr()];
            let text: Vec<u16> = body.encode_utf16().collect();
            let f = w::CompileFunction(cx, chain.get(), options.ptr, c"onclick".as_ptr(), 1, args.as_ptr(), &mut transform_u16_to_source_text(&text));
            assert_eq!(!f.is_null(), made, "{body}");
            w::JS_ClearPendingException(cx);
            assert!(yes(cx, g, "globalThis.ran === undefined"), "{body}");
        });
    }
}

thread_local!(static SEEN: ::std::cell::RefCell<Vec<bool>> = const { ::std::cell::RefCell::new(Vec::new()) });
unsafe extern "C" fn load(cx: *mut mozjs::jsapi::JSContext, s: Handle<*mut JSScript>, _: Handle<*mut JSObject>, _: Handle<Value>, _: Handle<Value>, _: u32, _: ColumnNumberOneOrigin) -> bool {
    let _ = cx;
    let mut v = UndefinedValue();
    mozjs::glue::JS_GetScriptPrivate(s.get(), MutableHandle { ptr: &mut v, _phantom_0: ::std::marker::PhantomData });
    SEEN.with(|x| x.borrow_mut().push(v.is_undefined()));
    true
}

/// A function of one realm that another calls imports as of its own script.
#[test]
fn an_import_belongs_to_the_script_it_is_in() {
    with(|cx, a| unsafe {
        mozjs::jsapi::SetModuleLoadHook(w::JS_GetRuntime(cx), Some(load));
        let options = CompileOptionsWrapper::new(cx, c"a.js".to_owned(), 1);
        rooted!(&in(cx) let script = w::Compile1(cx, options.ptr, &mut transform_str_to_source_text("var f = () => import('x'); f()")));
        assert!(!script.is_null());
        let v = mozjs::jsval::Int32Value(5);
        SetScriptPrivate(script.get(), &v);
        rooted!(&in(cx) let mut r = UndefinedValue());
        assert!(w::JS_ExecuteScript(cx, script.handle(), r.handle_mut()));
        rooted!(&in(cx) let mut fun = UndefinedValue());
        assert!(eval(cx, a, "f", fun.handle_mut()));
        let o = RealmOptions::default();
        rooted!(&in(cx) let b = w::JS_NewGlobalObject(cx, &SIMPLE_GLOBAL_CLASS, ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*o));
        let mut cx = AutoRealm::new_from_handle(cx, b.handle());
        w::JS_DefineProperty(&mut cx, b.handle(), c"f".as_ptr(), fun.handle(), 0);
        assert!(eval(&mut cx, b.handle(), "f()", r.handle_mut()));
        assert_eq!(SEEN.with(|x| x.borrow().clone()), [false, false]);
    });
}

/// What a page is given of an extension's world without being allowed to look into it.
#[test]
fn an_opaque_wrapper_hides_what_is_in_it() {
    with(|cx, page| unsafe {
        let mut o = RealmOptions::default();
        o.creationOptions_.compSpec_ = CompartmentSpecifier::NewCompartmentInExistingZone;
        o.creationOptions_.__bindgen_anon_1.zone_ = GetObjectZone(page.get());
        rooted!(&in(cx) let world = w::JS_NewGlobalObject(cx, &SIMPLE_GLOBAL_CLASS, ptr::null_mut(), OnNewGlobalHookOption::FireOnNewGlobalHook, &*o));
        rooted!(&in(cx) let mut v = UndefinedValue());
        rooted!(&in(cx) let mut bytes = UndefinedValue());
        {
            let mut cx = AutoRealm::new_from_handle(cx, world.handle());
            assert!(eval(&mut cx, world.handle(), "({ secret: 'password' })", v.handle_mut()));
            assert!(eval(&mut cx, world.handle(), "new Uint8Array([1,2,3])", bytes.handle_mut()));
        }
        let h = (&raw const OpaqueCrossCompartmentWrapper_singleton).cast();
        rooted!(&in(cx) let inner = v.to_object());
        rooted!(&in(cx) let opaque = w::WrapperNew(cx, inner.handle(), h, ptr::null()));
        rooted!(&in(cx) let value = ObjectValue(opaque.get()));
        w::JS_DefineProperty(cx, page, c"given".as_ptr(), value.handle(), 0);
        assert!(yes(cx, page, "given.secret === undefined"));
        rooted!(&in(cx) let mut copy = UndefinedValue());
        assert!(!w::JS_StructuredClone(cx, value.handle(), copy.handle_mut(), &CB, ptr::null_mut()));
        w::JS_ClearPendingException(cx);
        rooted!(&in(cx) let inner = bytes.to_object());
        rooted!(&in(cx) let opaque = w::WrapperNew(cx, inner.handle(), h, ptr::null()));
        // It hides nothing from the embedder, which reads there the body of a response that an
        // extension made.
        assert!(mozjs::typedarray::Uint8Array::from(opaque.get()).is_ok());
        let mut shared = false;
        rooted!(&in(cx) let buffer = w::JS_GetArrayBufferViewBuffer(cx, inner.handle(), &mut shared));
        rooted!(&in(cx) let inner = CheckedUnwrapStatic(buffer.get()));
        rooted!(&in(cx) let opaque = w::WrapperNew(cx, inner.handle(), h, ptr::null()));
        assert!(!IsDetachedArrayBufferObject(opaque.get()));
        rooted!(&in(cx) let copy = w::ArrayBufferClone(cx, opaque.handle(), 1, 2));
        assert_eq!(GetArrayBufferByteLength(copy.get()), 2);
    });
}

