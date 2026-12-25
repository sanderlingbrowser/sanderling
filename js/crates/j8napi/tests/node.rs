use core::ffi::{c_char, c_void};
use core::num::NonZeroUsize;
use core::ptr::{null, null_mut};
use core::time::Duration;
use std::sync::Barrier;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::sync::mpsc;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor};
use j8framework::{ScriptKind, Source};
use j8napi::{CallbackInfo, Env, Handle, Status};
use j8platform::DefaultPlatform;

type Cb = Option<unsafe extern "C" fn(*mut Env, *mut CallbackInfo) -> Handle>;
type Execute = Option<unsafe extern "C" fn(*mut Env, *mut c_void)>;
type Complete = Option<unsafe extern "C" fn(*mut Env, Status, *mut c_void)>;
type CallJs = Option<unsafe extern "C" fn(*mut Env, Handle, *mut c_void, *mut c_void)>;

#[allow(improper_ctypes, reason = "the addon treats env / info / work / thread-safe functions as opaque pointers")]
unsafe extern "C" {
    fn napi_create_function(env: *mut Env, name: *const c_char, len: usize, cb: Cb, data: *mut c_void, result: *mut Handle) -> Status;
    fn napi_set_named_property(env: *mut Env, o: Handle, name: *const c_char, v: Handle) -> Status;
    fn napi_get_cb_info(env: *mut Env, info: *mut CallbackInfo, argc: *mut usize, argv: *mut Handle, this: *mut Handle, data: *mut *mut c_void) -> Status;
    fn napi_create_double(env: *mut Env, x: f64, result: *mut Handle) -> Status;
    fn napi_create_string_utf8(env: *mut Env, s: *const c_char, len: usize, result: *mut Handle) -> Status;
    fn napi_get_undefined(env: *mut Env, result: *mut Handle) -> Status;
    fn napi_open_handle_scope(env: *mut Env, result: *mut *mut c_void) -> Status;
    fn napi_close_handle_scope(env: *mut Env, scope: *mut c_void) -> Status;
    fn napi_open_escapable_handle_scope(env: *mut Env, result: *mut *mut c_void) -> Status;
    fn napi_close_escapable_handle_scope(env: *mut Env, scope: *mut c_void) -> Status;
    fn napi_escape_handle(env: *mut Env, scope: *mut c_void, escapee: Handle, result: *mut Handle) -> Status;
    fn napi_call_function(env: *mut Env, recv: Handle, f: Handle, argc: usize, argv: *const Handle, result: *mut Handle) -> Status;
    fn napi_create_reference(env: *mut Env, v: Handle, count: u32, result: *mut *mut c_void) -> Status;
    fn napi_get_reference_value(env: *mut Env, r: *mut c_void, result: *mut Handle) -> Status;
    fn napi_delete_reference(env: *mut Env, r: *mut c_void) -> Status;
    fn napi_create_async_work(env: *mut Env, resource: Handle, name: Handle, execute: Execute, complete: Complete, data: *mut c_void, result: *mut *mut c_void) -> Status;
    fn napi_queue_async_work(env: *mut Env, work: *mut c_void) -> Status;
    fn napi_delete_async_work(env: *mut Env, work: *mut c_void) -> Status;
    fn napi_create_threadsafe_function(
        env: *mut Env,
        f: Handle,
        resource: Handle,
        name: Handle,
        max: usize,
        threads: usize,
        fin_data: *mut c_void,
        fin: Option<unsafe extern "C" fn(*mut Env, *mut c_void, *mut c_void)>,
        context: *mut c_void,
        call_js: CallJs,
        result: *mut *mut c_void,
    ) -> Status;
    fn napi_call_threadsafe_function(f: *mut c_void, data: *mut c_void, blocking: i32) -> Status;
    fn napi_release_threadsafe_function(f: *mut c_void, mode: i32) -> Status;
    fn napi_ref_threadsafe_function(env: *mut Env, f: *mut c_void) -> Status;
    fn napi_unref_threadsafe_function(env: *mut Env, f: *mut c_void) -> Status;
    fn node_api_create_external_string_latin1(
        env: *mut Env,
        str: *const c_char,
        length: usize,
        cb: Option<unsafe extern "C" fn(*mut Env, *mut c_void, *mut c_void)>,
        hint: *mut c_void,
        result: *mut Handle,
        copied: *mut bool,
    ) -> Status;
    fn node_api_create_external_string_utf16(
        env: *mut Env,
        str: *const u16,
        length: usize,
        cb: Option<unsafe extern "C" fn(*mut Env, *mut c_void, *mut c_void)>,
        hint: *mut c_void,
        result: *mut Handle,
        copied: *mut bool,
    ) -> Status;
}

