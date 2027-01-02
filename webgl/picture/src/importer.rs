//! The OpenGL side. How it opens a shared picture depends on the system, see [`crate::system`].

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Weak};

use glow::HasContext;

use crate::chain::{Exporter, Finished, Front, Look, Picture, Shared};
use crate::system::{Imported, Sharing};

/// Whether the textures of [`Importer`] are rectangles, whose places are counted in pixels. The
/// OpenGL of macOS opens shared memory only as such. Copies are of the same kind, because the
/// painter has to know it before there is a picture.
pub const RECTANGLES: bool = cfg!(target_os = "macos");

/// Where the textures are bound, and what to ask for the one that is.
const TARGET: u32 = if RECTANGLES {
    glow::TEXTURE_RECTANGLE
} else {
    glow::TEXTURE_2D
};
const BINDING: u32 = if RECTANGLES {
    glow::TEXTURE_BINDING_RECTANGLE
} else {
    glow::TEXTURE_BINDING_2D
};

/// Nanoseconds to wait for OpenGL to finish with an old picture. Only matters if the graphics
/// card hangs.
const PATIENCE: i32 = 1_000_000_000;

/// Shows pictures of wgpu as OpenGL textures. For one thread and one OpenGL context, which must
/// be current whenever anything here is called. Dropping it is the exception: that only lets go of
/// the pictures, and leaves deleting the textures to the end of the context (or to
/// [`clear`](Self::clear)).
pub struct Importer {
    gl: Arc<glow::Context>,
    sharing: Result<Sharing, String>,
    chains: HashMap<u64, Entry>,
    /// See [`nothing`](Self::nothing).
    nothing: Option<glow::NativeTexture>,
}

/// What OpenGL has of one chain.
struct Entry {
    chain: Weak<Shared>,
    imported: HashMap<u64, Imported>,
    /// The shared picture that is shown.
    current: Option<Held>,
    /// The ones that were shown before, for as long as OpenGL may still read them.
    retired: Vec<Held>,
    copy: Option<Copied>,
    /// Which picture is shown; 0 for none.
    serial: u64,
    /// Whether its first row is the top one.
    upright: bool,
    locks: u32,
}

struct Held {
    picture: u64,
    texture: glow::NativeTexture,
    size: [i32; 2],
    /// Signaled when OpenGL has carried out the commands that read the picture.
    fence: Option<glow::NativeFence>,
}

/// A texture that pictures are copied into.
struct Copied {
    texture: glow::NativeTexture,
    size: [i32; 2],
    look: Look,
}

impl Importer {
    /// `load` finds functions of OpenGL by their name.
    pub fn new(gl: Arc<glow::Context>, load: &dyn Fn(&str) -> *const c_void) -> Self {
        let sharing = Sharing::new(&gl, load);
        if let Err(reason) = &sharing {
            log::info!("{reason}");
        }
        Self {
            gl,
            sharing,
            chains: HashMap::new(),
            nothing: None,
        }
    }

    /// Why this context cannot share pictures with that graphics card, if it is known already.
    pub fn obstacle(&self, exporter: &Exporter) -> Option<String> {
        match &self.sharing {
            Ok(sharing) => sharing.check_identity(exporter.identity()).err(),
            Err(reason) => Some(reason.clone()),
        }
    }

    /// The newest picture and its size. It is not drawn into until [`unlock`](Self::unlock), and
    /// not before OpenGL has carried out the commands given until then. Row 0 of the texture is
    /// row 0 of the wgpu texture. None if there is no picture yet.
    pub fn lock(&mut self, front: &Front) -> Option<(glow::NativeTexture, [i32; 2])> {
        self.clean();
        let chain = &*front.0;
        let entry = self.chains.entry(chain.id).or_insert_with(|| Entry {
            chain: Arc::downgrade(&front.0),
            imported: HashMap::new(),
            current: None,
            retired: Vec::new(),
            copy: None,
            serial: 0,
            upright: false,
            locks: 0,
        });
        if entry.locks == 0
            && let Some(newest) = chain.hold_newest(entry.serial)
        {
            let shared = if chain.origin.copies() {
                false
            } else {
                match entry.share(&self.gl, &self.sharing, chain, &newest) {
                    Ok(()) => true,
                    Err(reason) => {
                        log::warn!("{reason}. From now on pictures of WebGL are copied.");
                        chain.origin.use_copies();
                        false
                    }
                }
            };
            if shared || entry.copy(&self.gl, &self.sharing, chain, &newest.picture) {
                entry.serial = newest.serial;
                entry.upright = newest.picture.look.upright;
            }
        }
        let shown = match (&entry.current, &entry.copy) {
            (Some(held), _) => (held.texture, held.size),
            (None, Some(copy)) => (copy.texture, copy.size),
            (None, None) => return None,
        };
        entry.locks += 1;
        Some(shown)
    }

