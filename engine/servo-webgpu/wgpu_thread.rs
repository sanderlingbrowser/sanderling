/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Does what the pages of one site ask of WebGPU. Rewritten for Sanderling and wgpu 31.
//!
//! This is the process with the driver, and everything in it
//! belongs to the one site. What a page sends was not checked before, so nothing here may trust it.

use std::borrow::Cow;
use std::fmt::Debug;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use log::warn;
use pixels::SnapshotPixelFormat;
use rustc_hash::FxHashMap;
use serde::Serialize;
use serde::de::DeserializeOwned;
use servo_base::generic_channel::{
    GenericCallback, GenericReceiver, GenericSender, GenericSharedMemory,
};
use servo_base::id::PipelineId;
use webgpu_traits::id::{BufferId, DeviceId, QueueId};
use webgpu_traits::{
    Adapter, BufferAccessError, BufferUpdate, Commands, DeviceDescriptor, DeviceLostReason, Error, Extent3d,
    HostMap, Mapping, Pass, Pipeline, PopError, QueueDescriptor, ShaderCompilationInfo,
    TexelCopyBufferLayout, TexelCopyTextureInfo, TextureDescriptor, TextureDimension, TextureFormat,
    TextureUsages, TextureViewDescriptor, WebGPU, WebGPUAdapter, WebGPUContextId, WebGPUDevice,
    WebGPUDeviceResponse, WebGPUMsg, WebGPUQueue, WebGPURequest,
};
use wgpu_core::binding_model::BindGroupLayout;
use wgpu_core::command::{ComputePassDescriptor, ResolvedRenderPassDescriptor};
use wgpu_core::device::Device;
use wgpu_core::device::queue::Queue;
use wgpu_core::instance::Instance;
use wgpu_core::pipeline::{CreatePipelineError, ShaderModuleDescriptor, ShaderModuleSource};
use wgpu_core::resource::{BufferAccessResult, ExternalTexture};
use wgpu_types::error::ErrorFilter;
use wgpu_types::{
    AdapterInfo, Backends, Color, ExperimentalFeatures, ExternalTextureDescriptor, ExternalTextureFormat,
    ExternalTextureTransferFunction, Features, InstanceDescriptor, InstanceFlags,
    Limits, MapMode, MemoryBudgetThresholds, MemoryHints, Origin3d, RequestAdapterOptions, ShaderRuntimeChecks,
    TextureAspect, Trace,
};

use crate::apart::{Answer, News};
use crate::canvas::{Canvas, Screen};
use crate::encoders;
use crate::inbox::Inbox;
use crate::objects::{Objects, Unknown};
use crate::poll_thread::Poller;

/// What pages can ask for. Not the time that the card needs for something: it is so exact that pages
/// could find out with it what others do.
fn offered(features: Features) -> Features {
    features & (Features::all_webgpu_mask() - Features::TIMESTAMP_QUERY)
}

/// What the standard has as the least. All systems that wgpu draws with have at least 128.
const IMMEDIATE_SIZE: u32 = 64;

/// The same for limits. The exact ones would tell pages which card it is, so there are only three
/// kinds of cards, with the numbers that wgpu has for them. Its own `apply_limit_buckets` finds
/// nothing in 31.0.1 together with `STRICT_WEBGPU_COMPLIANCE`, which sets a limit to 0 first.
fn offered_limits(limits: &Limits) -> Limits {
    const USUAL: Limits = Limits {
        max_bind_groups: 8,
        max_immediate_size: IMMEDIATE_SIZE,
        max_buffer_size: 1 << 30,
        max_color_attachment_bytes_per_sample: 64,
        max_compute_invocations_per_workgroup: 1024,
        max_compute_workgroup_size_x: 1024,
        max_compute_workgroup_size_y: 1024,
        max_compute_workgroup_storage_size: 32 << 10,
        max_inter_stage_shader_variables: 28,
        max_storage_textures_per_shader_stage: 8,
        max_storage_textures_in_vertex_stage: 8,
        max_storage_textures_in_fragment_stage: 8,
        max_texture_array_layers: 2048,
        max_texture_dimension_1d: 16384,
        max_texture_dimension_2d: 16384,
        max_vertex_attributes: 29,
        ..Limits::defaults()
    };
    const LARGE: Limits = Limits {
        max_color_attachment_bytes_per_sample: 128,
        max_sampled_textures_per_shader_stage: 48,
        max_storage_buffer_binding_size: 1 << 30,
        max_storage_buffers_per_shader_stage: 16,
        max_storage_buffers_in_vertex_stage: 16,
        max_storage_buffers_in_fragment_stage: 16,
        max_vertex_attributes: 30,
        ..USUAL
    };
    let kinds = [LARGE, USUAL, Limits { max_immediate_size: IMMEDIATE_SIZE, ..Limits::defaults() }].map(|mut kind| {
        kind.zero_native_only();
        kind
    });
    let mut fitting = kinds.into_iter().filter(|kind| kind.check_limits(limits));
    // Every card has to have at least the last ones.
    fitting.next().unwrap_or_else(|| limits.clone())
}