const SUM_TO: u32 = 1000;

struct Job {
    sum: f64,
    cb: *mut c_void,
    work: *mut c_void,
}

unsafe fn first(env: *mut Env, info: *mut CallbackInfo) -> Handle {
    let (mut argc, mut argv) = (1usize, [Handle::default()]);
    unsafe { napi_get_cb_info(env, info, &raw mut argc, argv.as_mut_ptr(), null_mut(), null_mut()) };
    argv[0]
}

unsafe extern "C" fn execute(_: *mut Env, data: *mut c_void) {
    let job = unsafe { &mut *data.cast::<Job>() };
    job.sum = (1..=SUM_TO).map(f64::from).sum();
}

unsafe extern "C" fn complete(env: *mut Env, status: Status, data: *mut c_void) {
    assert_eq!(status, Status::Ok);
    let job = unsafe { Box::from_raw(data.cast::<Job>()) };
    let (mut f, mut this, mut x) = (Handle::default(), Handle::default(), Handle::default());
    unsafe {
        napi_get_reference_value(env, job.cb, &raw mut f);
        napi_get_undefined(env, &raw mut this);
        napi_create_double(env, job.sum, &raw mut x);
        napi_call_function(env, this, f, 1, &raw const x, null_mut());
        napi_delete_reference(env, job.cb);
        napi_delete_async_work(env, job.work);
    }
}

unsafe extern "C" fn work(env: *mut Env, info: *mut CallbackInfo) -> Handle {
    let cb = unsafe { first(env, info) };
    let job = Box::into_raw(Box::new(Job { sum: 0.0, cb: null_mut(), work: null_mut() }));
    unsafe {
        napi_create_reference(env, cb, 1, &raw mut (*job).cb);
        napi_create_async_work(env, Handle::default(), Handle::default(), Some(execute), Some(complete), job.cast(), &raw mut (*job).work);
        assert_eq!(napi_queue_async_work(env, (*job).work), Status::Ok);
    }
    Handle::default()
}

unsafe extern "C" fn call_js(env: *mut Env, f: Handle, _: *mut c_void, data: *mut c_void) {
    let (mut this, mut x) = (Handle::default(), Handle::default());
    unsafe {
        napi_get_undefined(env, &raw mut this);
        #[expect(clippy::cast_precision_loss, reason = "the values sent are 1, 2, 3")]
        napi_create_double(env, data.addr() as f64, &raw mut x);
        napi_call_function(env, this, f, 1, &raw const x, null_mut());
    }
}

struct Remote(*mut c_void);

unsafe impl Send for Remote {}

const CAPACITY_CALLERS: usize = 8;
const CAPACITY_TRIALS: usize = 128;

unsafe fn bounded(env: *mut Env, callback: Handle, threads: usize) -> *mut c_void {
    let mut function = null_mut();
    let mut name = Handle::default();
    let resource = c"bounded-tsfn";
    assert_eq!(unsafe { napi_create_string_utf8(env, resource.as_ptr(), resource.to_bytes().len(), &raw mut name) }, Status::Ok);
    assert_eq!(unsafe { napi_create_threadsafe_function(env, callback, Handle::default(), name, 1, threads, null_mut(), None, null_mut(), Some(call_js), &raw mut function) }, Status::Ok,);
    function
}

unsafe extern "C" fn race_bounded(env: *mut Env, info: *mut CallbackInfo) -> Handle {
    let callback = unsafe { first(env, info) };
    let function = AtomicPtr::new(null_mut());
    let start = Barrier::new(CAPACITY_CALLERS + 1);
    let done = Barrier::new(CAPACITY_CALLERS + 1);
    let accepted = AtomicUsize::new(0);
    let mut excess: u32 = 0;
    std::thread::scope(|scope| {
        for _ in 0..CAPACITY_CALLERS {
            scope.spawn(|| {
                for _ in 0..CAPACITY_TRIALS {
                    start.wait();
                    let t = function.load(Ordering::Acquire);
                    let status = unsafe { napi_call_threadsafe_function(t, core::ptr::without_provenance_mut(1), 0) };
                    if status == Status::Ok {
                        accepted.fetch_add(1, Ordering::Relaxed);
                    } else {
                        assert_eq!(status, Status::QueueFull);
                    }
                    assert_eq!(unsafe { napi_release_threadsafe_function(t, 0) }, Status::Ok);
                    done.wait();
                }
            });
        }
        for _ in 0..CAPACITY_TRIALS {
            function.store(unsafe { bounded(env, callback, CAPACITY_CALLERS) }, Ordering::Release);
            start.wait();
            done.wait();
            excess += u32::try_from(accepted.swap(0, Ordering::Relaxed).saturating_sub(1)).unwrap();
        }
    });
    let mut result = Handle::default();
    assert_eq!(unsafe { napi_create_double(env, f64::from(excess), &raw mut result) }, Status::Ok);
    result
}

