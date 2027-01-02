/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Compile options and classic scripts.

use std::ffi::{c_uint, CString};
use std::sync::Arc;

use j8::compiler::Compile as _;

use super::*;

/// What a `JS::ReadOnlyCompileOptions*` points to. Rust writes SpiderMonkey's fields itself, so
/// the real struct comes first.
#[repr(C)]
pub(crate) struct CompileOptions {
    pub base: root::JS::ReadOnlyCompileOptions,
    pub filename: CString,
    /// The scripts of the runtime the options were made in.
    pub cache: Arc<Scripts>,
}

impl CompileOptions {
    /// Whether this is a script that the page names by an address, and nothing that is part of the
    /// page or made by scripts.
    pub fn is_from_a_file(&self) -> bool {
        let kind = self.base._base.introductionType;
        // SAFETY: whoever set it gave a text that lasts.
        !kind.is_null()
            && matches!(unsafe { CStr::from_ptr(kind) }.to_bytes(), b"srcScript" | b"importedModule")
    }

    pub unsafe fn from_raw<'a>(options: *const root::JS::ReadOnlyCompileOptions) -> &'a Self {
        &*options.cast()
    }
}

/// What a `JSScript*` points to. It is not in the collected heap: its realm keeps it. The code is
/// kept by what roots the script, or can still run it.
pub(crate) struct Script {
    main: f::FuncId,
    code: Cell<f::Code>,
    pub private: Cell<JSVal>,
    /// The record of a module's script.
    pub module: Cell<*mut root::JSObject>,
}

impl Script {
    /// For a place that roots `script`.
    pub unsafe fn trace(trc: *mut root::JSTracer, script: *mut root::JSScript) {
        if let Some(script) = script.cast::<Script>().as_ref() {
            Tracer::trace(trc, script.code.as_ptr());
        }
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        let release = try_current().and_then(|cx| cx.options.release.get());
        if let (Some(release), false) = (release, self.private.get().is_undefined()) {
            unsafe { release(self.private.as_ptr()) };
        }
    }
}

impl Cx {
    /// The `JSScript` of the script whose first function is `base`.
    pub fn script(&self, base: u32) -> *mut Script {
        let main = f::FuncId(base + j8::bytecode::Unit::MAIN);
        let realm = self.realm();
        let mut scripts = realm.heap().scripts.borrow_mut();
        let script = scripts.entry(base).or_insert_with(|| {
            Box::new(Script {
                main,
                code: Cell::new(unsafe { &*self.executor }.code_of(main)),
                private: Cell::new(crate::sys::jsval::UNDEFINED_VALUE),
                module: Cell::new(ptr::null_mut()),
            })
        });
        ptr::from_mut(&mut **script)
    }

    /// The script of a function that may be of another realm than the current one: a page can call the functions of a frame.
    pub fn script_anywhere(&self, base: u32) -> *mut Script {
        let known = |realm: &RealmData| realm.heap().scripts.borrow_mut().get_mut(&base).map(|s| ptr::from_mut(&mut **s));
        known(&self.realm())
            .or_else(|| all_realms().into_iter().find_map(|realm| known(unsafe { &*realm })))
            .unwrap_or_else(|| self.script(base))
    }

    pub fn add_script(&self, main: f::FuncId) -> *mut Script {
        self.script(main.0 - j8::bytecode::Unit::MAIN)
    }

    /// Remembers that the errors of a script are not for the page to see: it is from another site that did not allow that.
    pub fn mute(&self, main: f::FuncId) {
        self.reports.muted.borrow_mut().insert(main.0 - j8::bytecode::Unit::MAIN);
    }

    /// As `checked`, for what compiled `file`: a syntax error is at its start where the
    /// compiler does not say more.
    pub fn compiled<T>(&self, r: Result<T, f::Error>, file: &str, line: u32) -> Option<T> {
        let r = r.map_err(|e| match e {
            f::Error::Syntax(m, place) => {
                let (line, column) = place.unwrap_or((line, 1));
                *self.reports.syntax.borrow_mut() = Site { file: file.into(), line, column };
                let m = m.strip_prefix(&format!("{file}: ")).map(Into::into).unwrap_or(m);
                f::Error::Syntax(m, place)
            }
            e => e,
        });
        self.checked(r)
    }
}

pub(crate) unsafe fn SetScriptPrivate(script: *mut root::JSScript, value: *const JSVal) {
    let private = &(*script.cast::<Script>()).private;
    let options = &current().options;
    let old = private.replace(*value);
    if let (Some(release), false) = (options.release.get(), old.is_undefined()) {
        release(&old);
    }
    if let (Some(add_ref), false) = (options.add_ref.get(), (*value).is_undefined()) {
        add_ref(value);
    }
}

pub(crate) unsafe fn JS_GetScriptPrivate(
    script: *mut root::JSScript,
    dest: root::JS::MutableHandleValue,
) {
    let script = script.cast::<Script>().as_ref();
    *dest.ptr = script.map_or(crate::sys::jsval::UNDEFINED_VALUE, |s| s.private.get());
}