/// Runs something of our own, whose errors must not reach the page. None if there were any.
pub(crate) fn quietly<T>(device: &Device, work: impl FnOnce() -> T) -> Option<T> {
    let filters = [ErrorFilter::Validation, ErrorFilter::OutOfMemory, ErrorFilter::Internal];
    for filter in filters {
        device.push_error_scope(filter);
    }
    let result = work();
    let mut is_fine = device.is_valid();
    for _ in filters {
        if let Ok(Some(error)) = device.pop_error_scope() {
            warn!("WebGPU: {error}");
            is_fine = false;
        }
    }
    is_fine.then_some(result)
}

pub(crate) struct DeviceAndQueue {
    pub device: Arc<Device>,
    pub queue: Arc<Queue>,
    queue_id: QueueId,
    pipeline_id: PipelineId,
    is_lost: Arc<AtomicBool>,
}

#[expect(clippy::upper_case_acronyms)] // Name of the library
pub(crate) struct WGPU {
    inbox: Inbox,
    /// Where objects of the page send their commands: to this.
    sender: WebGPU,
    script_sender: GenericSender<WebGPUMsg>,
    pub(crate) news: GenericSender<News>,
    pub(crate) screen: Screen,
    instance: Arc<Instance>,
    adapters: FxHashMap<webgpu_traits::id::AdapterId, Arc<wgpu_core::instance::Adapter>>,
    pub(crate) devices: FxHashMap<DeviceId, DeviceAndQueue>,
    pub(crate) objects: Objects,
    pub(crate) canvases: FxHashMap<WebGPUContextId, Canvas>,
    /// What pages have seen of their buffers, so that they can see it again without new memory.
    seen: Arc<Mutex<FxHashMap<BufferId, GenericSharedMemory>>>,
    pub(crate) poller: Poller,
}

/// More canvases than a page has.
const MOST_CANVASES: usize = 1024;

impl WGPU {
    pub(crate) fn new(
        receiver: GenericReceiver<Vec<WebGPURequest>>,
        sender: WebGPU,
        script_sender: GenericSender<WebGPUMsg>,
        news: GenericSender<News>,
        answers: GenericReceiver<Answer>,
    ) -> Self {
        let descriptor = InstanceDescriptor {
            backends: Backends::VULKAN | Backends::METAL,
            flags: InstanceFlags::VALIDATION_INDIRECT_CALL |
                InstanceFlags::AUTOMATIC_TIMESTAMP_NORMALIZATION |
                InstanceFlags::STRICT_WEBGPU_COMPLIANCE,
            memory_budget_thresholds: MemoryBudgetThresholds {
                for_resource_creation: Some(95),
                for_device_loss: Some(99),
            },
            backend_options: Default::default(),
            display: None,
        };
        Self {
            inbox: Inbox::new(receiver),
            sender,
            script_sender,
            screen: Screen::new(news.clone(), answers),
            news,
            instance: Instance::new("Sanderling", descriptor, None),
            adapters: FxHashMap::default(),
            devices: FxHashMap::default(),
            objects: Objects::default(),
            canvases: FxHashMap::default(),
            seen: Default::default(),
            poller: Poller::new(),
        }
    }

