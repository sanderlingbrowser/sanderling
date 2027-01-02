/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! WebGPU. Almost all of this crate was rewritten for Sanderling, see `engine/README.md`.

pub mod apart;
mod canvas;
mod encoders;
mod inbox;
mod objects;
mod poll_thread;
mod wgpu_thread;
