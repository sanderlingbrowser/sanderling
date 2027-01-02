/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the names that script gives to objects of WebGPU. wgpu had such names itself up to
//! version 30. Each is used once, so nobody has to say when one is free again, and a name that the
//! other side does not know is an error of the page and not one of ours.

use serde::{Deserialize, Serialize};

macro_rules! ids {
    ($($name:ident)*) => {
        $(
            #[derive(
                Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
            )]
            pub struct $name(pub u64);
        )*
    };
}

ids! {
    AdapterId
    BindGroupId
    BindGroupLayoutId
    BufferId
    CommandBufferId
    CommandEncoderId
    ComputePassEncoderId
    ComputePipelineId
    DeviceId
    ExternalTextureId
    PipelineLayoutId
    QuerySetId
    QueueId
    RenderBundleEncoderId
    RenderBundleId
    RenderPassEncoderId
    RenderPipelineId
    SamplerId
    ShaderModuleId
    TextureId
    TextureViewId
}
