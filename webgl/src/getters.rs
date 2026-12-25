//! What pages and the browser ask a context.

use glow::*;

use crate::context::{Context, query_target};
use crate::format::{self, Format, Kind};
use crate::framebuffer::{MAX_COLORS, Source};
use crate::program::shape;
use crate::state::{MAX_FEEDBACK_BUFFERS, MAX_UNIFORM_BINDINGS, MAX_UNITS, State};
use crate::vertices::MAX_ATTRIBUTES;
use sanderling_shader::UniformPlace;

/// Limits that every graphics card reaches and more than pages ask for.
const MAX_BLOCK_SIZE: u64 = 65536;
const MAX_BLOCKS: u32 = 14;
const MAX_STAGE_TEXTURES: u32 = 32;
const MAX_VARYINGS: i32 = 30;
const MAX_COMPONENTS: i32 = 4096;

impl State {
    fn block_size(&self) -> u64 {
        MAX_BLOCK_SIZE.min(self.gpu.limits.max_uniform_buffer_binding_size)
    }

    fn blocks(&self) -> u32 {
        // One is for the plain uniforms.
        MAX_BLOCKS.min(self.gpu.limits.max_uniform_buffers_per_shader_stage - 1)
    }

    fn stage_textures(&self) -> u32 {
        let limits = &self.gpu.limits;
        MAX_STAGE_TEXTURES
            .min(limits.max_sampled_textures_per_shader_stage)
            .min(limits.max_samplers_per_shader_stage)
    }

    /// Red, green, blue, alpha, depth and stencil of the framebuffer that is drawn to.
    fn bits(&mut self, at: usize) -> i64 {
        let default = self.draw_framebuffer == 0;
        if default && at == 3 && !self.options.alpha
            || default && at == 4 && !self.options.depth
            || default && at == 5 && !self.options.stencil
        {
            return 0;
        }
        let Some(targets) = self.targets() else {
            return 0;
        };
        let attachment = if at < 4 {
            targets.colors.iter().flatten().next()
        } else {
            targets.depth_stencil.as_ref()
        };
        attachment.map_or(0, |attachment| attachment.format.bits[at].into())
    }

    fn feedback_range(&self) -> (i64, i64) {
        let feedback = self.feedbacks.get(&self.feedback);
        let range = feedback.and_then(|feedback| feedback.buffers[0].as_ref());
        range.map_or((0, 0), |range| {
            (range.offset as i64, range.size.unwrap_or(0) as i64)
        })
    }