pub(crate) unsafe fn JS_GetScriptedCallerPrivate(
    cx: *mut root::JSContext,
    dest: root::JS::MutableHandleValue,
) {
    let cx = Cx::from_raw(cx);
    let executor = &*cx.executor;
    let script = executor.running_script().map(|s| cx.script_anywhere(executor.origin(s)));
    JS_GetScriptPrivate(script.map_or(ptr::null_mut(), |s| s.cast()), dest);
}

pub(crate) unsafe fn JS_GetGlobalFromScript(_: *mut root::JSScript) -> *mut root::JSObject {
    // Scripts are asked for this where they run.
    from_object(current().realm().global())
}

pub(crate) unsafe fn NewCompileOptions(
    cx: *mut root::JSContext,
    aFile: *const c_char,
    aLine: c_uint,
) -> *mut root::JS::ReadOnlyCompileOptions {
    let mut base: root::JS::ReadOnlyCompileOptions = std::mem::zeroed();
    base.lineno = aLine;
    let filename = if aFile.is_null() { CString::default() } else { CStr::from_ptr(aFile).to_owned() };
    Box::into_raw(Box::new(CompileOptions { base, filename, cache: Cx::from_raw(cx).scripts.clone() })).cast()
}

pub(crate) unsafe fn DeleteCompileOptions(aOpts: *mut root::JS::ReadOnlyCompileOptions) {
    drop(Box::from_raw(aOpts.cast::<CompileOptions>()));
}

/// The text of a script. Its first line is `lineno`: the engine counts from 1, so the lines
/// before it are added empty.
pub(crate) fn padded(lineno: u32, text: &str) -> f::ScriptText {
    f::ScriptText::below(lineno.saturating_sub(1) as usize, text)
}

pub(crate) unsafe fn utf8_text<'a>(
    source: *mut root::JS::SourceText<root::mozilla::Utf8Unit>,
) -> std::borrow::Cow<'a, str> {
    if (*source).length_ == 0 {
        return "".into();
    }
    let bytes = std::slice::from_raw_parts((*source).units_.cast::<u8>(), (*source).length_ as usize);
    String::from_utf8_lossy(bytes)
}

pub(crate) unsafe fn utf16_text(source: *mut root::JS::SourceText<u16>) -> String {
    if (*source).length_ == 0 {
        return String::new();
    }
    let units = std::slice::from_raw_parts((*source).units_, (*source).length_ as usize);
    String::from_utf16_lossy(units)
}

/// Calls `load`, which loads a script that is from a file of its own or not.
pub(crate) fn load_from<R>(is_from_a_file: bool, load: impl FnOnce() -> R) -> R {
    if is_from_a_file { j8::cranelift::from_a_file(load) } else { load() }
}

unsafe fn compile(
    cx: &Cx,
    options: *const root::JS::ReadOnlyCompileOptions,
    text: &str,
) -> Option<f::FuncId> {
    let options = CompileOptions::from_raw(options);
    let file = options.filename.to_string_lossy();
    let made = options.cache.script(options.base.lineno, text, &file);
    let made = cx.compiled(made, &file, options.base.lineno)?;
    let load = || (*cx.executor).load_script(cx.scope().mc, made.unit(), &file, made.text);
    let main = load_from(options.is_from_a_file(), load);
    if options.base._base.mutedErrors_ {
        cx.mute(main);
    }
    cx.note_script(main, debug::ScriptKind::Script);
    Some(main)
}

unsafe fn run(cx: &Cx, main: f::FuncId, rval: root::JS::MutableHandle<JSVal>) -> bool {
    let r = (*cx.executor).run_script_safe(cx.scope(), main);
    match cx.checked(r) {
        Some(v) => {
            if !rval.ptr.is_null() {
                *rval.ptr = from_value(v);
            }
            true
        }
        None => false,
    }
}

unsafe fn evaluate(
    cx: *mut root::JSContext,
    options: *const root::JS::ReadOnlyCompileOptions,
    text: &str,
    rval: root::JS::MutableHandle<JSVal>,
) -> bool {
    let cx = Cx::from_raw(cx);
    match compile(cx, options, text) {
        Some(main) => run(cx, main, rval),
        None => false,
    }
}

pub(crate) unsafe fn Evaluate(
    cx: *mut root::JSContext,
    options: *const root::JS::ReadOnlyCompileOptions,
    srcBuf: *mut root::JS::SourceText<u16>,
    rval: root::JS::MutableHandle<JSVal>,
) -> bool {
    evaluate(cx, options, &utf16_text(srcBuf), rval)
}

pub(crate) unsafe fn Evaluate2(
    cx: *mut root::JSContext,
    options: *const root::JS::ReadOnlyCompileOptions,
    srcBuf: *mut root::JS::SourceText<root::mozilla::Utf8Unit>,
    rval: root::JS::MutableHandle<JSVal>,
) -> bool {
    evaluate(cx, options, &utf8_text(srcBuf), rval)
}

