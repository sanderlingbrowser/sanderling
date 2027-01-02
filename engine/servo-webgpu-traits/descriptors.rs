/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what wgpu wants to know about new objects, with our names for others.

use serde::{Deserialize, Serialize};
use wgpu_core::{Label, binding_model, command, pipeline};
use wgpu_types::PowerPreference;

use crate::id::*;

pub type BindGroupDescriptor<'a> = binding_model::BindGroupDescriptor<
    'a,
    BindGroupLayoutId,
    BufferId,
    SamplerId,
    TextureViewId,
    u64,
    ExternalTextureId,
>;
pub type BindGroupEntry<'a> =
    binding_model::BindGroupEntry<'a, BufferId, SamplerId, TextureViewId, u64, ExternalTextureId>;
pub type BindingResource<'a> =
    binding_model::BindingResource<'a, BufferId, SamplerId, TextureViewId, u64, ExternalTextureId>;
pub type BufferBinding = binding_model::BufferBinding<BufferId>;
pub type BindGroupLayoutDescriptor<'a> =
    binding_model::BindGroupLayoutDescriptor<'a, wgpu_types::BindGroupLayoutEntry>;
pub type PipelineLayoutDescriptor<'a> =
    binding_model::PipelineLayoutDescriptor<'a, BindGroupLayoutId>;

pub type PassTimestampWrites = command::PassTimestampWrites<QuerySetId>;
pub type RenderPassColorAttachment = command::RenderPassColorAttachment<TextureViewId>;
pub type RenderPassDepthStencilAttachment =
    command::RenderPassDepthStencilAttachment<TextureViewId>;
pub type TexelCopyBufferInfo = wgpu_types::TexelCopyBufferInfo<BufferId>;
pub type TexelCopyTextureInfo = wgpu_types::TexelCopyTextureInfo<TextureId>;
pub type RenderBundleDescriptor<'a> = wgpu_types::RenderBundleDescriptor<Label<'a>>;

pub type ProgrammableStageDescriptor<'a> = pipeline::ProgrammableStageDescriptor<'a, ShaderModuleId>;
pub type VertexState<'a> = pipeline::VertexState<'a, ShaderModuleId>;
pub type FragmentState<'a> = pipeline::FragmentState<'a, ShaderModuleId>;
pub type ComputePipelineDescriptor<'a> =
    pipeline::ComputePipelineDescriptor<'a, PipelineLayoutId, ShaderModuleId, u64>;
pub type RenderPipelineDescriptor<'a> =
    pipeline::RenderPipelineDescriptor<'a, PipelineLayoutId, ShaderModuleId, u64>;

/// What a page wants to do with a buffer that it maps.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum HostMap {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct RequestAdapterOptions {
    pub power_preference: PowerPreference,
    pub force_fallback_adapter: bool,
}