unsafe fn send_bounded(env: *mut Env, info: *mut CallbackInfo, abort: bool) -> Handle {
    let t = unsafe { bounded(env, first(env, info), 2) };
    assert_eq!(unsafe { napi_call_threadsafe_function(t, core::ptr::without_provenance_mut(1), 0) }, Status::Ok);
    let remote = Remote(t);
    let (full, ready) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let remote = remote;
        let data = core::ptr::without_provenance_mut(2);
        assert_eq!(unsafe { napi_call_threadsafe_function(remote.0, data, 0) }, Status::QueueFull);
        full.send(()).unwrap();
        let status = unsafe { napi_call_threadsafe_function(remote.0, data, 1) };
        if abort {
            assert_eq!(status, Status::Closing);
        } else {
            assert_eq!(status, Status::Ok);
            assert_eq!(unsafe { napi_release_threadsafe_function(remote.0, 0) }, Status::Ok);
        }
    });
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(unsafe { napi_release_threadsafe_function(t, i32::from(abort)) }, Status::Ok);
    if abort {
        worker.join().unwrap();
    }
    Handle::default()
}

unsafe extern "C" fn drain_bounded(env: *mut Env, info: *mut CallbackInfo) -> Handle {
    unsafe { send_bounded(env, info, false) }
}

unsafe extern "C" fn abort_bounded(env: *mut Env, info: *mut CallbackInfo) -> Handle {
    unsafe { send_bounded(env, info, true) }
}

unsafe extern "C" fn register_bounded(env: *mut Env, exports: Handle) -> Handle {
    let methods: [(&core::ffi::CStr, Cb); 3] = [(c"race", Some(race_bounded)), (c"drain", Some(drain_bounded)), (c"abort", Some(abort_bounded))];
    for (name, callback) in methods {
        let mut f = Handle::default();
        assert_eq!(unsafe { napi_create_function(env, null(), 0, callback, null_mut(), &raw mut f) }, Status::Ok);
        assert_eq!(unsafe { napi_set_named_property(env, exports, name.as_ptr(), f) }, Status::Ok);
    }
    exports
}

unsafe extern "C" fn feed(env: *mut Env, info: *mut CallbackInfo) -> Handle {
    let cb = unsafe { first(env, info) };
    let mut t = null_mut();
    unsafe { assert_eq!(napi_create_threadsafe_function(env, cb, Handle::default(), Handle::default(), 0, 1, null_mut(), None, null_mut(), Some(call_js), &raw mut t), Status::Ok) };
    let remote = Remote(t);
    std::thread::spawn(move || {
        let r = remote;
        for i in 1..=3usize {
            unsafe { napi_call_threadsafe_function(r.0, core::ptr::without_provenance_mut(i), 0) };
        }
        unsafe { napi_release_threadsafe_function(r.0, 0) };
    });
    Handle::default()
}

unsafe fn held<'h>(env: *mut Env, info: *mut CallbackInfo) -> &'h mut *mut c_void {
    let mut data = null_mut();
    unsafe {
        napi_get_cb_info(env, info, null_mut(), null_mut(), null_mut(), &raw mut data);
        &mut *data.cast::<*mut c_void>()
    }
}

unsafe extern "C" fn hold(env: *mut Env, info: *mut CallbackInfo) -> Handle {
    let cb = unsafe { first(env, info) };
    let mut t = null_mut();
    unsafe {
        assert_eq!(napi_create_threadsafe_function(env, cb, Handle::default(), Handle::default(), 0, 1, null_mut(), None, null_mut(), Some(call_js), &raw mut t), Status::Ok);
        assert_eq!(napi_unref_threadsafe_function(env, t), Status::Ok);
    }
    unsafe { *held(env, info) = t };
    Handle::default()
}

