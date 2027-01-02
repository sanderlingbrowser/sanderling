/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use webgpu_traits::id::*;
use webgpu_traits::{WebGPUDevice, WebGPUMsg};

/// Sanderling: brings a message about a device to the worker that made it.
type ToWorker = Box<dyn Fn(WebGPUMsg) + Send>;

/// Sanderling: names the objects of WebGPU of a page and its workers. No name is used twice.
#[derive(Default)]
pub struct IdentityHub {
    last: AtomicU64,
    /// Devices made in workers. WebGPU's messages arrive at the page's thread, which has no access
    /// to the workers' objects.
    workers: Mutex<HashMap<WebGPUDevice, ToWorker>>,
}

impl fmt::Debug for IdentityHub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentityHub").field("last", &self.last).finish()
    }
}

impl IdentityHub {
    fn workers(&self) -> MutexGuard<'_, HashMap<WebGPUDevice, ToWorker>> {
        self.workers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn add_worker_device(&self, device: WebGPUDevice, to_worker: ToWorker) {
        self.workers().insert(device, to_worker);
    }

    /// Passes the message on if it is about a worker's device. Gives it back if it is not.
    pub fn forward_to_worker(&self, message: WebGPUMsg) -> Option<WebGPUMsg> {
        let mut workers = self.workers();
        let device = match &message {
            WebGPUMsg::FreeDevice { device_id, .. } => WebGPUDevice(*device_id),
            WebGPUMsg::UncapturedError { device, .. } | WebGPUMsg::DeviceLost { device, .. } => {
                *device
            },
            WebGPUMsg::Exit => {
                for (_, to_worker) in workers.drain() {
                    to_worker(WebGPUMsg::Exit);
                }
                return Some(message);
            },
        };
        if matches!(message, WebGPUMsg::FreeDevice { .. }) {
            let Some(to_worker) = workers.remove(&device) else {
                return Some(message);
            };
            to_worker(message);
            return None;
        }
        let Some(to_worker) = workers.get(&device) else {
            return Some(message);
        };
        to_worker(message);
        None
    }

    fn next(&self) -> u64 {
        self.last.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn create_context_id(&self) -> u64 {
        self.next()
    }

    pub fn create_device_id(&self) -> DeviceId {
        DeviceId(self.next())
    }

    pub fn create_queue_id(&self) -> QueueId {
        QueueId(self.next())
    }

    pub fn create_adapter_id(&self) -> AdapterId {
        AdapterId(self.next())
    }

    pub fn create_buffer_id(&self) -> BufferId {
        BufferId(self.next())
    }

    pub fn create_bind_group_id(&self) -> BindGroupId {
        BindGroupId(self.next())
    }

    pub fn create_bind_group_layout_id(&self) -> BindGroupLayoutId {
        BindGroupLayoutId(self.next())
    }

    pub fn create_compute_pipeline_id(&self) -> ComputePipelineId {
        ComputePipelineId(self.next())
    }

    pub fn create_pipeline_layout_id(&self) -> PipelineLayoutId {
        PipelineLayoutId(self.next())
    }

    pub fn create_shader_module_id(&self) -> ShaderModuleId {
        ShaderModuleId(self.next())
    }

    pub fn create_command_encoder_id(&self) -> CommandEncoderId {
        CommandEncoderId(self.next())
    }

    pub fn create_command_buffer_id(&self) -> CommandBufferId {
        CommandBufferId(self.next())
    }

    pub fn create_sampler_id(&self) -> SamplerId {
        SamplerId(self.next())
    }

    pub fn create_render_pipeline_id(&self) -> RenderPipelineId {
        RenderPipelineId(self.next())
    }

    pub fn create_texture_id(&self) -> TextureId {
        TextureId(self.next())
    }

    pub fn create_texture_view_id(&self) -> TextureViewId {
        TextureViewId(self.next())
    }

    pub fn create_render_bundle_id(&self) -> RenderBundleId {
        RenderBundleId(self.next())
    }

    pub fn create_compute_pass_id(&self) -> ComputePassEncoderId {
        ComputePassEncoderId(self.next())
    }

    pub fn create_render_pass_id(&self) -> RenderPassEncoderId {
        RenderPassEncoderId(self.next())
    }

    pub fn create_query_set_id(&self) -> QuerySetId {
        QuerySetId(self.next())
    }

    pub fn create_external_texture_id(&self) -> ExternalTextureId {
        ExternalTextureId(self.next())
    }

    pub fn create_render_bundle_encoder_id(&self) -> RenderBundleEncoderId {
        RenderBundleEncoderId(self.next())
    }
}
