/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::thread::JoinHandle;

use log::debug;
use paint_api::{CrossProcessPaintApi, WebRenderExternalImageIdManager};
use servo_canvas_traits::webgl::{WebGLMsg, WebGLThreads, webgl_channel};

use crate::webgl_thread::{WebGLFronts, WebGLThread, WebGLThreadInit};

pub struct WebGLComm {
    pub webgl_threads: WebGLThreads,
    pub fronts: WebGLFronts,
    /// A `JoinHandle` which can be joined after sending the `WebGLMsg::Exit`
    /// message to the `WebGLThread`.
    pub join_handle: JoinHandle<()>,
}

impl WebGLComm {
    /// Creates a new `WebGLComm` object.
    pub fn new(
        paint_api: CrossProcessPaintApi,
        external_image_id_manager: WebRenderExternalImageIdManager,
    ) -> WebGLComm {
        debug!("WebGLThreads::new()");
        let (sender, receiver) = webgl_channel::<WebGLMsg>().unwrap();
        let fronts = WebGLFronts::default();

        // This implementation creates a single `WebGLThread` for all the pipelines.
        let init = WebGLThreadInit {
            paint_api,
            external_image_id_manager,
            sender: sender.clone(),
            receiver,
            fronts: fronts.clone(),
        };

        let join_handle = WebGLThread::run_on_own_thread(init);

        WebGLComm {
            webgl_threads: WebGLThreads(sender),
            fronts,
            join_handle,
        }
    }
}
