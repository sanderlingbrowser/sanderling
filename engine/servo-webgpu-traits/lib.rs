/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

mod descriptors;
pub mod encoders;
pub mod error;
pub mod id;
pub mod ids;
pub mod messages;

use std::ops::Range;

use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericSharedMemory;
use webrender_api::euclid::default::Size2D;
use webrender_api::ImageFormat;
pub use wgpu_core::Label;
pub use wgpu_core::command::{LoadOp, PassChannel, RenderBundleEncoderDescriptor, StoreOp};
pub use wgpu_core::naga::front::wgsl::ImplementedLanguageExtension;
pub use wgpu_core::pipeline::VertexBufferLayout;
pub use wgpu_core::resource::{
    BufferAccessError, BufferDescriptor, QuerySetDescriptor, SamplerDescriptor, TextureDescriptor,
    TextureViewDescriptor,
};
use wgpu_types::{COPY_BYTES_PER_ROW_ALIGNMENT, CompilationInfo};
pub use wgpu_types::{
    AdapterInfo, AddressMode, AstcBlock, AstcChannel, BindGroupLayoutEntry, BindingType,
    BlendComponent, BlendFactor, BlendOperation, BlendState, BufferAddress, BufferBindingType,
    BufferSize, BufferUsages, BufferUsagesBits, COPY_BUFFER_ALIGNMENT, Color, ColorTargetState, ColorWrites,
    CommandBufferDescriptor, CommandEncoderDescriptor, CompareFunction, ComponentSwizzle, DepthBiasState,
    DepthStencilState, DeviceDescriptor, DeviceType, ExperimentalFeatures, Extent3d, Face,
    Features, FilterMode, FrontFace, ImageSubresourceRange, IndexFormat, Limits, MAP_ALIGNMENT,
    MemoryHints, MipmapFilterMode, MultisampleState, Origin2d, Origin3d, PowerPreference,
    PredefinedColorSpace, PrimitiveState, PrimitiveTopology, QueryType, QueueDescriptor, RenderBundleDepthStencil,
    SamplerBindingType, ShaderStages, ShaderStagesBits, StencilFaceState, StencilOperation, StencilState,
    StorageTextureAccess, TexelCopyBufferLayout, TextureAspect, TextureComponentSwizzle, TextureDimension, TextureFormat,
    TextureSampleType, TextureUsages, TextureViewDimension, Trace, VertexAttribute, VertexFormat,
    VertexStepMode,
};

pub use crate::descriptors::*;
pub use crate::encoders::*;
pub use crate::error::*;
pub use crate::ids::*;
pub use crate::messages::*;

pub type WebGPUAdapterResponse = Option<Result<Adapter, String>>;
pub type WebGPUComputePipelineResponse = Result<Pipeline<id::ComputePipelineId>, Error>;
pub type WebGPUPoppedErrorScopeResponse = Result<Option<Error>, PopError>;
pub type WebGPURenderPipelineResponse = Result<Pipeline<id::RenderPipelineId>, Error>;

#[derive(Clone, Debug, Deserialize, Serialize, MallocSizeOf)]
pub struct WebGPU(pub Requests);

#[derive(Debug, Deserialize, Serialize)]
pub struct Adapter {
    pub adapter_info: AdapterInfo,
    pub adapter_id: WebGPUAdapter,
    pub features: Features,
    pub limits: Limits,
    pub channel: WebGPU,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct ContextConfiguration {
    pub device_id: id::DeviceId,
    pub queue_id: id::QueueId,
    pub format: ImageFormat,
    pub is_opaque: bool,
    pub size: Size2D<u32>,
}

impl ContextConfiguration {
    pub fn stride(&self) -> u32 {
        (self.size.width * self.format.bytes_per_pixel() as u32)
            .next_multiple_of(COPY_BYTES_PER_ROW_ALIGNMENT)
    }

    pub fn buffer_size(&self) -> u64 {
        self.stride() as u64 * self.size.height as u64
    }
}

/// <https://gpuweb.github.io/gpuweb/#enumdef-gpudevicelostreason>
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub enum DeviceLostReason {
    Unknown,
    Destroyed,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ShaderCompilationInfo {
    pub line_number: u64,
    pub line_pos: u64,
    pub offset: u64,
    pub length: u64,
    pub message: String,
}

impl ShaderCompilationInfo {
    /// The first thing that is wrong with a shader, if anything is.
    pub fn first_of(info: &CompilationInfo, source: &str) -> Option<Self> {
        let message = info.messages.first()?;
        let text = message.message.clone();
        let Some(location) = message.location.map(|location| location.to_utf16(source)) else {
            return Some(Self { message: text, ..Default::default() });
        };
        Some(Self {
            line_number: location.line_number.into(),
            line_pos: location.line_position.into(),
            offset: location.offset.into(),
            length: location.length.into(),
            message: text,
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Pipeline<T: std::fmt::Debug + Serialize> {
    pub id: T,
    pub label: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Mapping {
    pub data: GenericSharedMemory,
    pub mode: HostMap,
    pub range: Range<u64>,
}

pub type WebGPUDeviceResponse = (
    WebGPUDevice,
    WebGPUQueue,
    Result<DeviceDescriptor<Option<String>>, RequestDeviceError>,
);

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum RequestDeviceError {
    LimitsExceeded(String),
    UnsupportedFeature(Features),
    Other(String),
}

impl From<wgpu_core::instance::RequestDeviceError> for RequestDeviceError {
    fn from(value: wgpu_core::instance::RequestDeviceError) -> Self {
        match value {
            wgpu_core::instance::RequestDeviceError::LimitsExceeded(failed_limit) => {
                RequestDeviceError::LimitsExceeded(failed_limit.to_string())
            },
            wgpu_core::instance::RequestDeviceError::UnsupportedFeature(features) => {
                RequestDeviceError::UnsupportedFeature(features)
            },
            e => RequestDeviceError::Other(e.to_string()),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub enum BufferUpdate {
    Read(GenericSharedMemory),
    Write(GenericSharedMemory, Range<u64>),
}