    /// Until nobody needs it any longer.
    pub(crate) fn run(mut self) {
        'all: while let Some(requests) = self.inbox.next() {
            for request in requests {
                if matches!(request, WebGPURequest::Exit) {
                    break 'all;
                }
                self.handle(request);
            }
        }
    }

    /// Nothing happens with devices that are gone or lost, as the standard wants it.
    fn on(
        &mut self,
        device: DeviceId,
        work: impl FnOnce(&mut Objects, &Arc<Device>) -> Result<(), Unknown>,
    ) {
        let Some(there) = self.devices.get(&device) else {
            return;
        };
        if there.is_lost.load(Ordering::Acquire) {
            return;
        }
        if let Err(unknown) = work(&mut self.objects, &there.device) {
            there.device.handle_error(Error::from(unknown), None, "WebGPU");
        }
    }

    /// The same for each command in a list. False if the list is broken. Then nobody can know what the
    /// page wanted to draw, and its pass has to go: without an end, its encoder gives no commands.
    fn on_each<Command: DeserializeOwned>(
        &mut self,
        device: DeviceId,
        commands: &Commands,
        mut work: impl FnMut(&mut Objects, Command) -> Result<(), Unknown>,
    ) -> bool {
        let Some(there) = self.devices.get(&device) else {
            return true;
        };
        if there.is_lost.load(Ordering::Acquire) {
            return true;
        }
        let is_whole = commands.for_each(|command| {
            if let Err(unknown) = work(&mut self.objects, command) {
                there.device.handle_error(Error::from(unknown), None, "WebGPU");
            }
        });
        if !is_whole {
            let error = Error::Validation("These commands cannot be read".to_owned());
            there.device.handle_error(error, None, "WebGPU");
        }
        is_whole
    }

    fn handle(&mut self, request: WebGPURequest) {
        match request {
            WebGPURequest::Exit => {},
            WebGPURequest::CreateContext { context_id } => {
                if self.canvases.len() < MOST_CANVASES {
                    self.canvases.insert(context_id, Canvas::default());
                    self.tell(News::Made(context_id));
                }
            },
            WebGPURequest::SetImageKey { context_id, image_key, proof } => {
                self.tell(News::AddImage(context_id, image_key, proof));
            },
            WebGPURequest::Present { context_id, pending_texture, canvas_epoch } => {
                self.present(context_id, pending_texture, canvas_epoch);
            },
            WebGPURequest::GetImage { context_id, pending_texture, sender } => {
                self.get_image(context_id, pending_texture, sender);
            },
            WebGPURequest::DestroyContext { context_id, keeps_picture } => {
                self.canvases.remove(&context_id);
                self.screen.forget(context_id);
                self.tell(if keeps_picture {
                    News::Over(context_id)
                } else {
                    News::Removed(context_id)
                });
            },
            WebGPURequest::RequestAdapter { sender, options, adapter_id } => {
                let _ = sender.send(Some(self.request_adapter(options, adapter_id)));
            },
            WebGPURequest::RequestDevice {
                sender,
                adapter_id,
                descriptor,
                device_id,
                queue_id,
                pipeline_id,
            } => {
                let ids = (device_id, queue_id, pipeline_id);
                let response = self.request_device(adapter_id, descriptor, ids);
                let _ = sender.send(response);
            },
            WebGPURequest::BufferMapAsync {
                callback,
                buffer_id,
                device_id,
                host_map,
                offset,
                size,
                buffer_size: _,
            } => self.map(callback, (device_id, buffer_id), host_map, offset, size),
            WebGPURequest::UnmapBuffer { buffer_id, buffer_update } => {
                self.unmap(buffer_id, buffer_update);
            },
            WebGPURequest::CommandEncoderFinish {
                command_encoder_id,
                device_id,
                desc,
                command_buffer_id,
            } => self.on(device_id, |objects, _| {
                let encoder = objects.command_encoders.get(&command_encoder_id)?;
                objects.command_buffers.insert(command_buffer_id, encoder.finish(&desc));
                Ok(())
            }),
            WebGPURequest::CommandEncoderCommand { command_encoder_id, command, device_id } => {
                self.on(device_id, |objects, _| {
                    encoders::command_encoder(objects, command_encoder_id, command)
                });
            },
            WebGPURequest::CreateBindGroup { device_id, bind_group_id, descriptor } => {
                self.on(device_id, |objects, device| {
                    let group = device.create_bind_group(&objects.bind_group(descriptor)?);
                    objects.bind_groups.insert(bind_group_id, group);
                    Ok(())
                });
            },
            WebGPURequest::CreateBindGroupLayout {
                device_id,
                bind_group_layout_id,
                descriptor,
            } => self.on(device_id, |objects, device| {
                let layout = match descriptor {
                    Some(descriptor) => device.create_bind_group_layout(&descriptor),
                    // The page has heard of the error already.
                    None => BindGroupLayout::invalid(device, String::new()),
                };
                objects.bind_group_layouts.insert(bind_group_layout_id, layout);
                Ok(())
            }),
            WebGPURequest::CreateBuffer { device_id, buffer_id, descriptor } => {
                self.on(device_id, |objects, device| {
                    objects.buffers.insert(buffer_id, device.create_buffer(&descriptor));
                    Ok(())
                });
            },
            WebGPURequest::CreateCommandEncoder { device_id, command_encoder_id, desc } => {
                self.on(device_id, |objects, device| {
                    let encoder = device.create_command_encoder(&desc);
                    objects.command_encoders.insert(command_encoder_id, encoder);
                    Ok(())
                });
            },
            WebGPURequest::CreateComputePipeline {
                device_id,
                compute_pipeline_id: id,
                descriptor,
                async_sender,
            } => {
                let label = descriptor.label.as_deref().unwrap_or_default().to_owned();
                let mut error = None;
                let is_async = async_sender.is_some();
                self.on(device_id, |objects, device| {
                    let descriptor = objects.compute_pipeline(descriptor)?;
                    let pipeline = if is_async {
                        match compile(|| device.create_compute_pipeline_or_error(descriptor)) {
                            Ok(Ok(pipeline)) => pipeline,
                            Ok(Err(reason)) => {
                                error = pipeline_error(reason);
                                return Ok(());
                            },
                            Err(fault) => {
                                error = Some(fault);
                                return Ok(());
                            },
                        }
                    } else {
                        match compile(|| device.create_compute_pipeline(descriptor)) {
                            Ok(pipeline) => pipeline,
                            Err(fault) => {
                                device.handle_error(fault, None, "GPUDevice.createComputePipeline");
                                return Ok(());
                            },
                        }
                    };
                    objects.compute_pipelines.insert(id, pipeline);
                    Ok(())
                });
                answer(async_sender, error, Pipeline { id, label });
            },
            WebGPURequest::CreateRenderPipeline {
                device_id,
                render_pipeline_id: id,
                descriptor,
                async_sender,
            } => {
                let label = descriptor.label.as_deref().unwrap_or_default().to_owned();
                let mut error = None;
                let is_async = async_sender.is_some();
                self.on(device_id, |objects, device| {
                    let descriptor = objects.render_pipeline(descriptor)?.into();
                    let pipeline = if is_async {
                        match compile(|| device.create_render_pipeline_or_error(descriptor)) {
                            Ok(Ok(pipeline)) => pipeline,
                            Ok(Err(reason)) => {
                                error = pipeline_error(reason);
                                return Ok(());
                            },
                            Err(fault) => {
                                error = Some(fault);
                                return Ok(());
                            },
                        }
                    } else {
                        match compile(|| device.create_render_pipeline(descriptor)) {
                            Ok(pipeline) => pipeline,
                            Err(fault) => {
                                device.handle_error(fault, None, "GPUDevice.createRenderPipeline");
                                return Ok(());
                            },
                        }
                    };
                    objects.render_pipelines.insert(id, pipeline);
                    Ok(())
                });
                answer(async_sender, error, Pipeline { id, label });
            },
            WebGPURequest::CreatePipelineLayout { device_id, pipeline_layout_id, descriptor } => {
                self.on(device_id, |objects, device| {
                    let descriptor = objects.pipeline_layout(descriptor)?;
                    let layout = device.create_pipeline_layout(&descriptor);
                    objects.pipeline_layouts.insert(pipeline_layout_id, layout);
                    Ok(())
                });
            },
            WebGPURequest::CreateSampler { device_id, sampler_id, descriptor } => {
                self.on(device_id, |objects, device| {
                    objects.samplers.insert(sampler_id, device.create_sampler(&descriptor));
                    Ok(())
                });
            },
            WebGPURequest::CreateShaderModule {
                device_id,
                program_id,
                program,
                label,
                callback,
            } => {
                let mut info = None;
                self.on(device_id, |objects, device| {
                    let descriptor = ShaderModuleDescriptor {
                        label: label.map(Into::into),
                        runtime_checks: ShaderRuntimeChecks::checked(),
                    };
                    let source = ShaderModuleSource::Wgsl(Cow::Borrowed(&program));
                    let module = match compile(|| device.create_shader_module(&descriptor, source)) {
                        Ok(module) => module,
                        Err(fault) => {
                            info = Some(ShaderCompilationInfo {
                                message: fault.to_string(),
                                ..Default::default()
                            });
                            device.handle_error(fault, None, "GPUDevice.createShaderModule");
                            return Ok(());
                        },
                    };
                    info = ShaderCompilationInfo::first_of(module.compilation_info(), &program);
                    objects.shader_modules.insert(program_id, module);
                    Ok(())
                });
                let _ = callback.send(info);
            },
            WebGPURequest::ValidateTextureDescriptor { device_id, texture_id: _, descriptor } => {
                // https://gpuweb.github.io/gpuweb/#dom-gpucanvascontext-configure
                self.on(device_id, |_, device| {
                    if let Err(error) = device.validate_texture_descriptor(&descriptor) {
                        device.handle_error(error, None, "GPUCanvasContext.configure");
                    }
                    Ok(())
                });
            },
            WebGPURequest::CreateTexture { device_id, texture_id, descriptor } => {
                self.on(device_id, |objects, device| {
                    objects.textures.insert(texture_id, device.create_texture(&descriptor));
                    Ok(())
                });
            },
            WebGPURequest::CreateTextureView {
                texture_id,
                texture_view_id,
                device_id,
                descriptor,
            } => self.on(device_id, |objects, _| {
                let view = objects.textures.get(&texture_id)?.create_view(&descriptor);
                objects.texture_views.insert(texture_view_id, view);
                Ok(())
            }),
            WebGPURequest::BeginComputePass {
                command_encoder_id,
                compute_pass_id,
                label,
                timestamp_writes,
                device_id,
            } => self.on(device_id, |objects, _| {
                let timestamp_writes = objects.timestamp_writes(timestamp_writes)?;
                let pass = objects
                    .command_encoders
                    .get(&command_encoder_id)?
                    .begin_compute_pass(&ComputePassDescriptor { label, timestamp_writes });
                objects.compute_passes.insert(compute_pass_id, pass);
                Ok(())
            }),
            WebGPURequest::EndComputePass { compute_pass_id, device_id } => {
                self.on(device_id, |objects, _| {
                    objects.compute_passes.get_mut(&compute_pass_id)?.end();
                    Ok(())
                });
            },
            WebGPURequest::BeginRenderPass {
                command_encoder_id,
                render_pass_id,
                label,
                color_attachments,
                depth_stencil_attachment,
                timestamp_writes,
                occlusion_query_set,
                device_id,
            } => self.on(device_id, |objects, _| {
                let occlusion_query_set =
                    occlusion_query_set.map(|id| objects.query_sets.get(&id)).transpose()?;
                let descriptor = ResolvedRenderPassDescriptor {
                    label,
                    color_attachments: objects.color_attachments(color_attachments)?,
                    depth_stencil_attachment: objects
                        .depth_stencil_attachment(depth_stencil_attachment)?,
                    timestamp_writes: objects.timestamp_writes(timestamp_writes)?,
                    occlusion_query_set,
                    multiview_mask: None,
                };
                let encoder = objects.command_encoders.get(&command_encoder_id)?;
                let mut pass = encoder.begin_render_pass(descriptor);
                // This is the value at the start. wgpu wants it to be said.
                pass.set_blend_constant(Color::TRANSPARENT);
                objects.render_passes.insert(render_pass_id, pass);
                Ok(())
            }),
            WebGPURequest::EndRenderPass { render_pass_id, device_id } => {
                self.on(device_id, |objects, _| {
                    objects.render_passes.get_mut(&render_pass_id)?.end();
                    Ok(())
                });
            },
            WebGPURequest::CreateRenderBundleEncoder {
                device_id,
                render_bundle_encoder_id,
                desc,
            } => self.on(device_id, |objects, device| {
                let encoder = device.create_render_bundle_encoder(&desc);
                objects.render_bundle_encoders.insert(render_bundle_encoder_id, encoder);
                Ok(())
            }),
            WebGPURequest::PassCommands { pass, device_id, commands } => match pass {
                Pass::Render(id) => {
                    if !self.on_each(device_id, &commands, |objects, command| {
                        encoders::render_pass(objects, id, command)
                    }) {
                        self.objects.render_passes.remove(&id);
                    }
                },
                Pass::Compute(id) => {
                    if !self.on_each(device_id, &commands, |objects, command| {
                        encoders::compute_pass(objects, id, command)
                    }) {
                        self.objects.compute_passes.remove(&id);
                    }
                },
                Pass::Bundle(id) => {
                    if !self.on_each(device_id, &commands, |objects, command| {
                        encoders::render_bundle(objects, id, command)
                    }) {
                        self.objects.render_bundle_encoders.remove(&id);
                    }
                },
            },
            WebGPURequest::RenderBundleEncoderFinish {
                render_bundle_encoder_id,
                descriptor,
                render_bundle_id,
                device_id,
            } => self.on(device_id, |objects, _| {
                let encoder = objects.render_bundle_encoders.get_mut(&render_bundle_encoder_id)?;
                objects.render_bundles.insert(render_bundle_id, encoder.finish(&descriptor));
                Ok(())
            }),
            WebGPURequest::Submit { device_id, queue_id, command_buffers } => {
                self.on(device_id, |objects, _| {
                    let queue = objects.queues.get(&queue_id)?;
                    let buffers = command_buffers.iter().map(|id| objects.command_buffers.get(id));
                    queue.submit(&buffers.collect::<Result<Vec<_>, _>>()?);
                    Ok(())
                });
                self.poller.wake();
            },
            WebGPURequest::WriteBuffer { device_id, queue_id, buffer_id, buffer_offset, data } => {
                self.on(device_id, |objects, _| {
                    let buffer = objects.buffers.get(&buffer_id)?;
                    objects.queues.get(&queue_id)?.write_buffer(buffer, buffer_offset, &data);
                    Ok(())
                });
            },
            WebGPURequest::WriteTexture {
                device_id,
                queue_id,
                texture_cv,
                data_layout,
                size,
                data,
            } => self.on(device_id, |objects, _| {
                let destination = objects.texture_info(&texture_cv)?;
                let queue = objects.queues.get(&queue_id)?;
                queue.write_texture(destination, &data, &data_layout, &size);
                Ok(())
            }),
            WebGPURequest::CopyExternalImageToTexture {
                device_id,
                queue_id,
                usable_source,
                destination,
                dest_tex_descriptor,
                copy_size,
            } => self.on(device_id, |objects, device| {
                // https://www.w3.org/TR/webgpu/#dom-gpuqueue-copyexternalimagetotexture
                // The rest is checked when the texture is written.
                let wrong = if usable_source.is_none() {
                    Some("Source is not usable")
                } else if !dest_tex_descriptor.usage.contains(TextureUsages::RENDER_ATTACHMENT) {
                    Some("Texture usage must include RENDER_ATTACHMENT")
                } else if dest_tex_descriptor.dimension != TextureDimension::D2 {
                    Some("Texture dimension must be 2d")
                } else {
                    None
                };
                if let Some(wrong) = wrong {
                    let error = Error::Validation(wrong.to_owned());
                    device.handle_error(error, None, "GPUQueue.copyExternalImageToTexture");
                } else if let Some(source) = usable_source {
                    let destination = objects.texture_info(&destination)?;
                    let layout = rows_of(source.size().width);
                    let queue = objects.queues.get(&queue_id)?;
                    queue.write_texture(destination, source.data(), &layout, &copy_size);
                }
                Ok(())
            }),
            WebGPURequest::QueueOnSubmittedWorkDone { sender, queue_id } => {
                if let Ok(queue) = self.objects.queues.get(&queue_id) {
                    let token = self.poller.token();
                    queue.on_submitted_work_done(Box::new(move || {
                        let _token = token;
                        let _ = sender.send(());
                    }));
                    self.poller.wake();
                }
            },
            WebGPURequest::PushErrorScope { device_id, filter } => self.on(device_id, |_, device| {
                device.push_error_scope(filter.into());
                Ok(())
            }),
            WebGPURequest::DispatchError { device_id, error } => self.on(device_id, |_, device| {
                device.handle_error(error, None, "WebGPU");
                Ok(())
            }),
            WebGPURequest::PopErrorScope { device_id, callback } => {
                // Without an error on lost devices, see `on`.
                let mut result = Err(PopError::Lost);
                self.on(device_id, |_, device| {
                    result = match device.pop_error_scope() {
                        Ok(error) => Ok(error.map(from_wgpu)),
                        Err(_) => Err(PopError::Empty),
                    };
                    Ok(())
                });
                let _ = callback.send(result);
            },
            WebGPURequest::ComputeGetBindGroupLayout { device_id, pipeline_id, index, id } => {
                self.on(device_id, |objects, _| {
                    let pipeline = objects.compute_pipelines.get(&pipeline_id)?;
                    objects.bind_group_layouts.insert(id, pipeline.get_bind_group_layout(index));
                    Ok(())
                });
            },
            WebGPURequest::RenderGetBindGroupLayout { device_id, pipeline_id, index, id } => {
                self.on(device_id, |objects, _| {
                    let pipeline = objects.render_pipelines.get(&pipeline_id)?;
                    objects.bind_group_layouts.insert(id, pipeline.get_bind_group_layout(index));
                    Ok(())
                });
            },
            WebGPURequest::CreateQuerySet { device_id, query_set_id, descriptor } => {
                self.on(device_id, |objects, device| {
                    objects.query_sets.insert(query_set_id, device.create_query_set(&descriptor));
                    Ok(())
                });
            },
            WebGPURequest::CreatePlanarTexture {
                device_id,
                size,
                format,
                texture_id,
                texture_view_id,
            } => self.on(device_id, |objects, device| {
                let texture = device.create_texture(&TextureDescriptor {
                    label: None,
                    size: Extent3d {
                        width: size.width,
                        height: size.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format: match format {
                        SnapshotPixelFormat::RGBA => TextureFormat::Rgba8Unorm,
                        SnapshotPixelFormat::BGRA => TextureFormat::Bgra8Unorm,
                    },
                    usage: TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING,
                    view_formats: Vec::new(),
                    texture_binding_view_dimension: None,
                });
                let view = texture.create_view(&TextureViewDescriptor::default());
                objects.textures.insert(texture_id, texture);
                objects.texture_views.insert(texture_view_id, view);
                Ok(())
            }),
            WebGPURequest::UpdatePlanarTexture { device_id, queue_id, texture_id, snapshot } => {
                self.on(device_id, |objects, _| {
                    let destination = objects.texture_info(&TexelCopyTextureInfo {
                        texture: texture_id,
                        mip_level: 0,
                        origin: Origin3d::ZERO,
                        aspect: TextureAspect::All,
                    })?;
                    let size = Extent3d {
                        width: snapshot.size().width,
                        height: snapshot.size().height,
                        depth_or_array_layers: 1,
                    };
                    let layout = rows_of(size.width);
                    let queue = objects.queues.get(&queue_id)?;
                    queue.write_texture(destination, snapshot.data(), &layout, &size);
                    Ok(())
                });
            },
            WebGPURequest::ImportExternalTexture {
                device_id,
                external_texture_id,
                size,
                label,
                plane0,
            } => self.on(device_id, |objects, device| {
                let descriptor = external_texture(label, size.width, size.height);
                let texture = if let Some(plane) = plane0 {
                    let planes = [objects.texture_views.get(&plane)?];
                    device.create_external_texture(&descriptor, &planes)
                } else {
                    let error = Error::Validation("Usability is not good".to_owned());
                    device.handle_error(error, None, "GPUDevice.importExternalTexture");
                    ExternalTexture::invalid(device.clone(), &descriptor)
                };
                objects.external_textures.insert(external_texture_id, texture);
                Ok(())
            }),
            WebGPURequest::DestroyBuffer(id) => {
                if let Ok(buffer) = self.objects.buffers.get(&id) {
                    buffer.destroy();
                    self.poller.wake();
                }
            },
            WebGPURequest::DestroyTexture(id) => {
                if let Ok(texture) = self.objects.textures.get(&id) {
                    texture.destroy();
                    self.poller.wake();
                }
            },
            WebGPURequest::DestroyExternalTexture(id) => {
                if let Ok(texture) = self.objects.external_textures.get(&id) {
                    texture.destroy();
                }
            },
            WebGPURequest::DestroyQuerySet(id) => {
                if let Ok(query_set) = self.objects.query_sets.get(&id) {
                    query_set.destroy();
                }
            },
            WebGPURequest::DestroyDevice(id) => {
                if let Some(there) = self.devices.get(&id) {
                    there.device.destroy();
                    // The poller tells the page.
                    self.poller.wake();
                }
            },
            WebGPURequest::DropDevice(device_id) => {
                let Some(there) = self.devices.remove(&device_id) else {
                    return;
                };
                self.objects.queues.remove(&there.queue_id);
                let pipeline_id = there.pipeline_id;
                let _ = self.script_sender.send(WebGPUMsg::FreeDevice { device_id, pipeline_id });
            },
            WebGPURequest::DropAdapter(id) => _ = self.adapters.remove(&id),
            WebGPURequest::DropBuffer(id) => {
                self.objects.buffers.remove(&id);
                self.seen.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
                self.poller.wake();
            },
            WebGPURequest::DropTexture(id) => {
                self.objects.textures.remove(&id);
                self.poller.wake();
            },
            WebGPURequest::DropTextureView(id) => _ = self.objects.texture_views.remove(&id),
            WebGPURequest::DropPlanarTexture(id, view) => {
                self.objects.texture_views.remove(&view);
                self.objects.textures.remove(&id);
                self.poller.wake();
            },
            WebGPURequest::DropPipelineLayout(id) => _ = self.objects.pipeline_layouts.remove(&id),
            WebGPURequest::DropComputePipeline(id) => {
                self.objects.compute_pipelines.remove(&id);
            },
            WebGPURequest::DropRenderPipeline(id) => _ = self.objects.render_pipelines.remove(&id),
            WebGPURequest::DropBindGroup(id) => _ = self.objects.bind_groups.remove(&id),
            WebGPURequest::DropBindGroupLayout(id) => {
                self.objects.bind_group_layouts.remove(&id);
            },
            WebGPURequest::DropCommandEncoder(id) => _ = self.objects.command_encoders.remove(&id),
            WebGPURequest::DropCommandBuffer(id) => _ = self.objects.command_buffers.remove(&id),
            WebGPURequest::DropSampler(id) => _ = self.objects.samplers.remove(&id),
            WebGPURequest::DropShaderModule(id) => _ = self.objects.shader_modules.remove(&id),
            WebGPURequest::DropRenderBundle(id) => _ = self.objects.render_bundles.remove(&id),
            WebGPURequest::DropRenderBundleEncoder(id) => {
                self.objects.render_bundle_encoders.remove(&id);
            },
            WebGPURequest::DropQuerySet(id) => _ = self.objects.query_sets.remove(&id),
            WebGPURequest::DropComputePass(id) => _ = self.objects.compute_passes.remove(&id),
            WebGPURequest::DropRenderPass(id) => _ = self.objects.render_passes.remove(&id),
            WebGPURequest::DropExternalTexture(id) => {
                self.objects.external_textures.remove(&id);
            },
        }
    }

    fn tell(&self, news: News) {
        let _ = self.news.send(news);
    }

    fn request_adapter(
        &mut self,
        options: webgpu_traits::RequestAdapterOptions,
        id: webgpu_traits::id::AdapterId,
    ) -> Result<Adapter, String> {
        let options = RequestAdapterOptions {
            power_preference: options.power_preference,
            force_fallback_adapter: options.force_fallback_adapter,
            compatible_surface: None,
            // See `offered_limits`.
            apply_limit_buckets: false,
        };
        let adapter = self
            .instance
            .request_adapter(&options, Backends::all())
            .map_err(|error| error.to_string())?;
        let adapter_info = AdapterInfo {
            // Names, versions and numbers are good for recognizing people, and not for drawing.
            name: String::new(),
            device: 0,
            device_pci_bus_id: String::new(),
            driver: String::new(),
            driver_info: String::new(),
            ..adapter.get_info()
        };
        let response = Adapter {
            adapter_info,
            adapter_id: WebGPUAdapter(id),
            features: offered(adapter.features()),
            limits: offered_limits(&adapter.limits()),
            channel: self.sender.clone(),
        };
        self.adapters.insert(id, adapter);
        Ok(response)
    }

    fn request_device(
        &mut self,
        adapter: WebGPUAdapter,
        descriptor: DeviceDescriptor<Option<String>>,
        (device_id, queue_id, pipeline_id): (DeviceId, QueueId, PipelineId),
    ) -> WebGPUDeviceResponse {
        use webgpu_traits::RequestDeviceError;

        let device_name = WebGPUDevice(device_id);
        let fail = |error| (device_name, WebGPUQueue(queue_id), Err(error));
        let Some(adapter) = self.adapters.get(&adapter.0) else {
            return fail(RequestDeviceError::Other("There is no such adapter".to_owned()));
        };
        let wanted = descriptor.required_features;
        if offered(wanted) != wanted {
            return fail(RequestDeviceError::UnsupportedFeature(wanted - offered(wanted)));
        }
        // Those that are not in the standard, and that pages do not know about.
        let mut required_limits = descriptor.required_limits.clone();
        required_limits.zero_native_only();
        if !required_limits.check_limits(&offered_limits(&adapter.limits())) {
            let text = "They are better than those of the adapter".to_owned();
            return fail(RequestDeviceError::LimitsExceeded(text));
        }
        // For videos and `setImmediates`. wgpu has them as features, in the standard they are always
        // there.
        let own = adapter.features() & (Features::EXTERNAL_TEXTURE | Features::IMMEDIATES);
        let request = DeviceDescriptor {
            label: descriptor.label.as_deref().map(Cow::from),
            required_features: wanted | own,
            required_limits,
            experimental_features: ExperimentalFeatures::disabled(),
            memory_hints: MemoryHints::MemoryUsage,
            trace: Trace::Off,
            default_queue: QueueDescriptor { label: None },
        };
        let (device, queue) = match adapter.request_device(&request) {
            Ok(made) => made,
            Err(error) => return fail(error.into()),
        };

        let script = self.script_sender.clone();
        device.on_uncaptured_error(Arc::new(move |error| {
            let _ = script.send(WebGPUMsg::UncapturedError {
                device: device_name,
                pipeline_id,
                error: from_wgpu(error),
            });
        }));
        let is_lost = Arc::new(AtomicBool::new(false));
        let script = self.script_sender.clone();
        let lost = is_lost.clone();
        device.set_device_lost_closure(Box::new(move |reason, msg| {
            lost.store(true, Ordering::Release);
            let reason = match reason {
                wgpu_types::DeviceLostReason::Unknown => DeviceLostReason::Unknown,
                wgpu_types::DeviceLostReason::Destroyed => DeviceLostReason::Destroyed,
            };
            let device = device_name;
            let _ = script.send(WebGPUMsg::DeviceLost { device, pipeline_id, reason, msg });
        }));
        let descriptor = DeviceDescriptor {
            required_limits: device.limits().clone(),
            required_features: offered(*device.features()),
            ..descriptor
        };
        self.poller.add(&device);
        self.objects.queues.insert(queue_id, queue.clone());
        let there = DeviceAndQueue { device, queue, queue_id, pipeline_id, is_lost };
        self.devices.insert(device_id, there);
        (device_name, WebGPUQueue(queue_id), Ok(descriptor))
    }

    fn map(
        &mut self,
        callback: GenericCallback<Result<Mapping, BufferAccessError>>,
        (device, id): (DeviceId, BufferId),
        mode: HostMap,
        offset: u64,
        size: Option<u64>,
    ) {
        let seen = self.seen.clone();
        let token = self.poller.token();
        self.on(device, |objects, _| {
            let buffer = objects.buffers.get(&id)?;
            let there = buffer.clone();
            let respond = move |result: BufferAccessResult| {
                let _token = token;
                let response = result.and_then(|_| {
                    let length = there.size() as usize;
                    let before = seen.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
                    let mut data = before
                        .filter(|data| data.len() == length)
                        .unwrap_or_else(|| GenericSharedMemory::from_byte(0, length));
                    let range = offset..size.map_or(there.size(), |size| offset + size);
                    if mode == HostMap::Read {
                        let mapping = there.get_mapped_range(offset, size)?;
                        // SAFETY: the page looks at it once it has the answer.
                        let data = unsafe { data.deref_mut() };
                        let data = &mut data[range.start as usize..range.end as usize];
                        data.copy_from_slice(&mapping.read_slice()[..data.len()]);
                    }
                    Ok(Mapping { data, mode, range })
                });
                let _ = callback.send(response);
            };
            let mode = match mode {
                HostMap::Read => MapMode::Read,
                HostMap::Write => MapMode::Write,
            };
            buffer.map_async(mode, offset, size, Some(Box::new(respond)));
            Ok(())
        });
        self.poller.wake();
    }

    fn unmap(&mut self, id: BufferId, update: BufferUpdate) {
        let Ok(buffer) = self.objects.buffers.get(&id) else {
            return;
        };
        let data = match update {
            BufferUpdate::Read(data) => data,
            BufferUpdate::Write(data, range) => {
                let new = data.get(range.start as usize..range.end as usize);
                if let Some(new) = new
                    && let Ok(mapping) =
                        buffer.get_mapped_range(range.start, Some(new.len() as u64))
                    && mapping.mode() == MapMode::Write
                    && mapping.len() == new.len() as u64
                {
                    mapping.write_slice().copy_from_slice(new);
                }
                data
            },
        };
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).insert(id, data);
        // For the page, this always works.
        buffer.unmap();
        self.poller.wake();
    }
}

