/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::atomic::Ordering;
use std::thread::{self, JoinHandle};

use paint_api::{CrossProcessPaintApi, WebRenderExternalImageIdManager};
use servo_canvas_traits::webgl::{MAY_EXIT, WebGLMsg, WebGLThreads, webgl_channel};

use crate::apart::{Desk, Painter, Pictures, Start};
use crate::webgl_thread::{WebGLFronts, WebGLThread};

pub struct WebGLComm {
    pub webgl_threads: WebGLThreads,
    pub fronts: WebGLFronts,
    /// A `JoinHandle` which can be joined after sending the `WebGLMsg::Exit`
    /// message to the `WebGLThread`.
    pub join_handle: JoinHandle<()>,
}

impl WebGLComm {
    /// Creates a new `WebGLComm` object.
    ///
    /// Sanderling: with `start`, WebGL is in a process of its own. Without, a single thread here
    /// draws for all pages.
    pub fn new(
        paint_api: CrossProcessPaintApi,
        external_image_id_manager: WebRenderExternalImageIdManager,
        start: Option<Start>,
    ) -> WebGLComm {
        let (sender, receiver) = webgl_channel::<WebGLMsg>().unwrap();
        let fronts = WebGLFronts::default();
        let webgl_threads = WebGLThreads(sender.clone());
        let known = fronts.clone();
        let run = move || match start {
            Some(start) => {
                let desk = Desk {
                    start,
                    paint_api,
                    ids: external_image_id_manager,
                    fronts,
                    state: Default::default(),
                };
                desk.run(receiver, || MAY_EXIT.load(Ordering::Acquire));
            },
            None => {
                let pictures = Pictures::new(Painter::Here(paint_api));
                WebGLThread::new(sender, receiver, fronts, pictures)
                    .with_names_from(external_image_id_manager)
                    .process();
            },
        };
        let join_handle = thread::Builder::new()
            .name("WebGL".to_owned())
            .spawn(run)
            .expect("Thread spawning failed");
        WebGLComm { webgl_threads, fronts: known, join_handle }
    }
}
