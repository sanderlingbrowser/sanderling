//! Added for Sanderling: prepares the shaders that nearly every page needs before there is a page.
//!
//! A shader is compiled when something is first drawn with it, and the driver often leaves a part of
//! that for the first draw call. Together that kept the first page after a start from the screen for
//! 0.1 to 0.2 seconds, or for much longer if the driver had never seen the shaders. So each one draws
//! something without an area here while the browser waits for the network, with the same state as
//! later.

use api::units::DeviceIntSize;
use api::{ImageBufferKind, ImageFormat};
use euclid::default::Transform3D;

use super::shade::{ShaderHandle, WarmUpUse};
use super::vertex::VertexArrayKind;
use super::{FramebufferKind, RenderTargetInfo, Renderer, TextureSampler};
use crate::batch::BatchTextures;
use crate::device::{DepthFunction, Device, DrawTarget, Texture, TextureFilter};
use crate::internal_types::{Swizzle, TextureSource};

/// What is left to prepare, and what to draw to and from in the meantime.
pub(super) struct WarmUp {
    /// The next one is the last.
    remaining: Vec<(ShaderHandle, WarmUpUse)>,
    target: Texture,
    clip_target: Texture,
    floats: Texture,
    integers: Texture,
}

impl WarmUp {
    pub(super) fn deinit(self, device: &mut Device) {
        for texture in [self.target, self.clip_target, self.floats, self.integers] {
            device.delete_texture(texture);
        }
    }
}

impl Renderer {
    pub fn is_warm(&self) -> bool {
        self.is_warm
    }

    /// Prepares one more shader. Returns whether there are others left.
    pub fn warm_up(&mut self) -> bool {
        if self.is_warm {
            return false;
        }
        self.device.begin_frame();
        let mut warm_up = match self.warm_up.take() {
            Some(warm_up) => warm_up,
            None => self.start_warm_up(),
        };
        if let Some((shader, shader_use)) = warm_up.remaining.pop() {
            self.draw_nothing_with(&warm_up, shader, shader_use);
        }
        if warm_up.remaining.is_empty() {
            warm_up.deinit(&mut self.device);
            self.is_warm = true;
        } else {
            self.warm_up = Some(warm_up);
        }
        self.device.end_frame();
        !self.is_warm
    }

    fn start_warm_up(&mut self) -> WarmUp {
        let mut texture = |format, filter, render_target| {
            self.device.create_texture(
                ImageBufferKind::Texture2D,
                format,
                16,
                16,
                filter,
                render_target,
            )
        };
        let target = Some(RenderTargetInfo { has_depth: true });
        let clip_target = Some(RenderTargetInfo { has_depth: false });
        WarmUp {
            target: texture(ImageFormat::RGBA8, TextureFilter::Linear, target),
            clip_target: texture(ImageFormat::R8, TextureFilter::Linear, clip_target),
            floats: texture(ImageFormat::RGBAF32, TextureFilter::Nearest, None),
            integers: texture(ImageFormat::RGBAI32, TextureFilter::Nearest, None),
            remaining: self.shaders.borrow().to_warm_up(),
        }
    }

    fn draw_nothing_with(&mut self, warm_up: &WarmUp, shader: ShaderHandle, shader_use: WarmUpUse) {
        for sampler in [
            TextureSampler::TransformPalette,
            TextureSampler::RenderTasks,
            TextureSampler::PrimitiveHeadersF,
            TextureSampler::GpuBufferF,
        ] {
            self.device
                .bind_texture(sampler, &warm_up.floats, Swizzle::default());
        }
        for sampler in [
            TextureSampler::PrimitiveHeadersI,
            TextureSampler::GpuBufferI,
        ] {
            self.device
                .bind_texture(sampler, &warm_up.integers, Swizzle::default());
        }

        let draw_target = match shader_use {
            // The size only sets the viewport.
            WarmUpUse::Composite => DrawTarget::new_default(
                DeviceIntSize::new(16, 16),
                self.device.surface_origin_is_top_left(),
            ),
            WarmUpUse::Clip => DrawTarget::from_texture(&warm_up.clip_target, false),
            _ => DrawTarget::from_texture(&warm_up.target, shader_use.has_depth()),
        };
        self.device.bind_draw_target(draw_target);
        let kind = FramebufferKind::Other;
        self.device.disable_depth_write();
        if shader_use.has_depth() {
            self.device.enable_depth(DepthFunction::LessEqual);
        } else {
            self.device.disable_depth();
        }
        self.set_blend(shader_use.blends(), kind);
        match shader_use {
            WarmUpUse::Transparent | WarmUpUse::Cached => {
                self.set_blend_mode_premultiplied_alpha(kind)
            },
            WarmUpUse::Mask => self.set_blend_mode_multiply(kind),
            WarmUpUse::Subpixel => self.device.set_blend_mode_subpixel_dual_source(),
            WarmUpUse::Opaque => self.device.enable_depth_write(),
            WarmUpUse::Clear | WarmUpUse::Clip | WarmUpUse::Composite => {},
        }

        let vertex_array_kind = {
            let mut shaders = self.shaders.borrow_mut();
            let shader = shaders.get_by_handle(shader);
            shader.bind(
                &mut self.device,
                &Transform3D::identity(),
                None,
                &mut self.renderer_errors,
                &mut self.profile,
                &mut self.command_log,
            );
            shader.vertex_array_kind()
        };
        // All corners of an instance of zeros are at the same place.
        let textures = BatchTextures::prim_textured(TextureSource::Dummy, TextureSource::Dummy);
        self.bind_textures(&textures);
        let vao = &self.vaos[vertex_array_kind];
        self.device.bind_vao(vao);
        self.device.draw_empty_instance(vao, self.enable_instancing);

        self.set_blend(false, kind);
        self.device.disable_depth_write();
        self.device.disable_depth();
        self.device.reset_draw_target();
    }
}
