/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: pages that want to use a camera, a microphone or a screen.

use embedder_traits::capture::{CaptureDevice, CaptureError, CaptureWish, CapturedTrack};
use servo_base::generic_channel::GenericCallback;
use servo_url::ImmutableOrigin;

/// A question of a page or a frame in it. Without an answer, it learns that it was not allowed.
///
/// `origin` was checked against what the browser knows about the process that asks. It can be
/// another one than that of the page in the tab, which the user has to be told.
pub struct CaptureRequest {
    pub wish: CaptureWish,
    pub origin: ImmutableOrigin,
    answer: Option<GenericCallback<Result<Vec<CapturedTrack>, CaptureError>>>,
}

impl CaptureRequest {
    pub(crate) fn new(
        wish: CaptureWish,
        origin: ImmutableOrigin,
        answer: GenericCallback<Result<Vec<CapturedTrack>, CaptureError>>,
    ) -> Self {
        Self { wish, origin, answer: Some(answer) }
    }

    /// Returns whether the page still heard it.
    pub fn answer(mut self, answer: Result<Vec<CapturedTrack>, CaptureError>) -> bool {
        self.answer.take().is_some_and(|callback| callback.send(answer).is_ok())
    }
}

impl Drop for CaptureRequest {
    fn drop(&mut self) {
        if let Some(callback) = self.answer.take() {
            let _ = callback.send(Err(CaptureError::NotAllowed));
        }
    }
}

/// `enumerateDevices()`. Without an answer, there are none.
pub struct CaptureDevicesRequest {
    pub origin: ImmutableOrigin,
    answer: Option<GenericCallback<Vec<CaptureDevice>>>,
}

impl CaptureDevicesRequest {
    pub(crate) fn new(
        origin: ImmutableOrigin,
        answer: GenericCallback<Vec<CaptureDevice>>,
    ) -> Self {
        Self { origin, answer: Some(answer) }
    }

    pub fn answer(mut self, devices: Vec<CaptureDevice>) {
        if let Some(callback) = self.answer.take() {
            let _ = callback.send(devices);
        }
    }
}

impl Drop for CaptureDevicesRequest {
    fn drop(&mut self) {
        if let Some(callback) = self.answer.take() {
            let _ = callback.send(Vec::new());
        }
    }
}
