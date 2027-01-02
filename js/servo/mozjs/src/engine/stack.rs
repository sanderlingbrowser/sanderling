/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */
//! Stacks: of errors, of the running code, and SpiderMonkey's `SavedFrame` objects.

use std::collections::BTreeSet;
use std::ffi::CString;

use super::*;
use crate::sys::jsval::{Int32Value, NullValue, ObjectOrNullValue, StringValue};

type HandleObject = root::JS::HandleObject;

/// What `JS_ErrorFromException` gave last. SpiderMonkey keeps a report with its error; here it is
/// good until the next one is asked for.
#[derive(Default)]
pub(crate) struct Reports {
    last: RefCell<Option<Box<Report>>>,
    /// Where the compiler stopped at the last syntax error, which has no stack.
    pub syntax: RefCell<Site>,
    /// The executions that `HideScriptedCaller` hides. Scripts that start later are not hidden.
    hidden: RefCell<Vec<usize>>,
    /// The scripts with muted errors.
    pub muted: RefCell<BTreeSet<u32>>,
}

struct Report {
    report: root::JSErrorReport,
    message: CString,
    filename: CString,
}

/// A place in a script; columns count from 1.
#[derive(Clone, Default)]
pub(crate) struct Site {
    pub file: String,
    pub line: u32,
    pub column: u32,
}

impl From<f::CallSite> for Site {
    fn from(c: f::CallSite) -> Self {
        Self { file: c.script.into(), line: c.line, column: c.column }
    }
}

impl Cx {
    /// The message of an Error object and where it was made, or `None` for other values. Runs no
    /// code of the page's.
    fn error_info(&self, v: Value) -> Option<(String, Site)> {
        let a = self.scope();
        let object = v.as_object()?;
        let frames = match &object.get().borrow().kind {
            f::ObjectKind::Error(frames) => frames.clone(),
            _ => return None,
        };
        let site = match a.call_sites(&frames).into_iter().next() {
            Some(c) => c.into(),
            None => self.reports.syntax.borrow().clone(),
        };
        let text = |name: &str| {
            let mut at = Some(object);
            while let Some(o) = at {
                if let Some(p) = o.get_own(a.mc, name) {
                    let s = p.value().and_then(|v| v.as_string())?;
                    return Some(String::from_utf16_lossy(&s.get().units().to_vec()));
                }
                at = o.get().proto();
            }
            None
        };
        Some((text("message").unwrap_or_default(), site))
    }

    /// Whether a script has muted errors, or was made by one that has by `eval` or `Function`.
    fn is_muted(&self, script: Option<u32>) -> bool {
        let muted = self.reports.muted.borrow();
        !muted.is_empty() && script.is_some_and(|s| muted.contains(&unsafe { &*self.executor }.origin(s)))
    }

    /// Whether the running script has muted errors.
    pub fn is_caller_muted(&self) -> bool {
        self.is_muted(unsafe { &*self.executor }.running_script())
    }

    /// Whether a promise was rejected with something of a script that has muted errors: an error that was made there, another value that was thrown there, or
    /// one it gives itself.
    pub fn is_reason_muted(&self, reason: Value) -> bool {
        if self.reports.muted.borrow().is_empty() {
            return false;
        }
        let executor = unsafe { &*self.executor };
        let made = reason.as_object().and_then(|o| match &o.get().borrow().kind {
            f::ObjectKind::Error(frames) => frames.first().map(|c| executor.script_of(c)),
            _ => None,
        });
        match made {
            Some(_) => self.is_muted(made),
            None => self.is_muted(executor.running_script()) || self.is_muted(executor.thrower_of(reason)),
        }
    }

    /// Whether `HideScriptedCaller` hides the running script.
    fn is_caller_hidden(&self) -> bool {
        let running = unsafe { &*self.executor }.activation();
        self.reports.hidden.borrow().last() == Some(&running)
    }

    /// The innermost place in a script that is running, unless hidden.
    fn caller(&self) -> Option<f::CallSite> {
        if self.is_caller_hidden() {
            return None;
        }
        self.scope().stack_trace(1).pop()
    }
}

fn c_string(s: &str) -> CString {
    CString::new(s.replace('\0', "")).expect("no NUL")
}

pub(crate) unsafe fn JS_ErrorFromException(
    cx: *mut root::JSContext,
    obj: HandleObject,
    errorReport: *mut root::JS::BorrowedErrorReport,
) -> bool {
    let cx = Cx::from_raw(cx);
    let Some((message, site)) = cx.error_info(to_object(UnwrapObjectStatic(*obj.ptr)).into()) else {
        return false;
    };
    let mut report = Box::new(Report {
        report: std::mem::zeroed(),
        message: c_string(&message),
        filename: c_string(&site.file),
    });
    let base = &mut report.report._base;
    base.message_.data_ = report.message.as_ptr();
    base.filename.data_ = report.filename.as_ptr();
    base.lineno = site.line;
    base.column._base = site.column;
    report.report.exnType = root::JSExnType::JSEXN_ERR as i16;
    (*errorReport).owner_.data = *obj.ptr;
    (*errorReport).report_ = &mut report.report;
    *cx.reports.last.borrow_mut() = Some(report);
    true
}