unsafe fn script(
    cx: *mut root::JSContext,
    options: *const root::JS::ReadOnlyCompileOptions,
    text: &str,
) -> *mut root::JSScript {
    let Some(main) = compile(Cx::from_raw(cx), options, text) else { return ptr::null_mut() };
    Cx::from_raw(cx).add_script(main).cast()
}

pub(crate) unsafe fn Compile(
    cx: *mut root::JSContext,
    options: *const root::JS::ReadOnlyCompileOptions,
    srcBuf: *mut root::JS::SourceText<u16>,
) -> *mut root::JSScript {
    script(cx, options, &utf16_text(srcBuf))
}

pub(crate) unsafe fn Compile1(
    cx: *mut root::JSContext,
    options: *const root::JS::ReadOnlyCompileOptions,
    srcBuf: *mut root::JS::SourceText<root::mozilla::Utf8Unit>,
) -> *mut root::JSScript {
    script(cx, options, &utf8_text(srcBuf))
}

pub(crate) unsafe fn JS_ExecuteScript(
    cx: *mut root::JSContext,
    script: root::JS::Handle<*mut root::JSScript>,
    rval: root::JS::MutableHandle<JSVal>,
) -> bool {
    let script = &*(*script.ptr).cast::<Script>();
    run(Cx::from_raw(cx), script.main, rval)
}

// Functions made of text, as for event handler attributes.

/// An environment chain is a rooted list of objects (see `CreateRootedObjectVector`).
pub(crate) unsafe fn NewEnvironmentChain(
    cx: *mut root::JSContext,
    _: root::JS::SupportUnscopables,
) -> *mut root::JS::EnvironmentChain {
    CreateRootedObjectVector(cx).cast()
}

pub(crate) unsafe fn AppendToEnvironmentChain(
    chain: *mut root::JS::EnvironmentChain,
    obj: *mut root::JSObject,
) -> bool {
    (*chain.cast::<Vec<*mut root::JSObject>>()).push(obj);
    true
}

pub(crate) unsafe fn DeleteEnvironmentChain(chain: *mut root::JS::EnvironmentChain) {
    DeleteRootedObjectVector(chain.cast());
}

/// The function is made inside a `with` statement for each object of the chain, the first one
/// innermost.
pub(crate) unsafe fn CompileFunction(
    cx: *mut root::JSContext,
    envChain: *const root::JS::EnvironmentChain,
    options: *const root::JS::ReadOnlyCompileOptions,
    name: *const c_char,
    nargs: c_uint,
    argnames: *const *const c_char,
    srcBuf: *mut root::JS::SourceText<u16>,
) -> *mut root::JSFunction {
    let cx = Cx::from_raw(cx);
    let chain = envChain.cast::<Vec<*mut root::JSObject>>().as_ref();
    let chain = chain.map_or(&[][..], |c| c.as_slice());
    let args: Vec<_> = (0..nargs as usize).map(|i| text(*argnames.add(i))).collect();
    let args = args.join(",");
    let body = utf16_text(srcBuf);
    let options = CompileOptions::from_raw(options);
    let (file, line) = (options.filename.to_string_lossy(), options.base.lineno);
    // The text must not close the brackets around it. One that does so cannot fit into both of these: after the bracket the first needs a comma, and the second
    // must not have one.
    for alone in [format!("({{f({args}){{{body}\n}}}})"), format!("function f({args}){{{body}\n}}")] {
        let alone = padded(line, &alone);
        let unit = j8::bytecode::Unit::compile_lazily(&alone, &file, options.cache.debug_info());
        if cx.compiled(unit, &file, line).is_none() {
            return ptr::null_mut();
        }
    }
    let params: Vec<String> = (0..chain.len()).map(|i| format!("$scope{i}")).collect();
    let withs: String = params.iter().rev().map(|p| format!("with({p})")).collect();
    let whole = format!(
        "(function({}){{{withs}return function({args}){{{body}\n}}}})",
        params.join(",")
    );
    let whole = padded(line, &whole);
    let unit = j8::bytecode::Unit::compile_lazily(&whole, &file, options.cache.debug_info());
    let Some(unit) = cx.compiled(unit, &file, line) else { return ptr::null_mut() };
    let main = (*cx.executor).load_script(cx.scope().mc, unit, &file, whole);
    cx.note_script(main, debug::ScriptKind::Handler);
    // Nothing of the page's runs in these two, so nothing is collected.
    let r = (*cx.executor).run_script(cx.scope(), main);
    let Some(maker) = cx.checked(r) else { return ptr::null_mut() };
    let scopes: Vec<Value> = chain.iter().map(|o| to_object(*o).into()).collect();
    let r = cx.scope().call(maker, Value::Undefined, &scopes);
    let Some(function) = cx.checked(r) else { return ptr::null_mut() };
    let Some(function) = function.as_object().filter(|o| cx.scope().is_callable((*o).into())) else {
        return ptr::null_mut();
    };
    let a = cx.scope();
    let name = a.string(&text(name)).into();
    function.define(a.mc, "name", f::Property { writable: false, ..f::Property::hidden(name) });
    from_object(function).cast()
}
