/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Commands that pages put into encoders. Rewritten for Sanderling and wgpu 31, which reports errors
//! in them itself.

use std::num::NonZeroU64;

use log::warn;
use webgpu_traits::id::{
    CommandEncoderId, ComputePassEncoderId, RenderBundleEncoderId, RenderPassEncoderId,
};
use webgpu_traits::{
    BindingCommand, CommandEncoderCommand, ComputePassEncoderCommand, DebugCommand,
    RenderBundleEncoderCommand, RenderCommand, RenderPassEncoderCommand,
};

use crate::objects::{Objects, Unknown};

/// What render passes and render bundles have in common. They do not share a trait.
macro_rules! bind {
    ($encoder:expr, $objects:expr, $command:expr) => {
        match $command {
            BindingCommand::SetBindGroup { index, bind_group, dynamic_offsets } => {
                let bind_group =
                    bind_group.map(|id| $objects.bind_groups.get(&id)).transpose()?;
                $encoder.set_bind_group(index, bind_group, &dynamic_offsets);
            },
            // wgpu ends the process for other lengths. Pages get an error before they can send them.
            BindingCommand::SetImmediates { range_offset, data } if data.len() % 4 != 0 => {
                warn!("WebGPU: {} bytes for immediates at {range_offset}", data.len());
            },
            BindingCommand::SetImmediates { range_offset, data } => {
                $encoder.set_immediates(range_offset, &data);
            },
        }
    };
}

macro_rules! draw {
    ($encoder:expr, $objects:expr, $command:expr) => {
        match $command {
            RenderCommand::SetPipeline(id) => {
                $encoder.set_pipeline($objects.render_pipelines.get(&id)?);
            },
            RenderCommand::SetIndexBuffer { buffer, index_format, offset, size } => {
                let buffer = $objects.buffers.get(&buffer)?;
                $encoder.set_index_buffer(buffer, index_format, offset, size.map(NonZeroU64::get));
            },
            RenderCommand::SetVertexBuffer { slot, buffer, offset, size } => {
                let buffer = buffer.map(|id| $objects.buffers.get(&id)).transpose()?;
                $encoder.set_vertex_buffer(slot, buffer, offset, size.map(NonZeroU64::get));
            },
            RenderCommand::Draw { vertex_count, instance_count, first_vertex, first_instance } => {
                $encoder.draw(vertex_count, instance_count, first_vertex, first_instance);
            },
            RenderCommand::DrawIndexed {
                index_count,
                instance_count,
                first_index,
                base_vertex,
                first_instance,
            } => $encoder.draw_indexed(
                index_count,
                instance_count,
                first_index,
                base_vertex,
                first_instance,
            ),
            RenderCommand::DrawIndirect { indirect_buffer, indirect_offset } => {
                $encoder.draw_indirect($objects.buffers.get(&indirect_buffer)?, indirect_offset);
            },
            RenderCommand::DrawIndexedIndirect { indirect_buffer, indirect_offset } => {
                let buffer = $objects.buffers.get(&indirect_buffer)?;
                $encoder.draw_indexed_indirect(buffer, indirect_offset);
            },
        }
    };
}

pub(crate) fn render_pass(
    objects: &mut Objects,
    id: RenderPassEncoderId,
    command: RenderPassEncoderCommand,
) -> Result<(), Unknown> {
    use RenderPassEncoderCommand as Command;

    let pass = objects.render_passes.get_mut(&id)?;
    match command {
        Command::SetViewport { x, y, width, height, min_depth, max_depth } => {
            pass.set_viewport(x, y, width, height, min_depth, max_depth);
        },
        Command::SetScissorRect { x, y, width, height } => pass.set_scissor_rect(x, y, width, height),
        Command::SetBlendConstant(color) => pass.set_blend_constant(color),
        Command::SetStencilReference(value) => pass.set_stencil_reference(value),
        Command::BeginOcclusionQuery(index) => pass.begin_occlusion_query(index),
        Command::EndOcclusionQuery => pass.end_occlusion_query(),
        Command::ExecuteBundles(ids) => {
            let bundles = ids.iter().map(|id| objects.render_bundles.get(id));
            pass.execute_bundles(&bundles.collect::<Result<Vec<_>, _>>()?);
        },
        Command::BindingCommand(command) => bind!(pass, objects, command),
        Command::RenderCommand(command) => draw!(pass, objects, command),
        Command::DebugCommand(command) => match command {
            DebugCommand::PushDebugGroup(label) => pass.push_debug_group(&label, 0),
            DebugCommand::PopDebugGroup => pass.pop_debug_group(),
            DebugCommand::InsertDebugMarker(label) => pass.insert_debug_marker(&label, 0),
        },
    }
    Ok(())
}