fn rows_of(width: u32) -> TexelCopyBufferLayout {
    TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(width.saturating_mul(4)),
        rows_per_image: None,
    }
}

fn external_texture<'a>(
    label: String,
    width: u32,
    height: u32,
) -> ExternalTextureDescriptor<Option<Cow<'a, str>>> {
    let as_it_is = [1., 0., 0., 1., 0., 0.];
    ExternalTextureDescriptor {
        label: Some(label.into()),
        width,
        height,
        format: ExternalTextureFormat::Rgba,
        yuv_conversion_matrix: [0.; 16],
        gamut_conversion_matrix: [1., 0., 0., 0., 1., 0., 0., 0., 1.],
        src_transfer_function: ExternalTextureTransferFunction::default(),
        dst_transfer_function: ExternalTextureTransferFunction::default(),
        sample_transform: as_it_is,
        load_transform: as_it_is,
    }
}

fn from_wgpu(error: wgpu_types::error::Error) -> Error {
    let text = error.to_string();
    match error {
        wgpu_types::error::Error::OutOfMemory { .. } => Error::OutOfMemory(text),
        wgpu_types::error::Error::Validation { .. } => Error::Validation(text),
        wgpu_types::error::Error::Internal { .. } => Error::Internal(text),
    }
}

/// Shaders are what pages write, and naga, which reads and translates them, still has faults that
/// some of them find (<https://github.com/gfx-rs/wgpu/issues/7381>). Such a shader is refused, and
/// the process goes on.
fn compile<T>(work: impl FnOnce() -> T) -> Result<T, Error> {
    catch_unwind(AssertUnwindSafe(work))
        .map_err(|_| Error::Internal("The compiler has failed at this shader".to_owned()))
}

/// None if the device is lost. The page gets its pipeline then, as the standard wants it.
fn pipeline_error(error: CreatePipelineError) -> Option<Error> {
    Error::from_wgpu_error(error)
}

/// Only for pipelines that the page waits for.
fn answer<T>(
    sender: Option<GenericCallback<Result<Pipeline<T>, Error>>>,
    error: Option<Error>,
    pipeline: Pipeline<T>,
) where
    T: Debug + DeserializeOwned + Send + Serialize,
{
    if let Some(sender) = sender {
        let _ = sender.send(error.map_or(Ok(pipeline), Err));
    }
}