    /// Copies the newest picture into the framebuffer that is bound for drawing, which is `height`
    /// pixels high, with their upper left corners at the same place. Whether there was one.
    pub fn show(&mut self, front: &Front, height: i32) -> bool {
        let Some((texture, size)) = self.lock(front) else {
            return false;
        };
        let gl = &self.gl;
        // SAFETY: the framebuffer is from this context and is deleted once.
        unsafe {
            let before = gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
            if let Ok(framebuffer) = gl.create_framebuffer() {
                let source = glow::READ_FRAMEBUFFER;
                gl.bind_framebuffer(source, Some(framebuffer));
                let colour = glow::COLOR_ATTACHMENT0;
                gl.framebuffer_texture_2d(source, colour, TARGET, Some(texture), 0);
                gl.disable(glow::SCISSOR_TEST);
                let [right, top] = size;
                let bottom = height - top;
                let (bits, filter) = (glow::COLOR_BUFFER_BIT, glow::NEAREST);
                gl.blit_framebuffer(0, 0, right, top, 0, bottom, right, height, bits, filter);
                gl.bind_framebuffer(source, before);
                gl.delete_framebuffer(framebuffer);
            }
        }
        self.unlock(front);
        true
    }

    /// A see-through texture of one pixel, for a canvas that nothing was drawn in yet. None if
    /// OpenGL has no memory for it.
    pub fn nothing(&mut self) -> Option<glow::NativeTexture> {
        if self.nothing.is_none() {
            self.nothing = upload(&self.gl, None, [1, 1], Look::default(), &[0; 4], 4).ok();
        }
        self.nothing
    }

    /// Call it once for each [`lock`](Self::lock) that returned a picture, after the last command
    /// that reads it.
    pub fn unlock(&mut self, front: &Front) {
        let Some(entry) = self.chains.get_mut(&front.0.id) else {
            return;
        };
        if entry.locks == 0 {
            return;
        }
        entry.locks -= 1;
        if entry.locks == 0
            && let Some(current) = &mut entry.current
        {
            // SAFETY: the fences are from this context and are deleted once.
            unsafe {
                if let Some(old) = current.fence.take() {
                    self.gl.delete_sync(old);
                }
                let fence = self.gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0);
                current.fence = fence.ok().filter(|fence| !fence.0.is_null());
            }
        }
    }

    /// Whether row 0 of the picture that [`lock`](Self::lock) returned is the top one.
    pub fn is_upright(&self, front: &Front) -> bool {
        self.chains
            .get(&front.0.id)
            .is_some_and(|entry| entry.upright)
    }

    /// Deletes what OpenGL has of pictures and chains that are gone. `lock` does this too, so it
    /// is only needed when nothing may be locked for a while, as after a canvas was removed.
    pub fn clean(&mut self) {
        let (gl, sharing) = (&self.gl, &self.sharing);
        self.chains.retain(|_, entry| {
            let Some(chain) = entry.chain.upgrade() else {
                entry.clear(gl, sharing);
                return false;
            };
            entry.retired.retain_mut(|held| {
                let done = held.wait(gl, 0);
                if done {
                    chain.let_go(held.picture);
                }
                !done
            });
            if let Ok(sharing) = sharing {
                let gone = entry.imported.extract_if(|&picture, _| !chain.has(picture));
                gone.for_each(|(_, imported)| sharing.delete(gl, imported));
            }
            true
        });
    }

    /// Deletes everything that this has made in the OpenGL context.
    pub fn clear(&mut self) {
        for (_, mut entry) in self.chains.drain() {
            entry.let_go();
            entry.clear(&self.gl, &self.sharing);
        }
        if let Some(nothing) = self.nothing.take() {
            // SAFETY: the texture is from this context and is deleted once.
            unsafe { self.gl.delete_texture(nothing) };
        }
    }
}