pub(crate) unsafe fn PendingExceptionStackInfo(
    cx: *mut root::JSContext,
    callback: crate::glue::StringCallback,
    message_target: Data,
    filename_target: Data,
    line: *mut u32,
    col: *mut u32,
    dest: root::JS::MutableHandleValue,
) -> bool {
    let cx = Cx::from_raw(cx);
    // What a script threw has gone through its frames: only then is there one to ask about.
    let is_muted = cx.scope().mc.rethrown() && cx.is_muted((*cx.executor).thrower());
    let Some(exception) = cx.scope().mc.take_exception() else { return false };
    let give = callback.expect("a callback");
    if is_muted {
        // https://html.spec.whatwg.org/multipage/#report-an-exception, step 4
        *dest.ptr = NullValue();
        let message = "Script error.";
        give(message.as_ptr().cast(), message.len(), message_target);
        (*line, *col) = (0, 0);
        return true;
    }
    // `dest` keeps the exception from here on, as making its text can run code.
    *dest.ptr = from_value(exception);
    let (message, site) = cx.error_info(exception).unwrap_or_else(|| {
        let r = cx.scope().to_string(exception);
        let text = match cx.checked(r) {
            Some(s) => String::from_utf16_lossy(&s.get().units().to_vec()),
            None => {
                cx.scope().mc.take_exception();
                "unknown (can't convert to string)".to_owned()
            }
        };
        let site = cx.caller().map(Site::from).unwrap_or_default();
        (format!("uncaught exception: {text}"), site)
    });
    give(message.as_ptr().cast(), message.len(), message_target);
    if !site.file.is_empty() {
        give(site.file.as_ptr().cast(), site.file.len(), filename_target);
    }
    *line = site.line;
    *col = site.column;
    true
}

pub(crate) unsafe fn DescribeScriptedCaller(
    cx: *mut root::JSContext,
    callback: crate::glue::StringCallback,
    message_target: Data,
    line: *mut u32,
    col: *mut u32,
) -> bool {
    let caller = Cx::from_raw(cx).caller();
    let c = caller.clone().unwrap_or_default();
    *line = c.line;
    *col = c.column.saturating_sub(1);
    if caller.is_some() {
        callback.expect("a callback")(c.script.as_ptr().cast(), c.script.len(), message_target);
    }
    caller.is_some()
}

pub(crate) unsafe fn GetScriptedCallerGlobal(cx: *mut root::JSContext) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    if cx.is_caller_hidden() {
        return ptr::null_mut();
    }
    let Some(owner) = (*cx.executor).running_owner() else { return ptr::null_mut() };
    owner_realm(owner).map_or(ptr::null_mut(), |r| from_object(r.global()))
}

pub(crate) unsafe fn HideScriptedCaller(cx: *mut root::JSContext) {
    let cx = Cx::from_raw(cx);
    cx.reports.hidden.borrow_mut().push((*cx.executor).activation());
}

pub(crate) unsafe fn UnhideScriptedCaller(cx: *mut root::JSContext) {
    Cx::from_raw(cx).reports.hidden.borrow_mut().pop();
}

pub(crate) unsafe fn DumpJSStack(cx: *mut root::JSContext, _: bool, _: bool, _: bool) {
    for site in Cx::from_raw(cx).scope().stack_trace(usize::MAX) {
        println!("at {site}");
    }
}

// Saved frames.

const SOURCE: u32 = 0;
const LINE: u32 = 1;
const COLUMN: u32 = 2;
const NAME: u32 = 3;
const PARENT: u32 = 4;

static SAVED_FRAME: root::JSClass =
    class(c"SavedFrame", 5 << root::JSCLASS_RESERVED_SLOTS_SHIFT);

/// A `JS::StackCapture` holds, for us, how many frames to take.
pub(crate) unsafe fn JS_StackCapture_AllFrames(capture: *mut root::JS::StackCapture) {
    (*capture).0 = [u64::MAX, 0, 0, 0];
}

pub(crate) unsafe fn JS_StackCapture_MaxFrames(max: u32, capture: *mut root::JS::StackCapture) {
    // As in SpiderMonkey, 0 is no limit.
    (*capture).0 = [if max == 0 { u64::MAX } else { max.into() }, 0, 0, 0];
}

pub(crate) unsafe fn CaptureCurrentStack(
    cx: *mut root::JSContext,
    stackp: root::JS::MutableHandleObject,
    capture: *mut root::JS::StackCapture,
    _startAfter: HandleObject,
) -> bool {
    let a = Cx::from_raw(cx).scope();
    let sites = a.stack_trace((*capture).0[0] as usize);
    *stackp.ptr = ptr::null_mut();
    for site in sites.iter().rev() {
        let frame = JS_NewObjectWithGivenProto(cx, &SAVED_FRAME, handle(&ptr::null_mut()));
        let string = |s: &str| StringValue(&*from_str(a.string(s)));
        let name = if site.function.is_empty() { NullValue() } else { string(&site.function) };
        for (slot, v) in [
            (SOURCE, string(&site.script)),
            (LINE, Int32Value(site.line as i32)),
            (COLUMN, Int32Value(site.column as i32)),
            (NAME, name),
            (PARENT, ObjectOrNullValue(*stackp.ptr)),
        ] {
            JS_SetReservedSlot(frame, slot, &v);
        }
        *stackp.ptr = frame;
    }
    true
}

