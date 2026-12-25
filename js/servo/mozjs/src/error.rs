/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Functions to throw JavaScript exceptions from Rust.

#![deny(missing_docs)]

use crate::context::JSContext;
use crate::jsapi::JSExnType;
use std::ffi::CStr;

/// Throw a `TypeError` with the given message.
pub fn throw_type_error(cx: &mut JSContext, error: &CStr) {
    unsafe { crate::engine::throw_error(cx.raw_cx(), JSExnType::JSEXN_TYPEERR, error) };
}

/// Throw a `RangeError` with the given message.
pub fn throw_range_error(cx: &mut JSContext, error: &CStr) {
    unsafe { crate::engine::throw_error(cx.raw_cx(), JSExnType::JSEXN_RANGEERR, error) };
}

/// Throw an `InternalError` with the given message.
pub fn throw_internal_error(cx: &mut JSContext, error: &CStr) {
    unsafe { crate::engine::throw_error(cx.raw_cx(), JSExnType::JSEXN_INTERNALERR, error) };
}