impl Drop for Importer {
    fn drop(&mut self) {
        self.chains.values().for_each(Entry::let_go);
    }
}

impl Entry {
    /// Shows a held picture without copying it.
    fn share(
        &mut self,
        gl: &glow::Context,
        sharing: &Result<Sharing, String>,
        chain: &Shared,
        newest: &Finished,
    ) -> Result<(), String> {
        let sharing = sharing.as_ref().map_err(Clone::clone)?;
        let picture = &newest.picture;
        let texture = match self.imported.get(&picture.id) {
            Some(imported) => {
                let texture = imported.texture;
                // Apple's OpenGL looks for what others have drawn when a texture is bound.
                if RECTANGLES {
                    with_texture(gl, Some(texture), || {})?;
                }
                texture
            }
            None => {
                sharing.check_identity(chain.origin.identity())?;
                let export = picture.export.as_ref().ok_or("The picture is not shared")?;
                let imported = sharing.import(gl, picture, export)?;
                let texture = imported.texture;
                self.imported.insert(picture.id, imported);
                texture
            }
        };
        let shown = Held {
            picture: picture.id,
            texture,
            size: picture.size.map(|side| side as i32),
            fence: None,
        };
        if let Some(old) = self.current.replace(shown) {
            self.retired.push(old);
        }
        // With more than one the chain would run out of pictures to draw into.
        while self.retired.len() > 1 {
            let mut oldest = self.retired.remove(0);
            oldest.wait(gl, PATIENCE);
            chain.let_go(oldest.picture);
        }
        Ok(())
    }

    /// Shows a held picture by copying it through main memory, and lets go of it.
    fn copy(
        &mut self,
        gl: &glow::Context,
        sharing: &Result<Sharing, String>,
        chain: &Shared,
        picture: &Picture,
    ) -> bool {
        let size = picture.size.map(|side| side as i32);
        let mut result = Err("Reading the picture failed".into());
        picture.read(&chain.origin, |bytes, pitch| {
            let like = |copy: &&Copied| copy.size == size && copy.look == picture.look;
            let reuse = self.copy.as_ref().filter(like);
            let texture = reuse.map(|copy| copy.texture);
            result = upload(gl, texture, size, picture.look, bytes, pitch);
        });
        chain.let_go(picture.id);
        let texture = match result {
            Ok(texture) => texture,
            Err(error) => {
                log::error!("Copying a picture to OpenGL failed: {error}");
                return false;
            }
        };
        if let Some(old) = self.copy.replace(Copied {
            texture,
            size,
            look: picture.look,
        }) && old.texture != texture
        {
            unsafe { gl.delete_texture(old.texture) };
        }
        if self.current.is_some() || !self.imported.is_empty() {
            // Until now pictures were shared.
            unsafe { gl.finish() };
            self.let_go();
            self.clear_shared(gl, sharing);
        }
        true
    }

    /// Allows drawing into all pictures again.
    fn let_go(&self) {
        if let Some(chain) = self.chain.upgrade() {
            for held in self.current.iter().chain(&self.retired) {
                chain.let_go(held.picture);
            }
        }
    }

    fn clear_shared(&mut self, gl: &glow::Context, sharing: &Result<Sharing, String>) {
        for held in self
            .current
            .take()
            .into_iter()
            .chain(self.retired.drain(..))
        {
            if let Some(fence) = held.fence {
                unsafe { gl.delete_sync(fence) };
            }
        }
        if let Ok(sharing) = sharing {
            let imported = self.imported.drain();
            imported.for_each(|(_, imported)| sharing.delete(gl, imported));
        }
    }

    fn clear(&mut self, gl: &glow::Context, sharing: &Result<Sharing, String>) {
        self.clear_shared(gl, sharing);
        if let Some(copy) = self.copy.take() {
            unsafe { gl.delete_texture(copy.texture) };
        }
    }
}

impl Held {
    /// Whether OpenGL is done with the picture, after waiting for at most so many nanoseconds.
    fn wait(&mut self, gl: &glow::Context, nanoseconds: i32) -> bool {
        let Some(fence) = self.fence else {
            return true;
        };
        // SAFETY: the fence is from this context and is deleted once.
        unsafe {
            let state = gl.client_wait_sync(fence, glow::SYNC_FLUSH_COMMANDS_BIT, nanoseconds);
            // It may also fail, when the context is lost. Then nothing reads the picture either.
            if state == glow::TIMEOUT_EXPIRED {
                return false;
            }
            gl.delete_sync(fence);
        }
        self.fence = None;
        true
    }
}