pub(crate) fn render_bundle(
    objects: &mut Objects,
    id: RenderBundleEncoderId,
    command: RenderBundleEncoderCommand,
) -> Result<(), Unknown> {
    use RenderBundleEncoderCommand as Command;

    let bundle = objects.render_bundle_encoders.get_mut(&id)?;
    match command {
        Command::BindingCommand(command) => bind!(bundle, objects, command),
        Command::RenderCommand(command) => draw!(bundle, objects, command),
        Command::DebugCommand(command) => match command {
            DebugCommand::PushDebugGroup(label) => bundle.push_debug_group(&label),
            DebugCommand::PopDebugGroup => bundle.pop_debug_group(),
            DebugCommand::InsertDebugMarker(label) => bundle.insert_debug_marker(&label),
        },
    }
    Ok(())
}

pub(crate) fn compute_pass(
    objects: &mut Objects,
    id: ComputePassEncoderId,
    command: ComputePassEncoderCommand,
) -> Result<(), Unknown> {
    use ComputePassEncoderCommand as Command;

    let pass = objects.compute_passes.get_mut(&id)?;
    match command {
        Command::BindingCommand(command) => bind!(pass, objects, command),
        Command::SetPipeline(id) => pass.set_pipeline(objects.compute_pipelines.get(&id)?),
        Command::DispatchWorkgroups { workgroup_count_x, workgroup_count_y, workgroup_count_z } => {
            pass.dispatch_workgroups(workgroup_count_x, workgroup_count_y, workgroup_count_z);
        },
        Command::DispatchWorkgroupsIndirect { indirect_buffer, indirect_offset } => {
            pass.dispatch_workgroups_indirect(
                objects.buffers.get(&indirect_buffer)?,
                indirect_offset,
            );
        },
        Command::DebugCommand(command) => match command {
            DebugCommand::PushDebugGroup(label) => pass.push_debug_group(&label, 0),
            DebugCommand::PopDebugGroup => pass.pop_debug_group(),
            DebugCommand::InsertDebugMarker(label) => pass.insert_debug_marker(&label, 0),
        },
    }
    Ok(())
}

pub(crate) fn command_encoder(
    objects: &Objects,
    id: CommandEncoderId,
    command: CommandEncoderCommand,
) -> Result<(), Unknown> {
    use CommandEncoderCommand as Command;

    let encoder = objects.command_encoders.get(&id)?;
    match command {
        Command::CopyBufferToBuffer { source, source_offset, destination, destination_offset, size } => {
            encoder.copy_buffer_to_buffer(
                objects.buffers.get(&source)?,
                source_offset,
                objects.buffers.get(&destination)?,
                destination_offset,
                size,
            );
        },
        Command::CopyBufferToTexture { source, destination, copy_size } => encoder.copy_buffer_to_texture(
            &objects.buffer_info(&source)?,
            &objects.texture_info(&destination)?,
            &copy_size,
        ),
        Command::CopyTextureToBuffer { source, destination, copy_size } => encoder.copy_texture_to_buffer(
            &objects.texture_info(&source)?,
            &objects.buffer_info(&destination)?,
            &copy_size,
        ),
        Command::CopyTextureToTexture { source, destination, copy_size } => encoder.copy_texture_to_texture(
            &objects.texture_info(&source)?,
            &objects.texture_info(&destination)?,
            &copy_size,
        ),
        Command::ClearBuffer { buffer, offset, size } => {
            encoder.clear_buffer(objects.buffers.get(&buffer)?, offset, size);
        },
        Command::ResolveQuerySet {
            query_set,
            first_query,
            query_count,
            destination,
            destination_offset,
        } => encoder.resolve_query_set(
            objects.query_sets.get(&query_set)?,
            first_query,
            query_count,
            objects.buffers.get(&destination)?,
            destination_offset,
        ),
        Command::DebugCommand(command) => match command {
            DebugCommand::PushDebugGroup(label) => encoder.push_debug_group(&label),
            DebugCommand::PopDebugGroup => encoder.pop_debug_group(),
            DebugCommand::InsertDebugMarker(label) => encoder.insert_debug_marker(&label),
        },
    }
    Ok(())
}
