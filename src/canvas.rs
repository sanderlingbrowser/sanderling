//! A part of the window that Sanderling draws by itself, without the engine: once on the processor
//! when something changes, and from then on as a finished picture.

use std::rc::Rc;
use std::sync::Arc;

use glow::HasContext;
use servo::{RenderingContext, WindowRenderingContext};
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::kurbo::{Affine, BezPath, Cap, Join, Rect, Shape, Stroke};
use vello_cpu::{Image, ImageSource, Pixmap, RenderContext, Resources};

use crate::text::Line;

pub type Color = AlphaColor<Srgb>;

/// How far curves may be off, in pixels.
const TOLERANCE: f64 = 0.1;

pub struct Canvas {
    window: Rc<WindowRenderingContext>,
    drawing: RenderContext,
    resources: Resources,
    pixels: Pixmap,
    picture: Option<(glow::Framebuffer, glow::Texture)>,
    /// How large that is.
    size: (i32, i32),
}

impl Canvas {
    pub fn new(window: Rc<WindowRenderingContext>) -> Self {
        Self {
            window,
            drawing: RenderContext::new(1, 1),
            resources: Resources::new(),
            pixels: Pixmap::new(1, 1),
            picture: None,
            size: (0, 0),
        }
    }

    /// Starts over with an empty picture.
    pub fn begin(&mut self, width: u32, height: u32) {
        let side = |length: u32| length.clamp(1, u32::from(u16::MAX)) as u16;
        let (width, height) = (side(width), side(height));
        self.drawing.reset_and_resize(width, height);
        self.pixels.resize(width, height);
    }

    pub fn fill(&mut self, shape: &impl Shape, color: Color) {
        self.drawing.set_paint(color);
        self.drawing.fill_path(&shape.to_path(TOLERANCE));
    }

    pub fn stroke(&mut self, path: &BezPath, width: f64, color: Color) {
        self.drawing.set_paint(color);
        self.drawing.set_stroke(
            Stroke::new(width)
                .with_caps(Cap::Round)
                .with_join(Join::Round),
        );
        self.drawing.stroke_path(path);
    }

    /// Draws only inside `area` until `unclip`.
    pub fn clip(&mut self, area: Rect) {
        self.drawing.push_clip_layer(&area.to_path(TOLERANCE));
    }

    /// The same with any shape.
    pub fn clip_to(&mut self, shape: &impl Shape) {
        self.drawing.push_clip_layer(&shape.to_path(TOLERANCE));
    }

    pub fn unclip(&mut self) {
        self.drawing.pop_layer();
    }

    /// Draws text with its baseline starting at a point.
    pub fn text(&mut self, line: &Line, size: f32, (x, y): (f64, f64), color: Color) {
        self.drawing.set_paint(color);
        self.drawing
            .set_transform(Affine::translate((x.round(), y.round())));
        for run in &line.runs {
            self.drawing
                .glyph_run(&mut self.resources, &run.font)
                .font_size(size)
                .normalized_coords(&run.coordinates)
                .hint(true)
                .fill_glyphs(run.glyphs.iter().copied());
        }
        self.drawing.reset_transform();
    }

    pub fn image(&mut self, image: &Arc<Pixmap>, (x, y): (f64, f64)) {
        let (width, height) = (f64::from(image.width()), f64::from(image.height()));
        let place = Affine::translate((x.round(), y.round()));
        self.drawing.set_transform(place);
        self.drawing.set_paint(Image {
            image: ImageSource::Pixmap(image.clone()),
            sampler: Default::default(),
        });
        self.drawing.fill_rect(&Rect::new(0.0, 0.0, width, height));
        self.drawing.reset_transform();
    }

    /// Draws an image as large as an area.
    pub fn scaled_image(&mut self, image: &Arc<Pixmap>, area: Rect) {
        let (width, height) = (f64::from(image.width()), f64::from(image.height()));
        let scale = Affine::scale_non_uniform(area.width() / width, area.height() / height);
        self.drawing.set_transform(scale.then_translate(area.origin().to_vec2()));
        self.drawing.set_paint(Image {
            image: ImageSource::Pixmap(image.clone()),
            sampler: Default::default(),
        });
        self.drawing.fill_rect(&Rect::new(0.0, 0.0, width, height));
        self.drawing.reset_transform();
    }