    fn integer(&mut self, name: u32) -> Option<i64> {
        let limits = self.gpu.limits.clone();
        let raster = &self.raster;
        let [front, back] = &raster.stencil;
        let components =
            i64::from(MAX_COMPONENTS) + i64::from(self.blocks()) * self.block_size() as i64 / 4;
        Some(match name {
            MAX_VERTEX_ATTRIBS => MAX_ATTRIBUTES as i64,
            MAX_TEXTURE_SIZE | MAX_RENDERBUFFER_SIZE | MAX_CUBE_MAP_TEXTURE_SIZE => {
                limits.max_texture_dimension_2d.into()
            }
            MAX_3D_TEXTURE_SIZE => limits.max_texture_dimension_3d.into(),
            MAX_ARRAY_TEXTURE_LAYERS => limits.max_texture_array_layers.into(),
            MAX_TEXTURE_IMAGE_UNITS | MAX_VERTEX_TEXTURE_IMAGE_UNITS => {
                self.stage_textures().into()
            }
            MAX_COMBINED_TEXTURE_IMAGE_UNITS => {
                (self.stage_textures() * 2).min(MAX_UNITS as u32).into()
            }
            MAX_VERTEX_UNIFORM_COMPONENTS | MAX_FRAGMENT_UNIFORM_COMPONENTS => {
                MAX_COMPONENTS.into()
            }
            MAX_VERTEX_UNIFORM_VECTORS | MAX_FRAGMENT_UNIFORM_VECTORS => {
                (MAX_COMPONENTS / 4).into()
            }
            MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS | MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS => {
                components
            }
            MAX_VARYING_VECTORS => MAX_VARYINGS.into(),
            MAX_VARYING_COMPONENTS | MAX_FRAGMENT_INPUT_COMPONENTS => (MAX_VARYINGS * 4).into(),
            // gl_Position counts here.
            MAX_VERTEX_OUTPUT_COMPONENTS => (MAX_VARYINGS * 4 + 4).into(),
            MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS => MAX_FEEDBACK_BUFFERS as i64,
            MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS => 4,
            MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS => (MAX_VARYINGS * 4).into(),
            MAX_UNIFORM_BUFFER_BINDINGS => MAX_UNIFORM_BINDINGS as i64,
            MAX_UNIFORM_BLOCK_SIZE => self.block_size() as i64,
            MAX_VERTEX_UNIFORM_BLOCKS | MAX_FRAGMENT_UNIFORM_BLOCKS => self.blocks().into(),
            MAX_COMBINED_UNIFORM_BLOCKS => (self.blocks() * 2).into(),
            UNIFORM_BUFFER_OFFSET_ALIGNMENT => limits.min_uniform_buffer_offset_alignment.into(),
            MIN_PROGRAM_TEXEL_OFFSET => -8,
            MAX_PROGRAM_TEXEL_OFFSET => 7,
            MAX_COLOR_ATTACHMENTS | MAX_DRAW_BUFFERS => {
                limits.max_color_attachments.min(MAX_COLORS as u32).into()
            }
            MAX_ELEMENT_INDEX => u32::MAX.into(),
            MAX_ELEMENTS_INDICES | MAX_ELEMENTS_VERTICES => 1 << 20,
            MAX_SAMPLES => {
                let samples = Format::new(RGBA8, &self.gpu).map(|format| format.samples(&self.gpu));
                samples
                    .and_then(|samples| samples.first().copied())
                    .unwrap_or(0)
                    .into()
            }
            MAX_SERVER_WAIT_TIMEOUT => 0,

            ACTIVE_TEXTURE => i64::from(TEXTURE0) + self.active_unit as i64,
            BLEND_EQUATION_RGB => raster.blend_equation[0].into(),
            BLEND_EQUATION_ALPHA => raster.blend_equation[1].into(),
            BLEND_SRC_RGB => raster.blend_function[0].into(),
            BLEND_DST_RGB => raster.blend_function[1].into(),
            BLEND_SRC_ALPHA => raster.blend_function[2].into(),
            BLEND_DST_ALPHA => raster.blend_function[3].into(),
            CULL_FACE_MODE => raster.cull_face.into(),
            FRONT_FACE => raster.front_face.into(),
            DEPTH_FUNC => raster.depth_function.into(),
            DEPTH_WRITEMASK => raster.depth_mask.into(),
            STENCIL_CLEAR_VALUE => raster.clear_stencil.into(),
            STENCIL_FUNC => front.function.into(),
            STENCIL_REF => front.reference.into(),
            STENCIL_VALUE_MASK => front.read_mask.into(),
            STENCIL_WRITEMASK => front.write_mask.into(),
            STENCIL_FAIL => front.fail.into(),
            STENCIL_PASS_DEPTH_FAIL => front.depth_fail.into(),
            STENCIL_PASS_DEPTH_PASS => front.pass.into(),
            STENCIL_BACK_FUNC => back.function.into(),
            STENCIL_BACK_REF => back.reference.into(),
            STENCIL_BACK_VALUE_MASK => back.read_mask.into(),
            STENCIL_BACK_WRITEMASK => back.write_mask.into(),
            STENCIL_BACK_FAIL => back.fail.into(),
            STENCIL_BACK_PASS_DEPTH_FAIL => back.depth_fail.into(),
            STENCIL_BACK_PASS_DEPTH_PASS => back.pass.into(),
            SAMPLE_COVERAGE_INVERT => raster.sample_coverage_value.1.into(),
            FRAGMENT_SHADER_DERIVATIVE_HINT | GENERATE_MIPMAP_HINT => {
                self.hints.get(&name).copied().unwrap_or(DONT_CARE).into()
            }
            SUBPIXEL_BITS => 8,
            RED_BITS => self.bits(0),
            GREEN_BITS => self.bits(1),
            BLUE_BITS => self.bits(2),
            ALPHA_BITS => self.bits(3),
            DEPTH_BITS => self.bits(4),
            STENCIL_BITS => self.bits(5),
            SAMPLES | SAMPLE_BUFFERS => {
                let samples = self.targets().map_or(0, |targets| targets.samples);
                match (samples > 1, name) {
                    (false, _) => 0,
                    (true, SAMPLES) => samples.into(),
                    _ => 1,
                }
            }
            PACK_ALIGNMENT => self.pack.alignment.into(),
            PACK_ROW_LENGTH => self.pack.row_length.into(),
            PACK_SKIP_PIXELS => self.pack.skip_pixels.into(),
            PACK_SKIP_ROWS => self.pack.skip_rows.into(),
            UNPACK_ALIGNMENT => self.unpack.alignment.into(),
            UNPACK_ROW_LENGTH => self.unpack.row_length.into(),
            UNPACK_IMAGE_HEIGHT => self.unpack.image_height.into(),
            UNPACK_SKIP_PIXELS => self.unpack.skip_pixels.into(),
            UNPACK_SKIP_ROWS => self.unpack.skip_rows.into(),
            UNPACK_SKIP_IMAGES => self.unpack.skip_images.into(),
            DRAW_FRAMEBUFFER_BINDING => self.draw_framebuffer.into(),
            READ_FRAMEBUFFER_BINDING => self.read_framebuffer.into(),
            TRANSFORM_FEEDBACK_BINDING => self.feedback.into(),
            TRANSFORM_FEEDBACK_BUFFER_START => self.feedback_range().0,
            TRANSFORM_FEEDBACK_BUFFER_SIZE => self.feedback_range().1,
            TRANSFORM_FEEDBACK_ACTIVE => {
                let feedback = self.feedbacks.get(&self.feedback);
                feedback.is_some_and(|feedback| feedback.active).into()
            }
            TRANSFORM_FEEDBACK_PAUSED => {
                let feedback = self.feedbacks.get(&self.feedback);
                feedback.is_some_and(|feedback| feedback.paused).into()
            }
            _ => self.is_enabled(name)?.into(),
        })
    }

