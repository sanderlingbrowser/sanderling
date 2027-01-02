/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this file,
 * You can obtain one at http://mozilla.org/MPL/2.0/. */

#![crate_name = "mozjs"]
#![crate_type = "rlib"]
#![allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    improper_ctypes
)]
#![cfg_attr(feature = "crown", feature(register_tool))]
#![cfg_attr(feature = "crown", register_tool(crown))]

//!
//! This crate contains Rust bindings to the [SpiderMonkey Javascript engine][1]
//! developed by Mozilla.
//!
//! These bindings are designed to be a fairly straightforward translation to the C++ API, while
//! taking advantage of Rust's memory safety. For more about the Spidermonkey API, see the
//! [embedding examples][2] on GitHub.
//!
//! The code from User Guide sections [A minimal example](https://github.com/servo/mozjs/blob/main/mozjs/examples/minimal.rs) and
//! [Running scripts](https://github.com/servo/mozjs/blob/main/mozjs/examples/eval.rs) are also included.
//!
//! [1]: https://firefox-source-docs.mozilla.org/js/index.html
//! [2]: https://github.com/mozilla-spidermonkey/spidermonkey-embedding-examples/
//!

/// Body of the SpiderMonkey functions that have no implementation yet.
macro_rules! engine_todo {
    ($name:expr) => {
        panic!("mozjs on j8: `{}` is not implemented", $name)
    };
}

pub mod sys;

mod engine;

pub mod jsapi {
    // Resolve ambiguous imports
    pub use crate::sys::jsapi::js::detail;
    pub use crate::sys::jsapi::JS::{FrontendContext, MemoryUse};

    pub use crate::sys::jsapi::glue::*;
    pub use crate::sys::jsapi::js::detail::*;
    pub use crate::sys::jsapi::js::*;
    pub use crate::sys::jsapi::mozilla::MallocSizeOf;
    pub use crate::sys::jsapi::JS::detail::*;
    pub use crate::sys::jsapi::JS::shadow::Object;
    pub use crate::sys::jsapi::JS::Scalar::Type;
    pub use crate::sys::jsapi::JS::*;
    pub use crate::sys::jsapi::*;
}

#[macro_use]
pub mod rust;

pub mod cell;
mod consts;
pub mod context;
pub mod conversions;
/// Scripts that stand still for the developer tools. See [`debug::Host`].
pub mod debug {
    pub use crate::engine::debug::{
        serve, use_for_next_runtime, Action, CallFrame, Host, Location, Nudge, Order, Pause,
        PauseOnExceptions, Primitive, Property, Reason, Remote, ScopeKind, Script, ScriptKind,
        ScriptText,
    };
}
pub mod error;
pub mod gc;
pub mod offthread;
pub mod panic;
pub mod realm;
pub mod typedarray;

/// Keeps the machine code of scripts for the next run of the program.
pub use j8::cranelift::keep as keep_machine_code;
/// Machine code of the scripts of pages, from one process to the next: see there.
pub use j8::cranelift::{
    Gift as MachineCodeGift, Lasting as LastingMachineCode, give as give_machine_code,
    never_keep as never_keep_machine_code, report as report_machine_code,
    take_later as take_machine_code_later, target as machine_code_target,
};

pub use crate::consts::*;
pub use crate::sys::glue;
pub use crate::sys::jsid;
pub use crate::sys::jsval;

pub use crate::jsval::JS_ARGV;
pub use crate::jsval::JS_CALLEE;
