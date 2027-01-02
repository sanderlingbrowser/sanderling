/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */
//! Scripts compiled on any thread and brought into a realm later (SpiderMonkey's stencils).

use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

/// What a `JS::Stencil*` points to.
struct Stencil {
    count: AtomicU32,
    file: String,
    is_from_a_file: bool,
    made: Made,
    is_muted: bool,
}

/// What a `JS::FrontendContext*` points to: what went wrong in it.
#[derive(Default)]
struct Frontend {
    failed: Option<(f::Error, String, u32)>,
}

pub(crate) unsafe fn NewFrontendContext(
    _: *const root::JS::FrontendContextCreationOptions,
) -> *mut root::JS::FrontendContext {
    Box::into_raw(Box::<Frontend>::default()).cast()
}

pub(crate) unsafe fn DestroyFrontendContext(fc: *mut root::JS::FrontendContext) {
    drop(Box::from_raw(fc.cast::<Frontend>()));
}

pub(crate) unsafe fn SetNativeStackQuota(
    _: *mut root::JS::FrontendContext,
    _: root::JS::NativeStackSize,
) {
}

pub(crate) unsafe fn OwningCompileOptions_for_fc(
    _: *mut root::JS::FrontendContext,
    rhs: *const root::JS::ReadOnlyCompileOptions,
) -> *mut root::JS::OwningCompileOptions {
    let from = CompileOptions::from_raw(rhs);
    // The fields are plain data, but for what C++ code of SpiderMonkey's would fill in.
    let options = CompileOptions { base: ptr::read(&from.base), filename: from.filename.clone(), cache: from.cache.clone() };
    Box::into_raw(Box::new(options)).cast()
}

pub(crate) unsafe fn DeleteOwningCompileOptions(opts: *mut root::JS::OwningCompileOptions) {
    DeleteCompileOptions(opts.cast());
}

pub(crate) unsafe fn CompileGlobalScriptToStencil_C(
    fc: *mut root::JS::FrontendContext,
    options: *const root::JS::ReadOnlyCompileOptions,
    srcBuf: *mut root::JS::SourceText<root::mozilla::Utf8Unit>,
    out_stencil: *mut root::already_AddRefed<root::JS::Stencil>,
) {
    let stencil = compile(fc, options, srcBuf, Scripts::script);
    (&raw mut (*out_stencil).mRawPtr).write(stencil);
}

pub(crate) unsafe fn CompileModuleScriptToStencil2(
    fc: *mut root::JS::FrontendContext,
    options: *const root::JS::ReadOnlyCompileOptions,
    srcBuf: *mut root::JS::SourceText<root::mozilla::Utf8Unit>,
) -> root::already_AddRefed<root::JS::Stencil> {
    let mut stencil: root::already_AddRefed<root::JS::Stencil> = std::mem::zeroed();
    stencil.mRawPtr = compile(fc, options, srcBuf, Scripts::module);
    stencil
}

/// A new stencil, or null with the error left in `fc`.
unsafe fn compile(
    fc: *mut root::JS::FrontendContext,
    options: *const root::JS::ReadOnlyCompileOptions,
    srcBuf: *mut root::JS::SourceText<root::mozilla::Utf8Unit>,
    make: impl FnOnce(&Scripts, u32, &str, &str) -> Result<Made, f::Error>,
) -> *mut root::JS::Stencil {
    let options = CompileOptions::from_raw(options);
    let line = options.base.lineno;
    let file = options.filename.to_string_lossy().into_owned();
    match make(&options.cache, line, &utf8_text(srcBuf), &file) {
        Ok(made) => Box::into_raw(Box::new(Stencil { count: AtomicU32::new(1), file, is_from_a_file: options.is_from_a_file(), made, is_muted: options.base._base.mutedErrors_ })).cast(),
        Err(e) => {
            (*fc.cast::<Frontend>()).failed = Some((e, file, line));
            ptr::null_mut()
        }
    }
}

pub(crate) unsafe fn StencilRelease(stencil: *mut root::JS::Stencil) {
    let stencil = stencil.cast::<Stencil>();
    if (*stencil).count.fetch_sub(1, Ordering::AcqRel) == 1 {
        drop(Box::from_raw(stencil));
    }
}

pub(crate) unsafe fn PrepareForInstantiate(
    _: *mut root::JS::FrontendContext,
    _: *mut root::JS::Stencil,
    _: *mut root::JS::InstantiationStorage,
) -> bool {
    true
}

pub(crate) unsafe fn InstantiateGlobalStencil(
    cx: *mut root::JSContext,
    _: *const root::JS::InstantiateOptions,
    stencil: *mut root::JS::Stencil,
    _: *mut root::JS::InstantiationStorage,
) -> *mut root::JSScript {
    let cx = Cx::from_raw(cx);
    let Stencil { file, is_from_a_file, made, is_muted, .. } = &*stencil.cast::<Stencil>();
    let (unit, text) = (made.unit(), made.text.clone());
    let main = load_from(*is_from_a_file, || {
        (*cx.executor).load_script(cx.scope().mc, unit, file, text)
    });
    if *is_muted {
        cx.mute(main);
    }
    cx.note_script(main, debug::ScriptKind::Script);
    cx.add_script(main).cast()
}

pub(crate) unsafe fn InstantiateModuleStencil(
    cx: *mut root::JSContext,
    _: *const root::JS::InstantiateOptions,
    stencil: *mut root::JS::Stencil,
    _: *mut root::JS::InstantiationStorage,
) -> *mut root::JSObject {
    let Stencil { file, is_from_a_file, made, .. } = &*stencil.cast::<Stencil>();
    load_from(*is_from_a_file, || made_module(Cx::from_raw(cx), file, made.clone()))
}

pub(crate) unsafe fn HadFrontendErrors(fc: *mut root::JS::FrontendContext) -> bool {
    (*fc.cast::<Frontend>()).failed.is_some()
}

pub(crate) unsafe fn ConvertFrontendErrorsToRuntimeErrors(
    cx: *mut root::JSContext,
    fc: *mut root::JS::FrontendContext,
    _: *const root::JS::ReadOnlyCompileOptions,
) -> bool {
    if let Some((e, file, line)) = (*fc.cast::<Frontend>()).failed.take() {
        Cx::from_raw(cx).compiled(Err::<(), _>(e), &file, line);
    }
    true
}