unsafe extern "C" fn rehold(env: *mut Env, info: *mut CallbackInfo) -> Handle {
    let t = unsafe { *held(env, info) };
    unsafe { assert_eq!(napi_ref_threadsafe_function(env, t), Status::Ok) };
    let remote = Remote(t);
    std::thread::spawn(move || {
        let r = remote;
        std::thread::sleep(Duration::from_millis(50));
        unsafe { napi_call_threadsafe_function(r.0, core::ptr::without_provenance_mut(4), 0) };
        unsafe { napi_release_threadsafe_function(r.0, 0) };
    });
    Handle::default()
}

unsafe extern "C" fn register(env: *mut Env, exports: Handle) -> Handle {
    let slot = Box::into_raw(Box::new(null_mut::<c_void>())).cast::<c_void>();
    let methods: [(&core::ffi::CStr, unsafe extern "C" fn(*mut Env, *mut CallbackInfo) -> Handle, *mut c_void); 4] =
        [(c"work", work, null_mut()), (c"feed", feed, null_mut()), (c"hold", hold, slot), (c"rehold", rehold, slot)];
    for (name, cb, data) in methods {
        let mut f = Handle::default();
        unsafe {
            napi_create_function(env, null(), 0, Some(cb), data, &raw mut f);
            napi_set_named_property(env, exports, name.as_ptr(), f);
        }
    }
    exports
}

fn text(l: &j8executor::EventLoop<'_>, script: &str) -> String {
    let g = l.eval(&Source { text: script, file: "text.js" }, ScriptKind::Classic).expect("eval");
    l.enter(|a| {
        let v = a.local(&g);
        String::from(&**a.to_string(v).expect("ToString"))
    })
}

#[test]
fn bounded_threadsafe_function_rejects_excess_concurrent_calls() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let l = set.spawn(Executor::default(), &Builtins);
        l.enter(|a| {
            let exports = Env::open(a, register_bounded).expect("register");
            a.set_named(a.context.global.into(), "addon", exports).expect("global");
        });
        let excess = text(&l, "globalThis.got = []; addon.race(n => got.push(n))");
        l.run().expect("drain accepted calls");
        let delivered = text(&l, "got.length");
        assert_eq!(excess, "0", "{delivered} callbacks delivered for {CAPACITY_TRIALS} one-slot queues");
        assert_eq!(delivered, CAPACITY_TRIALS.to_string());
    });
}

#[test]
fn bounded_threadsafe_function_wakes_on_drain_and_close() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let l = set.spawn(Executor::default(), &Builtins);
        l.enter(|a| {
            let exports = Env::open(a, register_bounded).expect("register");
            a.set_named(a.context.global.into(), "addon", exports).expect("global");
        });
        text(&l, "globalThis.got = []; addon.abort(n => got.push(n)); addon.drain(n => got.push(n)); 0");
        l.run().expect("drain and close bounded functions");
        assert_eq!(text(&l, "got.join(' ')"), "1 2");
    });
}

unsafe extern "C" fn register_escaped_handle(env: *mut Env, exports: Handle) -> Handle {
    let (mut outer, mut inner) = (null_mut(), null_mut());
    let (mut local, mut escaped) = (Handle::default(), Handle::default());
    unsafe {
        assert_eq!(napi_open_handle_scope(env, &raw mut outer), Status::Ok);
        assert_eq!(napi_open_escapable_handle_scope(env, &raw mut inner), Status::Ok);
        assert_eq!(napi_create_double(env, 42.0, &raw mut local), Status::Ok);
        assert_eq!(napi_escape_handle(env, outer, local, &raw mut escaped), Status::InvalidArg);
        assert_eq!(napi_close_handle_scope(env, outer), Status::HandleScopeMismatch);
        assert_eq!(napi_escape_handle(env, inner, local, &raw mut escaped), Status::Ok);
        assert_eq!(napi_escape_handle(env, inner, local, &raw mut local), Status::EscapeCalledTwice);
        assert_eq!(napi_close_escapable_handle_scope(env, inner), Status::Ok);
        assert_eq!(napi_set_named_property(env, exports, c"escaped".as_ptr(), local), Status::InvalidArg);
        assert_eq!(napi_set_named_property(env, exports, c"escaped".as_ptr(), escaped), Status::Ok);
        assert_eq!(napi_close_handle_scope(env, outer), Status::Ok);
    }
    exports
}