/// Binds the texture, or a new one, while `work` runs. Leaves the binding as it was.
pub fn with_texture(
    gl: &glow::Context,
    texture: Option<glow::NativeTexture>,
    work: impl FnOnce(),
) -> Result<glow::NativeTexture, String> {
    unsafe {
        let before = gl.get_parameter_texture(BINDING);
        let bound = match texture {
            Some(texture) => texture,
            None => gl.create_texture()?,
        };
        gl.bind_texture(TARGET, Some(bound));
        if texture.is_none() {
            for (parameter, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(TARGET, parameter, value as i32);
            }
        }
        work();
        gl.bind_texture(TARGET, before);
        Ok(bound)
    }
}

/// What others see when they read the texture that is bound: with red and blue exchanged, and without
/// its transparency. Every OpenGL from 3.3 on can do it.
pub fn show_as(gl: &glow::Context, swapped: bool, opaque: bool) {
    let swaps = [
        (glow::TEXTURE_SWIZZLE_R, glow::BLUE),
        (glow::TEXTURE_SWIZZLE_B, glow::RED),
    ];
    let solid = [(glow::TEXTURE_SWIZZLE_A, glow::ONE)];
    let swaps = swaps.iter().filter(|_| swapped);
    for &(parameter, value) in swaps.chain(solid.iter().filter(|_| opaque)) {
        // SAFETY: this only changes the texture.
        unsafe { gl.tex_parameter_i32(TARGET, parameter, value as i32) };
    }
}

/// Copies a picture into the texture, or into a new one. Leaves the state of OpenGL as it was.
fn upload(
    gl: &glow::Context,
    texture: Option<glow::NativeTexture>,
    [width, height]: [i32; 2],
    look: Look,
    bytes: &[u8],
    pitch: u32,
) -> Result<glow::NativeTexture, String> {
    forget_errors(gl);
    let wanted = [
        (glow::UNPACK_ALIGNMENT, 4),
        (glow::UNPACK_ROW_LENGTH, (pitch / 4) as i32),
        (glow::UNPACK_SKIP_ROWS, 0),
        (glow::UNPACK_SKIP_PIXELS, 0),
    ];
    // SAFETY: `bytes` has `height` rows that are `pitch` bytes apart.
    unsafe {
        let buffer = gl.get_parameter_buffer(glow::PIXEL_UNPACK_BUFFER_BINDING);
        gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
        let before = wanted.map(|(parameter, _)| (parameter, gl.get_parameter_i32(parameter)));
        for (parameter, value) in wanted {
            gl.pixel_store_i32(parameter, value);
        }
        let result = with_texture(gl, texture, || {
            let (target, format, kind) = (TARGET, glow::RGBA, glow::UNSIGNED_BYTE);
            if texture.is_none() {
                let none = glow::PixelUnpackData::Slice(None);
                let internal = glow::RGBA8 as i32;
                gl.tex_image_2d(target, 0, internal, width, height, 0, format, kind, none);
                show_as(gl, look.blue_first, look.opaque);
            }
            let data = glow::PixelUnpackData::Slice(Some(bytes));
            gl.tex_sub_image_2d(target, 0, 0, 0, width, height, format, kind, data);
        });
        for (parameter, value) in before {
            gl.pixel_store_i32(parameter, value);
        }
        gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, buffer);
        let uploaded = result?;
        if let Err(error) = check(gl, "uploading") {
            if texture.is_none() {
                gl.delete_texture(uploaded);
            }
            return Err(error);
        }
        Ok(uploaded)
    }
}

/// Clears errors that others have left. A lost context reports them without end.
pub fn forget_errors(gl: &glow::Context) {
    for _ in 0..16 {
        if unsafe { gl.get_error() } == glow::NO_ERROR {
            return;
        }
    }
}

pub fn check(gl: &glow::Context, what: &str) -> Result<(), String> {
    match unsafe { gl.get_error() } {
        glow::NO_ERROR => Ok(()),
        error => Err(format!("OpenGL error {error:#x} when {what}")),
    }
}