unsafe fn slot(frame: *mut root::JSObject, slot: u32) -> Option<JSVal> {
    let is = !frame.is_null() && ptr::eq(object_class(frame), &SAVED_FRAME);
    is.then(|| {
        let mut v = NullValue();
        JS_GetReservedSlot(frame, slot, &mut v);
        v
    })
}

fn result(found: bool) -> root::JS::SavedFrameResult {
    if found { root::JS::SavedFrameResult::Ok } else { root::JS::SavedFrameResult::AccessDenied }
}

pub(crate) unsafe fn GetSavedFrameSource(
    cx: *mut root::JSContext,
    _: *mut root::JSPrincipals,
    savedFrame: root::JS::Handle<*mut root::JSObject>,
    sourcep: root::JS::MutableHandle<*mut root::JSString>,
    _: root::JS::SavedFrameSelfHosted,
) -> root::JS::SavedFrameResult {
    let v = slot(*savedFrame.ptr, SOURCE);
    *sourcep.ptr = match v {
        Some(v) => v.to_string(),
        None => from_str(Cx::from_raw(cx).scope().string("")),
    };
    result(v.is_some())
}

pub(crate) unsafe fn GetSavedFrameLine(
    _: *mut root::JSContext,
    _: *mut root::JSPrincipals,
    savedFrame: root::JS::Handle<*mut root::JSObject>,
    linep: *mut u32,
    _: root::JS::SavedFrameSelfHosted,
) -> root::JS::SavedFrameResult {
    let v = slot(*savedFrame.ptr, LINE);
    *linep = v.map_or(0, |v| v.to_int32() as u32);
    result(v.is_some())
}

pub(crate) unsafe fn GetSavedFrameColumn(
    _: *mut root::JSContext,
    _: *mut root::JSPrincipals,
    savedFrame: root::JS::Handle<*mut root::JSObject>,
    columnp: *mut root::JS::TaggedColumnNumberOneOrigin,
    _: root::JS::SavedFrameSelfHosted,
) -> root::JS::SavedFrameResult {
    let v = slot(*savedFrame.ptr, COLUMN);
    (*columnp).value_ = v.map_or(0, |v| v.to_int32() as u32);
    result(v.is_some())
}

pub(crate) unsafe fn GetSavedFrameFunctionDisplayName(
    _: *mut root::JSContext,
    _: *mut root::JSPrincipals,
    savedFrame: root::JS::Handle<*mut root::JSObject>,
    namep: root::JS::MutableHandle<*mut root::JSString>,
    _: root::JS::SavedFrameSelfHosted,
) -> root::JS::SavedFrameResult {
    let v = slot(*savedFrame.ptr, NAME);
    *namep.ptr = v.filter(|v| v.is_string()).map_or(ptr::null_mut(), |v| v.to_string());
    result(v.is_some())
}

pub(crate) unsafe fn GetSavedFrameParent(
    _: *mut root::JSContext,
    _: *mut root::JSPrincipals,
    savedFrame: root::JS::Handle<*mut root::JSObject>,
    parentp: root::JS::MutableHandle<*mut root::JSObject>,
    _: root::JS::SavedFrameSelfHosted,
) -> root::JS::SavedFrameResult {
    let v = slot(*savedFrame.ptr, PARENT);
    *parentp.ptr = v.map_or(ptr::null_mut(), |v| v.to_object_or_null());
    result(v.is_some())
}

pub(crate) unsafe fn BuildStackString(
    cx: *mut root::JSContext,
    _: *mut root::JSPrincipals,
    stack: HandleObject,
    stringp: root::JS::MutableHandleString,
    indent: usize,
    stackFormat: root::js::StackFormat,
) -> bool {
    let mut out = String::new();
    let mut frame = *stack.ptr;
    let string = |v: JSVal| String::from_utf16_lossy(&to_str(v.to_string()).get().units().to_vec());
    while let Some(source) = slot(frame, SOURCE) {
        let at = |i| slot(frame, i).expect("a saved frame");
        let place = format!("{}:{}:{}", string(source), at(LINE).to_int32(), at(COLUMN).to_int32());
        let name = at(NAME);
        let name = if name.is_string() { string(name) } else { String::new() };
        out += &" ".repeat(indent);
        out += &match (stackFormat, name.is_empty()) {
            (root::js::StackFormat::V8, false) => format!("    at {name} ({place})\n"),
            (root::js::StackFormat::V8, true) => format!("    at {place}\n"),
            _ => format!("{name}@{place}\n"),
        };
        frame = at(PARENT).to_object_or_null();
    }
    *stringp.ptr = from_str(Cx::from_raw(cx).scope().string(&out));
    true
}