#[test]
fn handle_scope_escape_preserves_only_the_escaped_value() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let l = set.spawn(Executor::default(), &Builtins);
        l.enter(|a| {
            let exports = Env::open(a, register_escaped_handle).expect("register");
            a.set_named(a.context.global.into(), "addon", exports).expect("global");
        });
        assert_eq!(text(&l, "addon.escaped"), "42");
    });
}

#[test]
fn an_unrefd_threadsafe_function_does_not_keep_the_loop_running() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let l = set.spawn(Executor::default(), &Builtins);
        l.enter(|a| {
            let exports = Env::open(a, register).expect("register");
            a.set_named(a.context.global.into(), "addon", exports).expect("global");
        });
        assert_eq!(text(&l, "globalThis.got = []; addon.hold(x => got.push(x)); 'held'"), "held");
        l.run().expect("an unref'd thread-safe function lets the loop finish");
        assert_eq!(text(&l, "addon.rehold(); 'refed'"), "refed");
        l.run().expect("loop");
        assert_eq!(text(&l, "got.join(' ')"), "4");
    });
}

#[test]
fn async_work_and_threadsafe_functions() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let l = set.spawn(Executor::default(), &Builtins);
        l.enter(|a| {
            let exports = Env::open(a, register).expect("register");
            a.set_named(a.context.global.into(), "addon", exports).expect("global");
        });
        let start = "globalThis.got = []; addon.work(s => got.push(`sum ${s}`)); addon.feed(x => got.push(x));";
        l.eval(&Source { text: start, file: "start.js" }, ScriptKind::Classic).expect("start");
        l.run().expect("loop");
        let g = l.eval(&Source { text: "got.sort().join(' ')", file: "end.js" }, ScriptKind::Classic).expect("end");
        let text = l.enter(|a| {
            let v = a.local(&g);
            String::from(&**a.to_string(v).expect("ToString"))
        });
        assert_eq!(text, "1 2 3 sum 500500");
    });
}

unsafe extern "C" fn count_finalize(_: *mut Env, data: *mut c_void, hint: *mut c_void) {
    assert!(!data.is_null() && !hint.is_null());
    let hits = unsafe { &*hint.cast::<std::sync::atomic::AtomicU32>() };
    hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

static EXTERNAL_FINALIZED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

unsafe extern "C" fn register_external_strings(env: *mut Env, exports: Handle) -> Handle {
    const LATIN1: &core::ffi::CStr = c"caf\xe9";
    const UTF16: [u16; 5] = [b'h' as u16, b'i' as u16, 0x00e9, b'!' as u16, 0];
    let (mut s1, mut s2, mut s3) = (Handle::default(), Handle::default(), Handle::default());
    let (mut copied_latin1, mut copied_utf16, mut copied_utf16_auto) = (false, false, false);
    let hint = (&raw const EXTERNAL_FINALIZED).cast_mut().cast::<c_void>();
    unsafe {
        assert_eq!(node_api_create_external_string_latin1(env, LATIN1.as_ptr(), j8napi::AUTO_LENGTH, Some(count_finalize), hint, &raw mut s1, &raw mut copied_latin1), Status::Ok);
        assert_eq!(node_api_create_external_string_utf16(env, UTF16.as_ptr(), 3, Some(count_finalize), hint, &raw mut s2, &raw mut copied_utf16), Status::Ok);
        assert_eq!(node_api_create_external_string_utf16(env, UTF16.as_ptr(), j8napi::AUTO_LENGTH, None, null_mut(), &raw mut s3, &raw mut copied_utf16_auto), Status::Ok);
        assert!(copied_latin1 && copied_utf16 && copied_utf16_auto);
        napi_set_named_property(env, exports, c"s1".as_ptr(), s1);
        napi_set_named_property(env, exports, c"s2".as_ptr(), s2);
        napi_set_named_property(env, exports, c"s3".as_ptr(), s3);
    }
    exports
}

#[test]
fn external_strings_copy_report_copied_and_finalize() {
    EXTERNAL_FINALIZED.store(0, std::sync::atomic::Ordering::SeqCst);
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let l = set.spawn(Executor::default(), &Builtins);
        l.enter(|a| {
            let env = Env::open(a, register_external_strings).expect("open");
            a.set_named(a.context.global.into(), "ext", env).expect("global");
        });
        assert_eq!(text(&l, "[ext.s1, ext.s2, ext.s3].join('|')"), "café|hié|hié!");
        l.run().expect("loop runs finalizers");
        assert_eq!(EXTERNAL_FINALIZED.load(std::sync::atomic::Ordering::SeqCst), 2);
    });
}
