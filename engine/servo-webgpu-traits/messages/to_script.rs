/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! IPC messages that are sent to the ScriptThread.

use serde::{Deserialize, Serialize};
use servo_base::id::PipelineId;

use crate::id::DeviceId;
use crate::{DeviceLostReason, Error, WebGPUDevice};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum WebGPUMsg {
    FreeDevice {
        device_id: DeviceId,
        pipeline_id: PipelineId,
    },
    UncapturedError {
        device: WebGPUDevice,
        pipeline_id: PipelineId,
        error: Error,
    },
    DeviceLost {
        device: WebGPUDevice,
        pipeline_id: PipelineId,
        reason: DeviceLostReason,
        msg: String,
    },
    Exit,
}