    fn is_enabled(&self, name: u32) -> Option<bool> {
        let raster = &self.raster;
        Some(match name {
            BLEND => raster.blend,
            CULL_FACE => raster.cull,
            DEPTH_TEST => raster.depth_test,
            DITHER => raster.dither,
            POLYGON_OFFSET_FILL => raster.offset_fill,
            SAMPLE_ALPHA_TO_COVERAGE => raster.alpha_to_coverage,
            SAMPLE_COVERAGE => raster.sample_coverage,
            SCISSOR_TEST => raster.scissor_test,
            STENCIL_TEST => raster.stencil_test,
            RASTERIZER_DISCARD => raster.discard,
            PRIMITIVE_RESTART_FIXED_INDEX => true,
            _ => return None,
        })
    }

    fn floats(&mut self, name: u32) -> Option<Vec<f32>> {
        let raster = &self.raster;
        Some(match name {
            BLEND_COLOR => raster.blend_color.to_vec(),
            COLOR_CLEAR_VALUE => raster.clear_color.to_vec(),
            DEPTH_CLEAR_VALUE => vec![raster.clear_depth],
            DEPTH_RANGE => raster.depth_range.to_vec(),
            LINE_WIDTH => vec![raster.line_width],
            POLYGON_OFFSET_FACTOR => vec![raster.offset[0]],
            POLYGON_OFFSET_UNITS => vec![raster.offset[1]],
            SAMPLE_COVERAGE_VALUE => vec![raster.sample_coverage_value.0],
            ALIASED_LINE_WIDTH_RANGE => vec![1., 1.],
            ALIASED_POINT_SIZE_RANGE => vec![1., self.gpu.max_point_size],
            MAX_TEXTURE_MAX_ANISOTROPY_EXT => vec![16.],
            MAX_TEXTURE_LOD_BIAS => vec![15.],
            _ => vec![self.integer(name)? as f32],
        })
    }
}

fn unknown(name: u32) {
    log::error!("WebGL: nobody knows the value of {name:#x}");
}

