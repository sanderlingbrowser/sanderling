/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![deny(unsafe_code)]

/// Sanderling: WebGL in a process of its own.
pub mod apart;

pub use webgl_mode::WebGLComm;

mod webgl_limits;
mod webgl_mode;
pub mod webgl_thread;

/// Sanderling: for the statistics, see `sanderling_webgl::stats`.
pub use sanderling_webgl::stats::SHOWN;
