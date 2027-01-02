/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what pages write down for the painter in `blocking_wheel`, `opacities` and
//! `transforms`. If they run in a process of their own, the notes are made there and sent to the
//! browser's process.

use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use servo_base::id::PipelineId;
use webrender_api::units::LayoutTransform;

use crate::{blocking_wheel, opacities, transforms};

#[derive(Debug, Deserialize, Serialize)]
pub enum PainterNote {
    BlockingWheel(PipelineId),
    SetOpacities(PipelineId, Vec<(u64, f32)>),
    UpdateOpacities(PipelineId, Vec<(u64, f32)>),
    RemoveOpacities(PipelineId),
    SetTransforms(PipelineId, Vec<(u64, LayoutTransform)>),
    UpdateTransforms(PipelineId, Vec<(u64, LayoutTransform)>),
    RemoveTransforms(PipelineId),
}

impl PainterNote {
    /// The page that it is about.
    pub fn page(&self) -> PipelineId {
        match self {
            Self::BlockingWheel(page) |
            Self::SetOpacities(page, _) |
            Self::UpdateOpacities(page, _) |
            Self::RemoveOpacities(page) |
            Self::SetTransforms(page, _) |
            Self::UpdateTransforms(page, _) |
            Self::RemoveTransforms(page) => *page,
        }
    }
}

/// Only set in a content process.
static SENDER: OnceLock<Mutex<Sender>> = OnceLock::new();

type Sender = Box<dyn Fn(PainterNote) + Send>;

/// Call this once at the start of a content process. The notes must arrive in order with new
/// display lists and with requests for frames.
pub fn send_with(sender: impl Fn(PainterNote) + Send + 'static) {
    _ = SENDER.set(Mutex::new(Box::new(sender)));
}

pub(crate) fn pass_on(note: impl FnOnce() -> PainterNote) {
    if let Some(sender) = SENDER.get() {
        sender.lock().unwrap_or_else(|error| error.into_inner())(note());
    }
}

/// In the browser's process, for a note from a content process.
pub fn receive(note: PainterNote) {
    match note {
        PainterNote::BlockingWheel(page) => blocking_wheel::add(page),
        PainterNote::SetOpacities(page, values) => {
            opacities::set(page, values.into_iter().collect());
        },
        PainterNote::UpdateOpacities(page, values) => {
            opacities::update(page, &values);
        },
        PainterNote::RemoveOpacities(page) => opacities::remove(page),
        PainterNote::SetTransforms(page, values) => transforms::set(page, values),
        PainterNote::UpdateTransforms(page, values) => {
            transforms::update(page, &values);
        },
        PainterNote::RemoveTransforms(page) => transforms::remove(page),
    }
}
