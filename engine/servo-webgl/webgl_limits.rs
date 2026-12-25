/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::time::Duration;

use glow as gl;
use sanderling_webgl::Context;
use servo_canvas_traits::webgl::{GLLimits, WebGLVersion};

/// Asks a context what it can do.
pub(crate) fn detect(context: &Context, webgl_version: WebGLVersion) -> GLLimits {
    let get = |parameter| context.get_parameter_i32(parameter) as u32;
    let get64 = |parameter| context.get_parameter_i64(parameter) as u64;

    let max_varying_vectors = get(gl::MAX_VARYING_VECTORS);
    // What WebGL 1 says about shaders follows from limits that it has no names for.
    let max_vertex_output_components = get(gl::MAX_VERTEX_OUTPUT_COMPONENTS);
    let max_fragment_input_components = get(gl::MAX_FRAGMENT_INPUT_COMPONENTS);

    let limits = GLLimits {
        max_vertex_attribs: get(gl::MAX_VERTEX_ATTRIBS),
        max_tex_size: get(gl::MAX_TEXTURE_SIZE),
        max_3d_tex_size: get(gl::MAX_3D_TEXTURE_SIZE),
        max_cube_map_tex_size: get(gl::MAX_CUBE_MAP_TEXTURE_SIZE),
        max_combined_texture_image_units: get(gl::MAX_COMBINED_TEXTURE_IMAGE_UNITS),
        max_fragment_uniform_vectors: get(gl::MAX_FRAGMENT_UNIFORM_VECTORS),
        max_renderbuffer_size: get(gl::MAX_RENDERBUFFER_SIZE),
        max_texture_image_units: get(gl::MAX_TEXTURE_IMAGE_UNITS),
        max_varying_vectors,
        max_vertex_texture_image_units: get(gl::MAX_VERTEX_TEXTURE_IMAGE_UNITS),
        max_vertex_uniform_vectors: get(gl::MAX_VERTEX_UNIFORM_VECTORS),
        // TODO: better value for this?
        max_client_wait_timeout_webgl: Duration::from_secs(1),
        max_vertex_output_vectors: max_vertex_output_components / 4,
        max_fragment_input_vectors: max_fragment_input_components / 4,

        // The rest is for WebGL 2.
        max_transform_feedback_separate_attribs: 0,
        max_uniform_buffer_bindings: 0,
        min_program_texel_offset: 0,
        max_program_texel_offset: 0,
        max_color_attachments: 1,
        max_draw_buffers: 1,
        max_uniform_block_size: 0,
        max_combined_uniform_blocks: 0,
        max_combined_vertex_uniform_components: 0,
        max_combined_fragment_uniform_components: 0,
        max_vertex_uniform_blocks: 0,
        max_vertex_uniform_components: 0,
        max_fragment_uniform_blocks: 0,
        max_fragment_uniform_components: 0,
        max_3d_texture_size: 0,
        max_array_texture_layers: 0,
        uniform_buffer_offset_alignment: 0,
        max_element_index: 0,
        max_elements_indices: 0,
        max_elements_vertices: 0,
        max_fragment_input_components: 0,
        max_samples: 0,
        max_server_wait_timeout: Duration::ZERO,
        max_texture_lod_bias: 0.,
        max_varying_components: 0,
        max_vertex_output_components: 0,
    };
    if webgl_version == WebGLVersion::WebGL1 {
        return limits;
    }

    let max_color_attachments = get(gl::MAX_COLOR_ATTACHMENTS);
    GLLimits {
        max_transform_feedback_separate_attribs: get(gl::MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS),
        max_uniform_buffer_bindings: get(gl::MAX_UNIFORM_BUFFER_BINDINGS),
        min_program_texel_offset: context.get_parameter_i32(gl::MIN_PROGRAM_TEXEL_OFFSET),
        max_program_texel_offset: get(gl::MAX_PROGRAM_TEXEL_OFFSET),
        max_color_attachments,
        max_draw_buffers: get(gl::MAX_DRAW_BUFFERS).min(max_color_attachments),
        max_uniform_block_size: get64(gl::MAX_UNIFORM_BLOCK_SIZE),
        max_combined_uniform_blocks: get(gl::MAX_COMBINED_UNIFORM_BLOCKS),
        max_combined_vertex_uniform_components: get64(gl::MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS),
        max_combined_fragment_uniform_components: get64(
            gl::MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS,
        ),
        max_vertex_uniform_blocks: get(gl::MAX_VERTEX_UNIFORM_BLOCKS),
        max_vertex_uniform_components: get(gl::MAX_VERTEX_UNIFORM_COMPONENTS),
        max_fragment_uniform_blocks: get(gl::MAX_FRAGMENT_UNIFORM_BLOCKS),
        max_fragment_uniform_components: get(gl::MAX_FRAGMENT_UNIFORM_COMPONENTS),
        max_3d_texture_size: get(gl::MAX_3D_TEXTURE_SIZE),
        max_array_texture_layers: get(gl::MAX_ARRAY_TEXTURE_LAYERS),
        uniform_buffer_offset_alignment: get(gl::UNIFORM_BUFFER_OFFSET_ALIGNMENT),
        max_element_index: get64(gl::MAX_ELEMENT_INDEX),
        max_elements_indices: get(gl::MAX_ELEMENTS_INDICES),
        max_elements_vertices: get(gl::MAX_ELEMENTS_VERTICES),
        max_fragment_input_components,
        max_samples: get(gl::MAX_SAMPLES),
        max_server_wait_timeout: Duration::from_nanos(get64(gl::MAX_SERVER_WAIT_TIMEOUT)),
        max_texture_lod_bias: context.get_parameter_f32(gl::MAX_TEXTURE_LOD_BIAS),
        max_varying_components: get(gl::MAX_VARYING_COMPONENTS),
        max_vertex_output_components,
        ..limits
    }
}