    /// Hands the picture to the graphics card.
    pub fn finish(&mut self) {
        self.drawing.flush();
        self.drawing.render(&mut self.pixels, &mut self.resources);
        // Holds on to its largest size otherwise.
        self.drawing.reset();

        let size = (self.pixels.width().into(), self.pixels.height().into());
        let gl = self.window.glow_gl_api();
        upload(&gl, &mut self.picture, size, self.pixels.data_as_u8_slice());
        self.size = size;
    }

    /// Puts pixels straight on the window, given their width, height and RGBA values, as large as an
    /// area of it: its left, top, width and height. The window's context has to be current.
    pub fn put(
        &mut self,
        (width, height, pixels): (u32, u32, &[u8]),
        area: (i32, i32, i32, i32),
    ) {
        let size = (width as i32, height as i32);
        assert_eq!(pixels.len(), width as usize * height as usize * 4);
        upload(&self.window.glow_gl_api(), &mut self.picture, size, pixels);
        self.size = size;
        self.show_in(area);
    }

    /// Fills a part of the window, given its left, top, width and height, without a picture.
    pub fn fill_window(&self, (left, top, width, height): (i32, i32, i32, i32), color: Color) {
        let gl = self.window.glow_gl_api();
        let [red, green, blue, alpha] = color.premultiply().components;
        // OpenGL counts from the bottom.
        let bottom = self.window.size().height as i32 - top - height;
        self.window.prepare_for_rendering();
        // SAFETY: as in `upload`.
        unsafe {
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(left, bottom, width.max(0), height.max(0));
            gl.clear_color(red, green, blue, alpha);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.disable(glow::SCISSOR_TEST);
        }
    }

    /// The picture on the graphics card, for laying it over something. Its first row is at the top.
    pub fn texture(&self) -> Option<glow::Texture> {
        self.picture.map(|(_, texture)| texture)
    }

    /// Its width and height in pixels.
    pub fn picture_size(&self) -> (i32, i32) {
        self.size
    }

    /// Puts the picture on the window, given the place of its top left.
    pub fn show(&self, left: i32, top: i32) {
        self.show_in((left, top, self.size.0, self.size.1));
    }

    /// The same with its size there.
    fn show_in(&self, (left, top, shown_width, shown_height): (i32, i32, i32, i32)) {
        let Some((framebuffer, _)) = self.picture else {
            return;
        };
        let gl = self.window.glow_gl_api();
        let (width, height) = self.size;
        let filter = match (width, height) == (shown_width, shown_height) {
            true => glow::NEAREST,
            false => glow::LINEAR,
        };
        // OpenGL counts from the bottom.
        let top = self.window.size().height as i32 - top;
        self.window.prepare_for_rendering();
        // SAFETY: as in `upload`.
        unsafe {
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
            gl.blit_framebuffer(
                0,
                0,
                width,
                height,
                left,
                top,
                left + shown_width,
                top - shown_height,
                glow::COLOR_BUFFER_BIT,
                filter,
            );
        }
        self.window.prepare_for_rendering();
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        if let Some((framebuffer, texture)) = self.picture.take()
            && self.window.make_current().is_ok()
        {
            let gl = self.window.glow_gl_api();
            // SAFETY: as in `upload`.
            unsafe {
                gl.delete_framebuffer(framebuffer);
                gl.delete_texture(texture);
            }
        }
    }
}

/// Gives the picture on the graphics card these pixels. The context has to be current.
fn upload(
    gl: &glow::Context,
    picture: &mut Option<(glow::Framebuffer, glow::Texture)>,
    (width, height): (i32, i32),
    pixels: &[u8],
) {
    // SAFETY: the context is current on this thread, the names come from it, and the pixels are as
    // many as the size says.
    unsafe {
        let (_, texture) = *picture.get_or_insert_with(|| new_picture(gl));
        gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
        gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            width,
            height,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(pixels)),
        );
        gl.bind_texture(glow::TEXTURE_2D, None);
    }
}

/// # Safety
///
/// The context must be current.
unsafe fn new_picture(gl: &glow::Context) -> (glow::Framebuffer, glow::Texture) {
    // These fail only without a working context, and then nothing can be drawn anyway.
    unsafe {
        let texture = gl.create_texture().expect("a texture");
        let framebuffer = gl.create_framebuffer().expect("a framebuffer");
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        for (parameter, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
            (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, parameter, value as i32);
        }
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_texture_2d(
            glow::READ_FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        (framebuffer, texture)
    }
}