impl Context {
    pub fn supported_extensions(&self) -> Vec<&'static str> {
        let state = self.state();
        let features = state.gpu.features;
        let mut names = vec![
            "GL_ANGLE_instanced_arrays",
            "GL_EXT_blend_minmax",
            "GL_EXT_color_buffer_float",
            "GL_EXT_color_buffer_half_float",
            "GL_EXT_shader_texture_lod",
            "GL_EXT_texture_filter_anisotropic",
            "GL_OES_element_index_uint",
            "GL_OES_standard_derivatives",
            "GL_OES_vertex_array_object",
        ];
        if features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC) {
            names.push("GL_EXT_texture_compression_s3tc");
        }
        if features.contains(wgpu::Features::FLOAT32_FILTERABLE) {
            names.push("GL_OES_texture_float_linear");
        }
        names
    }

    pub fn get_error(&self) -> u32 {
        std::mem::replace(&mut self.state().error, NO_ERROR)
    }

    pub fn is_enabled(&self, name: u32) -> bool {
        self.state().is_enabled(name).unwrap_or(false)
    }

    pub fn get_parameter_i64(&self, name: u32) -> i64 {
        self.state().integer(name).unwrap_or_else(|| {
            unknown(name);
            0
        })
    }

    /// Keeps the bits of values that need all 32.
    pub fn get_parameter_i32(&self, name: u32) -> i32 {
        self.get_parameter_i64(name) as i32
    }

    pub fn get_parameter_i32_slice(&self, name: u32, to: &mut [i32]) {
        let state = self.state();
        let most = state.gpu.limits.max_texture_dimension_2d as i32;
        let values = match name {
            SCISSOR_BOX => state.raster.scissor.to_vec(),
            VIEWPORT => state.raster.viewport.to_vec(),
            MAX_VIEWPORT_DIMS => vec![most; 2],
            _ => {
                drop(state);
                vec![self.get_parameter_i32(name)]
            }
        };
        to.iter_mut()
            .zip(values)
            .for_each(|(to, value)| *to = value);
    }

    pub fn get_parameter_f32(&self, name: u32) -> f32 {
        let mut value = [0.];
        self.get_parameter_f32_slice(name, &mut value);
        value[0]
    }

    pub fn get_parameter_f32_slice(&self, name: u32, to: &mut [f32]) {
        let Some(values) = self.state().floats(name) else {
            return unknown(name);
        };
        to.iter_mut()
            .zip(values)
            .for_each(|(to, value)| *to = value);
    }

    pub fn get_parameter_bool(&self, name: u32) -> bool {
        self.get_parameter_i64(name) != 0
    }

    pub fn get_parameter_bool_array<const N: usize>(&self, name: u32) -> [bool; N] {
        let mask = self.state().raster.color_mask;
        if name != COLOR_WRITEMASK {
            unknown(name);
        }
        std::array::from_fn(|at| mask.get(at).copied().unwrap_or_default())
    }

    pub fn get_parameter_string(&self, name: u32) -> String {
        let state = self.state();
        let info = state.gpu.adapter.get_info();
        match name {
            VENDOR => match info.vendor {
                0x10de => "NVIDIA Corporation".into(),
                0x1002 => "AMD".into(),
                0x8086 => "Intel".into(),
                0x10005 => "Mesa".into(),
                _ => info.driver,
            },
            RENDERER => info.name,
            _ => String::new(),
        }
    }

    pub fn get_parameter_framebuffer(&self, name: u32) -> Option<NativeFramebuffer> {
        let name = self.get_parameter_i64(name) as u32;
        std::num::NonZeroU32::new(name).map(NativeFramebuffer)
    }

    pub fn get_shader_precision_format(
        &self,
        _shader_type: u32,
        precision: u32,
    ) -> Option<ShaderPrecisionFormat> {
        // Everything is computed with 32 bits.
        Some(ShaderPrecisionFormat::common_desktop_hardware(
            precision, true,
        ))
    }

    pub fn get_internal_format_i32_slice(
        &self,
        _target: u32,
        format: u32,
        name: u32,
        to: &mut [i32],
    ) {
        let state = self.state();
        let format = Format::new(format::sized(format, UNSIGNED_BYTE), &state.gpu);
        let samples = format.map_or(Vec::new(), |format| format.samples(&state.gpu));
        if name == NUM_SAMPLE_COUNTS {
            if let Some(to) = to.first_mut() {
                *to = samples.len() as i32;
            }
            return;
        }
        for (to, samples) in to.iter_mut().zip(samples) {
            *to = samples as i32;
        }
    }

    // Shaders and programs.

    pub fn get_shader_compile_status(&self, shader: NativeShader) -> bool {
        let state = self.state();
        let shader = state.shaders.get(&shader.0.get());
        shader.is_some_and(|shader| shader.borrow().parsed.is_some())
    }

    pub fn get_shader_info_log(&self, shader: NativeShader) -> String {
        let state = self.state();
        let shader = state.shaders.get(&shader.0.get());
        shader.map_or(String::new(), |shader| shader.borrow().log.clone())
    }

    pub fn get_program_info_log(&self, program: NativeProgram) -> String {
        let state = self.state();
        let program = state.programs.get(&program.0.get());
        program.map_or(String::new(), |program| program.log.clone())
    }

    pub fn get_program_completion_status(&self, _: NativeProgram) -> bool {
        true
    }

    pub fn get_program_link_status(&self, program: NativeProgram) -> bool {
        self.linked(program).is_some()
    }

    pub fn get_program_validate_status(&self, program: NativeProgram) -> bool {
        self.linked(program).is_some()
    }

    pub fn get_program_parameter_i32(&self, program: NativeProgram, name: u32) -> i32 {
        if name == TRANSFORM_FEEDBACK_BUFFER_MODE {
            let state = self.state();
            let program = state.programs.get(&program.0.get());
            return program.map_or(0, |program| program.linked_feedback_mode as i32);
        }
        let Some(linked) = self.linked(program) else {
            return 0;
        };
        let program = &linked.program;
        match name {
            LINK_STATUS | VALIDATE_STATUS => 1,
            ACTIVE_ATTRIBUTES => program.attributes.len() as i32,
            ACTIVE_UNIFORMS => program.uniforms.len() as i32,
            ACTIVE_UNIFORM_BLOCKS => program.blocks.len() as i32,
            TRANSFORM_FEEDBACK_VARYINGS => program.feedback.len() as i32,
            _ => {
                unknown(name);
                0
            }
        }
    }

    pub fn get_active_attribute(
        &self,
        program: NativeProgram,
        index: u32,
    ) -> Option<ActiveAttribute> {
        let linked = self.linked(program)?;
        let attribute = linked.program.attributes.get(index as usize)?;
        Some(ActiveAttribute {
            size: attribute.size,
            atype: attribute.ty,
            name: attribute.name.clone(),
        })
    }

    pub fn get_attrib_location(&self, program: NativeProgram, name: &str) -> Option<u32> {
        let linked = self.linked(program)?;
        let mut attributes = linked.program.attributes.iter();
        attributes
            .find(|attribute| attribute.name == name)
            .map(|attribute| attribute.location)
    }

    pub fn get_frag_data_location(&self, program: NativeProgram, name: &str) -> i32 {
        let Some(linked) = self.linked(program) else {
            return -1;
        };
        let (array, element) = match name.strip_suffix(']').and_then(|n| n.rsplit_once('[')) {
            Some((array, element)) => (array, element.parse().unwrap_or(i32::MAX)),
            None => (name, 0),
        };
        let mut outputs = linked.program.outputs.iter();
        outputs
            .find(|output| output.name.strip_suffix("[0]").unwrap_or(&output.name) == array)
            .filter(|output| element < output.size.max(1))
            .map_or(-1, |output| output.location as i32 + element)
    }

    pub fn get_active_uniform(&self, program: NativeProgram, index: u32) -> Option<ActiveUniform> {
        let linked = self.linked(program)?;
        let uniform = linked.program.uniforms.get(index as usize)?;
        Some(ActiveUniform {
            size: uniform.size,
            utype: uniform.ty,
            name: uniform.name.clone(),
        })
    }

    pub fn get_uniform_location(
        &self,
        program: NativeProgram,
        name: &str,
    ) -> Option<NativeUniformLocation> {
        self.linked(program)?
            .location(name)
            .map(NativeUniformLocation)
    }

    /// The words of a uniform, and whether they are floats.
    fn uniform_words(
        &self,
        program: NativeProgram,
        location: &NativeUniformLocation,
    ) -> (Vec<u32>, bool) {
        self.linked(program)
            .map_or_else(Default::default, |linked| {
                (linked.get(location.0), linked.is_float(location.0))
            })
    }

    pub fn get_uniform_f32(
        &self,
        program: NativeProgram,
        location: &NativeUniformLocation,
        to: &mut [f32],
    ) {
        let (words, float) = self.uniform_words(program, location);
        for (to, word) in to.iter_mut().zip(words) {
            *to = if float {
                f32::from_bits(word)
            } else {
                word as f32
            };
        }
    }

    pub fn get_uniform_i32(
        &self,
        program: NativeProgram,
        location: &NativeUniformLocation,
        to: &mut [i32],
    ) {
        let (words, _) = self.uniform_words(program, location);
        to.iter_mut()
            .zip(words)
            .for_each(|(to, word)| *to = word as i32);
    }

    pub fn get_uniform_u32(
        &self,
        program: NativeProgram,
        location: &NativeUniformLocation,
        to: &mut [u32],
    ) {
        let (words, _) = self.uniform_words(program, location);
        to.iter_mut().zip(words).for_each(|(to, word)| *to = word);
    }

    pub fn get_uniform_indices(&self, program: NativeProgram, names: &[&str]) -> Vec<Option<u32>> {
        let linked = self.linked(program);
        names
            .iter()
            .map(|name| linked.as_ref()?.uniform_index(name))
            .collect()
    }

    pub fn get_active_uniforms_parameter(
        &self,
        program: NativeProgram,
        uniforms: &[u32],
        name: u32,
    ) -> Vec<i32> {
        let Some(linked) = self.linked(program) else {
            return Vec::new();
        };
        let value = |index: &u32| {
            let Some(uniform) = linked.program.uniforms.get(*index as usize) else {
                return -1;
            };
            let place = match uniform.place {
                UniformPlace::Block {
                    block,
                    offset,
                    array_stride,
                    matrix_stride,
                    row_major,
                } => {
                    [block, offset, array_stride, matrix_stride, row_major.into()].map(|v| v as i32)
                }
                _ => [-1, -1, -1, -1, 0],
            };
            match name {
                UNIFORM_TYPE => uniform.ty as i32,
                UNIFORM_SIZE => uniform.size,
                UNIFORM_NAME_LENGTH => uniform.name.len() as i32 + 1,
                UNIFORM_BLOCK_INDEX => place[0],
                UNIFORM_OFFSET => place[1],
                UNIFORM_ARRAY_STRIDE => place[2],
                UNIFORM_MATRIX_STRIDE => {
                    // Only matrices have one.
                    if shape(uniform.ty).1 > 1 || place[3] < 0 {
                        place[3]
                    } else {
                        0
                    }
                }
                UNIFORM_IS_ROW_MAJOR => place[4],
                _ => {
                    unknown(name);
                    0
                }
            }
        };
        uniforms.iter().map(value).collect()
    }

    pub fn get_uniform_block_index(&self, program: NativeProgram, name: &str) -> Option<u32> {
        let linked = self.linked(program)?;
        let same = |known: &str| known == name || known.strip_suffix("[0]") == Some(name);
        let mut blocks = linked.program.blocks.iter();
        blocks
            .position(|block| same(&block.name))
            .map(|at| at as u32)
    }

    pub fn get_active_uniform_block_name(&self, program: NativeProgram, index: u32) -> String {
        self.linked(program)
            .and_then(|linked| {
                let block = linked.program.blocks.get(index as usize)?;
                Some(block.name.clone())
            })
            .unwrap_or_default()
    }

    pub fn get_active_uniform_block_parameter_i32(
        &self,
        program: NativeProgram,
        index: u32,
        name: u32,
    ) -> i32 {
        let mut value = [0];
        self.get_active_uniform_block_parameter_i32_slice(program, index, name, &mut value);
        value[0]
    }

    pub fn get_active_uniform_block_parameter_i32_slice(
        &self,
        program: NativeProgram,
        index: u32,
        name: u32,
        to: &mut [i32],
    ) {
        let Some(linked) = self.linked(program) else {
            return;
        };
        let Some(block) = linked.program.blocks.get(index as usize) else {
            return;
        };
        let values = match name {
            UNIFORM_BLOCK_BINDING => {
                vec![linked.block_bindings.borrow()[index as usize] as i32]
            }
            UNIFORM_BLOCK_DATA_SIZE => vec![block.size as i32],
            UNIFORM_BLOCK_NAME_LENGTH => vec![block.name.len() as i32 + 1],
            UNIFORM_BLOCK_ACTIVE_UNIFORMS => vec![block.uniforms.len() as i32],
            UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES => {
                block.uniforms.iter().map(|at| *at as i32).collect()
            }
            UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER => vec![block.vertex.into()],
            UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER => vec![block.fragment.into()],
            _ => return unknown(name),
        };
        to.iter_mut()
            .zip(values)
            .for_each(|(to, value)| *to = value);
    }

    pub fn get_transform_feedback_varying(
        &self,
        program: NativeProgram,
        index: u32,
    ) -> Option<ActiveTransformFeedback> {
        let linked = self.linked(program)?;
        let varying = linked.program.feedback.get(index as usize)?;
        Some(ActiveTransformFeedback {
            size: varying.size,
            tftype: varying.ty,
            name: varying.name.clone(),
        })
    }

    pub fn get_vertex_attrib_parameter_f32_slice(&self, index: u32, name: u32, to: &mut [f32]) {
        if name != CURRENT_VERTEX_ATTRIB {
            return unknown(name);
        }
        let state = self.state();
        if let Some(constant) = state.constants.get(index as usize) {
            for (to, word) in to.iter_mut().zip(constant.words) {
                *to = f32::from_bits(word);
            }
        }
    }

    // Textures and framebuffers.

    pub fn get_tex_parameter_i32(&self, target: u32, name: u32) -> i32 {
        let texture = self.state().texture(target);
        texture
            .ok()
            .and_then(|texture| texture.borrow().parameter_i32(name))
            .unwrap_or_default()
    }

    pub fn get_tex_parameter_f32(&self, target: u32, name: u32) -> f32 {
        let texture = self.state().texture(target);
        texture
            .ok()
            .and_then(|texture| texture.borrow().parameter_f32(name))
            .unwrap_or_default()
    }

    pub fn get_sampler_parameter_i32(&self, sampler: NativeSampler, name: u32) -> i32 {
        let state = self.state();
        let sampler = state.samplers.get(&sampler.0.get());
        sampler
            .and_then(|sampler| sampler.borrow().get_i32(name))
            .unwrap_or_default()
    }

    pub fn get_sampler_parameter_f32(&self, sampler: NativeSampler, name: u32) -> f32 {
        let state = self.state();
        let sampler = state.samplers.get(&sampler.0.get());
        sampler
            .and_then(|sampler| sampler.borrow().get_f32(name))
            .unwrap_or_default()
    }

    pub fn get_renderbuffer_parameter_i32(&self, _target: u32, name: u32) -> i32 {
        let state = self.state();
        let Some(renderbuffer) = state.renderbuffers.get(&state.renderbuffer) else {
            return 0;
        };
        let renderbuffer = renderbuffer.borrow();
        let bits = |at: usize| {
            let attachment = renderbuffer.attachment.as_ref();
            attachment.map_or(0, |attachment| attachment.format.bits[at].into())
        };
        match name {
            RENDERBUFFER_WIDTH => renderbuffer.size[0],
            RENDERBUFFER_HEIGHT => renderbuffer.size[1],
            RENDERBUFFER_INTERNAL_FORMAT => renderbuffer.format as i32,
            RENDERBUFFER_SAMPLES => renderbuffer.samples,
            RENDERBUFFER_RED_SIZE => bits(0),
            RENDERBUFFER_GREEN_SIZE => bits(1),
            RENDERBUFFER_BLUE_SIZE => bits(2),
            RENDERBUFFER_ALPHA_SIZE => bits(3),
            RENDERBUFFER_DEPTH_SIZE => bits(4),
            RENDERBUFFER_STENCIL_SIZE => bits(5),
            _ => {
                unknown(name);
                0
            }
        }
    }

    pub fn get_framebuffer_attachment_parameter_i32(
        &self,
        target: u32,
        attachment: u32,
        name: u32,
    ) -> i32 {
        let state = self.state();
        let (format, source) = match state.framebuffer(target) {
            None => {
                let targets = &state.drawing_buffer.targets;
                let format = match attachment {
                    BACK | COLOR => Some(state.drawing_buffer.color.format),
                    _ => targets.depth_stencil.as_ref().map(|target| target.format),
                };
                (format, None)
            }
            Some(framebuffer) => {
                let source = framebuffer.borrow().source(attachment).cloned();
                let format = source.as_ref().and_then(|source| match source {
                    Source::Texture {
                        texture,
                        target,
                        level,
                        ..
                    } => {
                        let texture = texture.borrow();
                        let target = if *target == 0 {
                            texture.target
                        } else {
                            *target
                        };
                        texture.level(target, *level).map(|(format, _)| format)
                    }
                    Source::Renderbuffer { renderbuffer, .. } => {
                        let renderbuffer = renderbuffer.borrow();
                        renderbuffer.attachment.as_ref().map(|target| target.format)
                    }
                });
                (format, source)
            }
        };
        let bits = |at: usize| format.map_or(0, |format| format.bits[at].into());
        match name {
            FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => match (source, format) {
                (Some(Source::Texture { .. }), _) => TEXTURE as i32,
                (Some(Source::Renderbuffer { .. }), _) => RENDERBUFFER as i32,
                (None, Some(_)) if state.framebuffer(target).is_none() => {
                    FRAMEBUFFER_DEFAULT as i32
                }
                _ => NONE as i32,
            },
            FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => source.map_or(0, |source| source.id() as i32),
            FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL => match source {
                Some(Source::Texture { level, .. }) => level as i32,
                _ => 0,
            },
            FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER => match source {
                Some(Source::Texture { layer, .. }) => layer as i32,
                _ => 0,
            },
            FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE => match source {
                Some(Source::Texture {
                    target: target @ TEXTURE_CUBE_MAP_POSITIVE_X..=TEXTURE_CUBE_MAP_NEGATIVE_Z,
                    ..
                }) => target as i32,
                _ => 0,
            },
            FRAMEBUFFER_ATTACHMENT_RED_SIZE => bits(0),
            FRAMEBUFFER_ATTACHMENT_GREEN_SIZE => bits(1),
            FRAMEBUFFER_ATTACHMENT_BLUE_SIZE => bits(2),
            FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE => bits(3),
            FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE => bits(4),
            FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE => bits(5),
            FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE => format.map_or(NONE as i32, |format| {
                component_type(&format, attachment) as i32
            }),
            FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING => {
                let srgb = format.is_some_and(|f| f.wgpu.remove_srgb_suffix() != f.wgpu);
                if srgb { SRGB as i32 } else { LINEAR as i32 }
            }
            _ => {
                unknown(name);
                0
            }
        }
    }

    // Queries and fences.

    pub fn get_query_parameter_u32(&self, query: NativeQuery, name: u32) -> u32 {
        let mut state = self.state();
        let Some(query) = state.queries.get(&query.0.get()) else {
            return 0;
        };
        let result = query.result.clone();
        if !result.is_ready() {
            if !state.waiting_queries.is_empty() {
                state.settle();
                state.submit();
            }
            let _ = state.gpu.device.poll(wgpu::PollType::Poll);
        }
        if name == QUERY_RESULT_AVAILABLE {
            return result.is_ready().into();
        }
        if !result.is_ready() {
            state.recorder.finish();
        }
        result.get()
    }

    pub fn get_sync_parameter_i32(&self, fence: NativeFence, name: u32) -> i32 {
        let value = match name {
            OBJECT_TYPE => SYNC_FENCE,
            SYNC_CONDITION => SYNC_GPU_COMMANDS_COMPLETE,
            SYNC_STATUS => match self.is_signaled(fence) {
                Some(true) => SIGNALED,
                _ => UNSIGNALED,
            },
            _ => 0,
        };
        value as i32
    }

    /// The query that runs for a target.
    pub fn active_query(&self, target: u32) -> Option<NativeQuery> {
        let name = *self.state().active_queries.get(&query_target(target))?;
        std::num::NonZeroU32::new(name).map(NativeQuery)
    }
}

fn component_type(format: &Format, attachment: u32) -> u32 {
    match format.kind {
        Kind::Int => INT,
        Kind::Uint => UNSIGNED_INT,
        Kind::Stencil => UNSIGNED_INT,
        Kind::DepthStencil if attachment == STENCIL_ATTACHMENT => UNSIGNED_INT,
        Kind::Depth | Kind::DepthStencil => match format.gl {
            DEPTH_COMPONENT32F | DEPTH32F_STENCIL8 => FLOAT,
            _ => UNSIGNED_NORMALIZED,
        },
        Kind::Float => match format.wgpu.remove_srgb_suffix() {
            wgpu::TextureFormat::R8Snorm
            | wgpu::TextureFormat::Rg8Snorm
            | wgpu::TextureFormat::Rgba8Snorm => SIGNED_NORMALIZED,
            wgpu::TextureFormat::R8Unorm
            | wgpu::TextureFormat::Rg8Unorm
            | wgpu::TextureFormat::Rgba8Unorm
            | wgpu::TextureFormat::Rgb10a2Unorm => UNSIGNED_NORMALIZED,
            _ => FLOAT,
        },
    }
}
