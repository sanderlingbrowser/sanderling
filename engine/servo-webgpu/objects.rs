/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: which objects of wgpu the names of a page stand for. Pages choose the names, so any
//! of them can be wrong.

use std::borrow::Cow;
use std::hash::Hash;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use webgpu_traits::id::*;
use webgpu_traits::{
    BindGroupDescriptor, ComputePipelineDescriptor, Error, FragmentState, PassTimestampWrites,
    PipelineLayoutDescriptor, ProgrammableStageDescriptor, RenderPassColorAttachment,
    RenderPassDepthStencilAttachment, RenderPipelineDescriptor, TexelCopyBufferInfo,
    TexelCopyTextureInfo, VertexState,
};
use wgpu_core::command::{
    self, CommandBuffer, CommandEncoder, ComputePass, RenderBundle, RenderBundleEncoder, RenderPass,
};
use wgpu_core::device::queue::Queue;
use wgpu_core::pipeline::{self, ComputePipeline, RenderPipeline, ShaderModule};
use wgpu_core::resource::{Buffer, ExternalTexture, QuerySet, Sampler, Texture, TextureView};
use wgpu_core::binding_model::{self, BindGroup, BindGroupLayout, PipelineLayout};

/// The page used a name of this kind that stands for nothing.
pub(crate) struct Unknown(pub &'static str);

impl From<Unknown> for Error {
    fn from(Unknown(kind): Unknown) -> Self {
        Self::Validation(format!("There is no such {kind}"))
    }
}

pub(crate) struct Table<K, V>(&'static str, FxHashMap<K, V>);

impl<K: Eq + Hash, V> Table<K, V> {
    fn new(kind: &'static str) -> Self {
        Self(kind, FxHashMap::default())
    }

    pub(crate) fn insert(&mut self, id: K, value: V) {
        self.1.insert(id, value);
    }

    pub(crate) fn remove(&mut self, id: &K) -> Option<V> {
        self.1.remove(id)
    }

    pub(crate) fn get_mut(&mut self, id: &K) -> Result<&mut V, Unknown> {
        self.1.get_mut(id).ok_or(Unknown(self.0))
    }
}

impl<K: Eq + Hash, V: Clone> Table<K, V> {
    pub(crate) fn get(&self, id: &K) -> Result<V, Unknown> {
        self.1.get(id).cloned().ok_or(Unknown(self.0))
    }

    fn get_if(&self, id: Option<&K>) -> Result<Option<V>, Unknown> {
        id.map(|id| self.get(id)).transpose()
    }
}

pub(crate) struct Objects {
    pub bind_groups: Table<BindGroupId, Arc<BindGroup>>,
    pub bind_group_layouts: Table<BindGroupLayoutId, Arc<BindGroupLayout>>,
    pub buffers: Table<BufferId, Arc<Buffer>>,
    pub command_buffers: Table<CommandBufferId, Arc<CommandBuffer>>,
    pub command_encoders: Table<CommandEncoderId, Arc<CommandEncoder>>,
    pub compute_passes: Table<ComputePassEncoderId, ComputePass>,
    pub compute_pipelines: Table<ComputePipelineId, Arc<ComputePipeline>>,
    pub external_textures: Table<ExternalTextureId, Arc<ExternalTexture>>,
    pub pipeline_layouts: Table<PipelineLayoutId, Arc<PipelineLayout>>,
    pub query_sets: Table<QuerySetId, Arc<QuerySet>>,
    pub queues: Table<QueueId, Arc<Queue>>,
    pub render_bundles: Table<RenderBundleId, Arc<RenderBundle>>,
    pub render_bundle_encoders: Table<RenderBundleEncoderId, Box<RenderBundleEncoder>>,
    pub render_passes: Table<RenderPassEncoderId, RenderPass>,
    pub render_pipelines: Table<RenderPipelineId, Arc<RenderPipeline>>,
    pub samplers: Table<SamplerId, Arc<Sampler>>,
    pub shader_modules: Table<ShaderModuleId, Arc<ShaderModule>>,
    pub textures: Table<TextureId, Arc<Texture>>,
    pub texture_views: Table<TextureViewId, Arc<TextureView>>,
}

impl Default for Objects {
    fn default() -> Self {
        Self {
            bind_groups: Table::new("bind group"),
            bind_group_layouts: Table::new("bind group layout"),
            buffers: Table::new("buffer"),
            command_buffers: Table::new("command buffer"),
            command_encoders: Table::new("command encoder"),
            compute_passes: Table::new("compute pass"),
            compute_pipelines: Table::new("compute pipeline"),
            external_textures: Table::new("external texture"),
            pipeline_layouts: Table::new("pipeline layout"),
            query_sets: Table::new("query set"),
            queues: Table::new("queue"),
            render_bundles: Table::new("render bundle"),
            render_bundle_encoders: Table::new("render bundle encoder"),
            render_passes: Table::new("render pass"),
            render_pipelines: Table::new("render pipeline"),
            samplers: Table::new("sampler"),
            shader_modules: Table::new("shader module"),
            textures: Table::new("texture"),
            texture_views: Table::new("texture view"),
        }
    }
}

impl Objects {
    pub(crate) fn buffer_info(
        &self,
        info: &TexelCopyBufferInfo,
    ) -> Result<wgpu_types::TexelCopyBufferInfo<Arc<Buffer>>, Unknown> {
        Ok(wgpu_types::TexelCopyBufferInfo {
            buffer: self.buffers.get(&info.buffer)?,
            layout: info.layout,
        })
    }

    pub(crate) fn texture_info(
        &self,
        info: &TexelCopyTextureInfo,
    ) -> Result<wgpu_types::TexelCopyTextureInfo<Arc<Texture>>, Unknown> {
        Ok(wgpu_types::TexelCopyTextureInfo {
            texture: self.textures.get(&info.texture)?,
            mip_level: info.mip_level,
            origin: info.origin,
            aspect: info.aspect,
        })
    }

    pub(crate) fn bind_group<'a>(
        &self,
        descriptor: BindGroupDescriptor<'a>,
    ) -> Result<binding_model::BindGroupDescriptor<'a>, Unknown> {
        use binding_model::{BindGroupEntry, BindingResource, BufferBinding};

        let buffer = |binding: &BufferBinding<BufferId>| {
            Ok(BufferBinding {
                buffer: self.buffers.get(&binding.buffer)?,
                offset: binding.offset,
                size: binding.size,
            })
        };
        let entry = |entry: &webgpu_traits::BindGroupEntry| {
            let resource = match &entry.resource {
                BindingResource::Buffer(binding) => BindingResource::Buffer(buffer(binding)?),
                BindingResource::Sampler(id) => BindingResource::Sampler(self.samplers.get(id)?),
                BindingResource::TextureView(id) => {
                    BindingResource::TextureView(self.texture_views.get(id)?)
                },
                BindingResource::ExternalTexture(id) => {
                    BindingResource::ExternalTexture(self.external_textures.get(id)?)
                },
                // Pages have no way to say any of these.
                BindingResource::BufferArray(_) |
                BindingResource::SamplerArray(_) |
                BindingResource::TextureViewArray(_) |
                BindingResource::AccelerationStructure(_) |
                BindingResource::AccelerationStructureArray(_) => {
                    return Err(Unknown("binding resource"));
                },
            };
            Ok(BindGroupEntry { binding: entry.binding, resource })
        };
        Ok(binding_model::BindGroupDescriptor {
            label: descriptor.label,
            layout: self.bind_group_layouts.get(&descriptor.layout)?,
            entries: descriptor.entries.iter().map(entry).collect::<Result<_, _>>()?,
        })
    }

    pub(crate) fn pipeline_layout<'a>(
        &self,
        descriptor: PipelineLayoutDescriptor<'a>,
    ) -> Result<binding_model::PipelineLayoutDescriptor<'a>, Unknown> {
        let layouts = descriptor
            .bind_group_layouts
            .iter()
            .map(|id| self.bind_group_layouts.get_if(id.as_ref()));
        Ok(binding_model::PipelineLayoutDescriptor {
            label: descriptor.label,
            bind_group_layouts: layouts.collect::<Result<_, _>>()?,
            immediate_size: descriptor.immediate_size,
        })
    }

    fn stage<'a>(
        &self,
        stage: ProgrammableStageDescriptor<'a>,
    ) -> Result<pipeline::ProgrammableStageDescriptor<'a>, Unknown> {
        Ok(pipeline::ProgrammableStageDescriptor {
            module: self.shader_modules.get(&stage.module)?,
            entry_point: stage.entry_point,
            constants: stage.constants,
            // Without it, a page could read what others have left in the memory of the card.
            zero_initialize_workgroup_memory: true,
        })
    }

    pub(crate) fn compute_pipeline<'a>(
        &self,
        descriptor: ComputePipelineDescriptor<'a>,
    ) -> Result<pipeline::ComputePipelineDescriptor<'a>, Unknown> {
        Ok(pipeline::ComputePipelineDescriptor {
            label: descriptor.label,
            layout: self.pipeline_layouts.get_if(descriptor.layout.as_ref())?,
            stage: self.stage(descriptor.stage)?,
            cache: None,
        })
    }

    pub(crate) fn render_pipeline<'a>(
        &self,
        descriptor: RenderPipelineDescriptor<'a>,
    ) -> Result<pipeline::RenderPipelineDescriptor<'a>, Unknown> {
        let VertexState { stage, buffers } = descriptor.vertex;
        let fragment = descriptor.fragment.map(|FragmentState { stage, targets }| {
            Ok(pipeline::FragmentState { stage: self.stage(stage)?, targets })
        });
        Ok(pipeline::RenderPipelineDescriptor {
            label: descriptor.label,
            layout: self.pipeline_layouts.get_if(descriptor.layout.as_ref())?,
            vertex: pipeline::VertexState { stage: self.stage(stage)?, buffers },
            primitive: descriptor.primitive,
            depth_stencil: descriptor.depth_stencil,
            multisample: descriptor.multisample,
            fragment: fragment.transpose()?,
            multiview_mask: None,
            cache: None,
        })
    }

    pub(crate) fn timestamp_writes(
        &self,
        writes: Option<PassTimestampWrites>,
    ) -> Result<Option<command::PassTimestampWrites>, Unknown> {
        let resolve = |writes: PassTimestampWrites| {
            Ok(command::PassTimestampWrites {
                query_set: self.query_sets.get(&writes.query_set)?,
                beginning_of_pass_write_index: writes.beginning_of_pass_write_index,
                end_of_pass_write_index: writes.end_of_pass_write_index,
            })
        };
        writes.map(resolve).transpose()
    }

    pub(crate) fn color_attachments<'a>(
        &self,
        attachments: Vec<Option<RenderPassColorAttachment>>,
    ) -> Result<Cow<'a, [Option<command::RenderPassColorAttachment>]>, Unknown> {
        let resolve = |attachment: RenderPassColorAttachment| {
            Ok(command::RenderPassColorAttachment {
                view: self.texture_views.get(&attachment.view)?,
                depth_slice: attachment.depth_slice,
                resolve_target: self.texture_views.get_if(attachment.resolve_target.as_ref())?,
                load_op: attachment.load_op,
                store_op: attachment.store_op,
            })
        };
        attachments
            .into_iter()
            .map(|attachment| attachment.map(resolve).transpose())
            .collect()
    }

    pub(crate) fn depth_stencil_attachment(
        &self,
        attachment: Option<RenderPassDepthStencilAttachment>,
    ) -> Result<Option<command::RenderPassDepthStencilAttachment<Arc<TextureView>>>, Unknown> {
        let resolve = |attachment: RenderPassDepthStencilAttachment| {
            Ok(command::RenderPassDepthStencilAttachment {
                view: self.texture_views.get(&attachment.view)?,
                depth: attachment.depth,
                stencil: attachment.stencil,
            })
        };
        attachment.map(resolve).transpose()
    }
}
