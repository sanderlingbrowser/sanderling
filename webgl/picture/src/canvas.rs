//! Pictures that OpenGL draws, for a painter in another process.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;

use glow::HasContext;

use crate::chain::{Chain, Copied, Exporter, Front, Look, new_id};
use crate::elsewhere::{Memory, Sent};
use crate::importer::RECTANGLES;
use crate::system::{Imported, Sharing};

/// Lets OpenGL draw into the pictures of a [`Chain`]. For one thread and one context, which must be
/// current whenever anything here is called.
pub struct Canvas {
    gl: Arc<glow::Context>,
    /// None if the pictures are copied through main memory.
    shared: Option<SharedPictures>,
    /// The picture that is copied, with its size and its number.
    copied: Option<(glow::NativeFramebuffer, glow::NativeRenderbuffer, [u32; 2])>,
    copied_id: u64,
    depth: Option<(glow::NativeRenderbuffer, [u32; 2])>,
    /// What is bound between pictures, so that nothing changes one that is finished.
    nowhere: glow::NativeFramebuffer,
}

/// Pictures that the painter opens without a copy.
struct SharedPictures {
    sharing: Sharing,
    exporter: Exporter,
    chain: Chain,
    targets: HashMap<u64, Target>,
}

struct Target {
    imported: Imported,
    framebuffer: glow::NativeFramebuffer,
}

impl Canvas {
    /// Shares the pictures if this context can open the memory of one of these graphics cards.
    /// Otherwise they are copied.
    pub fn new(
        gl: Arc<glow::Context>,
        load: &dyn Fn(&str) -> *const c_void,
        exporters: Vec<Exporter>,
    ) -> Result<Self, String> {
        // Without a graphics card, Apple's OpenGL draws into surfaces, but shows others what was in
        // them the first time.
        // SAFETY: the context is current.
        let renderer = unsafe { gl.get_parameter_string(glow::RENDERER) };
        let can_share = !(cfg!(target_os = "macos") && renderer.contains("Software"));
        let mut shared = None;
        for exporter in exporters.into_iter().filter(|_| can_share) {
            match SharedPictures::new(&gl, load, exporter) {
                Ok(pictures) => {
                    shared = Some(pictures);
                    break;
                }
                Err(reason) => log::info!("{reason}"),
            }
        }
        // SAFETY: the objects stay until the context goes.
        let nowhere = unsafe {
            let (buffer, colour) = (glow::RENDERBUFFER, gl.create_renderbuffer()?);
            gl.bind_renderbuffer(buffer, Some(colour));
            gl.renderbuffer_storage(buffer, glow::RGBA8, 16, 16);
            gl.bind_renderbuffer(buffer, None);
            let nowhere = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(nowhere));
            let place = glow::COLOR_ATTACHMENT0;
            gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, place, buffer, Some(colour));
            nowhere
        };
        Ok(Self {
            nowhere,
            shared,
            copied: None,
            copied_id: new_id(),
            depth: None,
            gl,
        })
    }

    /// The shared pictures, for what the painter says about them.
    pub fn front(&self) -> Option<Front> {
        self.shared.as_ref().map(|shared| shared.chain.front())
    }

    /// Binds a framebuffer with room for a picture of this size, whose old contents are undefined.
    /// None if the painter still has all pictures.
    pub fn begin(&mut self, size: [u32; 2]) -> Result<Option<glow::NativeFramebuffer>, String> {
        if let Some(shared) = &mut self.shared
            && shared.exporter.copies()
        {
            shared.clean(&self.gl, true);
            self.shared = None;
        }
        let gl = &self.gl;
        // SAFETY: all objects are from this context, and each is deleted once.
        unsafe {
            let shared = self.shared.as_mut().map(|shared| shared.begin(gl, size));
            let framebuffer = match shared {
                Some(Ok(Some(framebuffer))) => framebuffer,
                Some(Ok(None)) => return Ok(None),
                Some(Err(reason)) => {
                    log::warn!("{reason}. From now on pages are copied.");
                    if let Some(mut shared) = self.shared.take() {
                        shared.clean(gl, true);
                    }
                    Self::begin_copy(gl, &mut self.copied, size)?
                }
                None => Self::begin_copy(gl, &mut self.copied, size)?,
            };
            if self.depth.is_none_or(|(_, before)| before != size) {
                if let Some((old, _)) = self.depth.take() {
                    gl.delete_renderbuffer(old);
                }
                let depth = gl.create_renderbuffer()?;
                gl.bind_renderbuffer(glow::RENDERBUFFER, Some(depth));
                let [width, height] = size.map(|side| side as i32);
                gl.renderbuffer_storage(glow::RENDERBUFFER, glow::DEPTH_COMPONENT24, width, height);
                gl.bind_renderbuffer(glow::RENDERBUFFER, None);
                self.depth = Some((depth, size));
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_renderbuffer(
                glow::FRAMEBUFFER,
                glow::DEPTH_ATTACHMENT,
                glow::RENDERBUFFER,
                self.depth.map(|(depth, _)| depth),
            );
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                return Err(format!("OpenGL cannot draw into pictures ({status:#x})"));
            }
            Ok(Some(framebuffer))
        }
    }

    /// Waits until OpenGL has drawn the picture of [`begin`](Self::begin), and gets it ready to be
    /// sent.
    pub fn end(&mut self) -> Option<Sent> {
        let gl = &self.gl;
        let Some(shared) = &mut self.shared else {
            let (framebuffer, _, size) = self.copied?;
            let sent = Self::copy(gl, framebuffer, size, self.copied_id);
            // SAFETY: the framebuffer is from this context.
            unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.nowhere)) };
            return Some(sent);
        };
        // SAFETY: nothing is handed over.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.nowhere));
            gl.finish();
        }
        shared.chain.publish_from_opengl()
    }

    unsafe fn begin_copy(
        gl: &glow::Context,
        copied: &mut Option<(glow::NativeFramebuffer, glow::NativeRenderbuffer, [u32; 2])>,
        size: [u32; 2],
    ) -> Result<glow::NativeFramebuffer, String> {
        if let Some((framebuffer, _, before)) = copied
            && *before == size
        {
            return Ok(*framebuffer);
        }
        // SAFETY: as in `begin`.
        unsafe {
            if let Some((framebuffer, colour, _)) = copied.take() {
                gl.delete_framebuffer(framebuffer);
                gl.delete_renderbuffer(colour);
            }
            let (framebuffer, colour) = (gl.create_framebuffer()?, gl.create_renderbuffer()?);
            *copied = Some((framebuffer, colour, size));
            let [width, height] = size.map(|side| side as i32);
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(colour));
            gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, width, height);
            gl.bind_renderbuffer(glow::RENDERBUFFER, None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            let (place, kind) = (glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER);
            gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, place, kind, Some(colour));
            Ok(framebuffer)
        }
    }

    fn copy(
        gl: &glow::Context,
        framebuffer: glow::NativeFramebuffer,
        size: [u32; 2],
        id: u64,
    ) -> Sent {
        let pitch = size[0] * 4;
        let mut bytes = vec![0; pitch as usize * size[1] as usize];
        let [width, height] = size.map(|side| side as i32);
        let into = glow::PixelPackData::Slice(Some(&mut bytes));
        // SAFETY: the pixels have room, and rows of whole pixels need no padding.
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(framebuffer));
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            gl.read_pixels(0, 0, width, height, glow::RGBA, glow::UNSIGNED_BYTE, into);
        }
        let bytes = Box::new(bytes);
        let memory = Memory::Copied(Copied { bytes, pitch });
        Sent { picture: id, size, look: Look::default(), memory, alive: vec![id] }
    }
}

