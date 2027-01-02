/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Exceptions.

use super::*;

/// Throws an error of the class that `kind` names.
pub(crate) unsafe fn throw_error(
    cx: *mut root::JSContext,
    kind: root::JSExnType,
    message: &CStr,
) {
    use root::JSExnType as T;
    let kind = match kind {
        T::JSEXN_TYPEERR => f::ErrorKind::Type,
        T::JSEXN_RANGEERR => f::ErrorKind::Range,
        T::JSEXN_REFERENCEERR => f::ErrorKind::Reference,
        T::JSEXN_SYNTAXERR => f::ErrorKind::Syntax,
        T::JSEXN_EVALERR => f::ErrorKind::Eval,
        T::JSEXN_URIERR => f::ErrorKind::Uri,
        _ => f::ErrorKind::Error,
    };
    let _ = Cx::from_raw(cx).scope().throw(kind, &message.to_string_lossy());
}

pub(crate) unsafe fn JS_ReportErrorASCII(cx: *mut root::JSContext, format: *const c_char) {
    let _ = Cx::from_raw(cx).scope().throw(f::ErrorKind::Error, &text(format));
}

pub(crate) unsafe fn JS_ReportErrorUTF8(cx: *mut root::JSContext, format: *const c_char) {
    JS_ReportErrorASCII(cx, format);
}

pub(crate) unsafe fn JS_IsExceptionPending(cx: *mut root::JSContext) -> bool {
    Cx::from_raw(cx).scope().mc.exception().is_some()
}

pub(crate) unsafe fn JS_ClearPendingException(cx: *mut root::JSContext) {
    Cx::from_raw(cx).scope().mc.take_exception();
}

pub(crate) unsafe fn JS_GetPendingException(
    cx: *mut root::JSContext,
    vp: root::JS::MutableHandleValue,
) -> bool {
    match Cx::from_raw(cx).scope().mc.exception() {
        Some(v) => {
            *vp.ptr = from_value(v);
            JS_WrapValue(cx, vp)
        }
        None => false,
    }
}

pub(crate) unsafe fn JS_SetPendingException(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
    _: root::JS::ExceptionStackBehavior,
) {
    let cx = Cx::from_raw(cx);
    let (v, mc) = (to_value(*v.ptr), cx.scope().mc);
    // The embedder takes exceptions and puts them back: the script that threw one stays the one that did.
    let _ = if (*cx.executor).thrower_of(v).is_some() { mc.rethrow(v) } else { mc.raise(v) };
}