impl SharedPictures {
    fn new(
        gl: &glow::Context,
        load: &dyn Fn(&str) -> *const c_void,
        exporter: Exporter,
    ) -> Result<Self, String> {
        let sharing = Sharing::new(gl, load)?;
        sharing.check_identity(exporter.identity())?;
        if exporter.copies() {
            return Err("The graphics driver cannot export pictures".into());
        }
        let chain = Chain::new(&exporter);
        Ok(Self { sharing, exporter, chain, targets: HashMap::new() })
    }

    /// A framebuffer with the next picture. The context has to be current.
    unsafe fn begin(
        &mut self,
        gl: &glow::Context,
        size: [u32; 2],
    ) -> Result<Option<glow::NativeFramebuffer>, String> {
        self.clean(gl, false);
        if self.chain.next(size).is_none() {
            return Ok(None);
        }
        let picture = self.chain.drawing().ok_or("There is no picture")?;
        // SAFETY: as in `Canvas::begin`.
        unsafe {
            let framebuffer = match self.targets.get(&picture.id) {
                Some(target) => target.framebuffer,
                None => {
                    if !self.exporter.give_to_opengl(&picture) {
                        return Err("Vulkan could not hand over a picture".into());
                    }
                    let export = picture.export.as_ref().ok_or("The picture is not shared")?;
                    let imported = self.sharing.import(gl, &picture, export)?;
                    let framebuffer = gl.create_framebuffer()?;
                    self.targets.insert(picture.id, Target { imported, framebuffer });
                    framebuffer
                }
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            let target = if RECTANGLES { glow::TEXTURE_RECTANGLE } else { glow::TEXTURE_2D };
            let texture = self.targets[&picture.id].imported.texture;
            let colour = glow::COLOR_ATTACHMENT0;
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, colour, target, Some(texture), 0);
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                return Err(format!("OpenGL cannot draw into shared pictures ({status:#x})"));
            }
            Ok(Some(framebuffer))
        }
    }

    /// Deletes what OpenGL has of pictures that are gone, or of all.
    fn clean(&mut self, gl: &glow::Context, all: bool) {
        let front = self.chain.front();
        let gone = self.targets.extract_if(|&picture, _| all || !front.0.has(picture));
        for (_, target) in gone.collect::<Vec<_>>() {
            self.delete(gl, target);
        }
    }

    fn delete(&self, gl: &glow::Context, target: Target) {
        // SAFETY: it is from this context, and nobody else has it.
        unsafe { gl.delete_framebuffer(target.framebuffer) };
        self.sharing.delete(gl, target.imported);
    }
}
