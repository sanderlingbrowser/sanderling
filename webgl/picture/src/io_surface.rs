//! Pictures in an `IOSurface`, which Metal draws into and OpenGL reads.

use std::ffi::{CStr, c_void};
use std::ptr::NonNull;
use std::sync::atomic::Ordering;

use cgl::{CGLErrorString, CGLGetCurrentContext, CGLTexImageIOSurface2D, kCGLNoError};
use glow::HasContext;
use objc2_core_foundation::{
    CFDictionary, CFNumber, CFRetained, CFString, CFType, kCFTypeDictionaryKeyCallBacks,
    kCFTypeDictionaryValueCallBacks,
};
use objc2_io_surface::{
    IOSurfaceRef, kIOSurfaceBytesPerElement, kIOSurfaceHeight, kIOSurfacePixelFormat,
    kIOSurfaceWidth,
};
use objc2_metal::{
    MTLDevice, MTLPixelFormat, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage,
};
use wgpu::hal;
use wgpu::hal::api::Metal;

use crate::chain::Picture;
use crate::importer::{check, forget_errors, show_as, with_texture};

/// `BGRA`, the one format of four bytes that OpenGL is sure to open. Metal writes red first all
/// the same if the picture is like that, and the texture of OpenGL swaps the two back.
const FORMAT: i32 = i32::from_be_bytes(*b"BGRA");

const UNSIGNED_INT_8_8_8_8_REV: u32 = 0x8367;

/// The memory of a texture, for [`crate::Importer`].
pub struct Export(CFRetained<IOSurfaceRef>);

// SAFETY: an IOSurface may be used from any thread, even from other processes. Its contents are
// only touched by the graphics card, in an order that `Chain` takes care of.
unsafe impl Send for Export {}
// SAFETY: as above.
unsafe impl Sync for Export {}

unsafe extern "C" {
    static mach_task_self_: u32;
    fn mach_port_deallocate(task: u32, port: u32) -> i32;
}

/// A surface on its way to another process: the right to send to a port that stands for it. The
/// system checks what arrives.
pub struct Passport {
    pub port: u32,
}

impl Passport {
    /// The right belongs to whoever takes the port out of this.
    pub fn new(export: &Export, _: Identity) -> Option<Self> {
        let port = export.0.create_mach_port();
        (port != 0).then_some(Self { port })
    }

    pub fn open(self) -> Option<(Export, Identity)> {
        let surface = IOSurfaceRef::lookup_from_mach_port(self.port);
        // SAFETY: the right to send came with this, and nothing else uses it.
        unsafe { mach_port_deallocate(mach_task_self_, self.port) };
        surface.map(|surface| (Export(surface), Identity))
    }
}

/// The system moves surfaces between graphics cards, so it does not matter which one this is.
#[derive(Clone, Copy)]
pub struct Identity;

pub fn identity(device: &wgpu::Device) -> Option<Identity> {
    // SAFETY: nothing is done with the device.
    unsafe { device.as_hal::<Metal>() }.map(|_| Identity)
}

/// The system does not say why it made no surface, and creating textures of wgpu tells soon
/// enough if there is no memory.
pub fn is_out_of_memory(_: &String) -> bool {
    false
}

/// Makes a texture that can be opened elsewhere. `descriptor` has to describe a plain picture in
/// `Rgba8Unorm` or `Bgra8Unorm` with [`crate::chain::USAGES`].
pub fn create(
    device: &wgpu::Device,
    descriptor: &wgpu::TextureDescriptor,
) -> Result<(wgpu::Texture, Export), String> {
    let wgpu::Extent3d { width, height, .. } = descriptor.size;
    let surface = create_surface(width, height).ok_or("no surface")?;
    let texture = {
        // SAFETY: nothing here destroys or outlives the device.
        let hal_device = unsafe { device.as_hal::<Metal>() }.ok_or("no Metal device")?;
        // SAFETY: these are the sides of the surface, and its pixels have four bytes too.
        let raw = unsafe {
            let wanted = MTLTextureDescriptor::new();
            wanted.setTextureType(MTLTextureType::Type2D);
            wanted.setPixelFormat(match descriptor.format {
                wgpu::TextureFormat::Bgra8Unorm => MTLPixelFormat::BGRA8Unorm,
                _ => MTLPixelFormat::RGBA8Unorm,
            });
            wanted.setWidth(width as usize);
            wanted.setHeight(height as usize);
            wanted.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
            hal_device
                .raw_device()
                .newTextureWithDescriptor_iosurface_plane(&wanted, &surface, 0)
        };
        // SAFETY: the texture was made as described.
        unsafe {
            hal::metal::Device::texture_from_raw(
                raw.ok_or("no texture for the surface")?,
                descriptor.format,
                MTLTextureType::Type2D,
                1,
                1,
                hal::CopyExtent {
                    width,
                    height,
                    depth: 1,
                },
                None,
            )
        }
    };
    // SAFETY: the texture is from this device and nothing has used it yet.
    let texture = unsafe {
        device.create_texture_from_hal::<Metal>(
            texture,
            descriptor,
            wgpu::TextureUses::UNINITIALIZED,
            false,
        )
    };
    Ok((texture, Export(surface)))
}

fn create_surface(width: u32, height: u32) -> Option<CFRetained<IOSurfaceRef>> {
    let (width, height) = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
    // SAFETY: the keys are constants of the system, the values are the numbers that they ask for,
    // and the dictionary keeps both alive. Without a number of bytes for each row, the system
    // chooses one that suits all graphics cards.
    unsafe {
        let keys: [&CFString; 4] = [
            kIOSurfaceWidth,
            kIOSurfaceHeight,
            kIOSurfaceBytesPerElement,
            kIOSurfacePixelFormat,
        ];
        let values = [width, height, 4, FORMAT].map(CFNumber::new_i32);
        let mut keys = keys.map(|key| std::ptr::from_ref(key).cast::<c_void>());
        let mut values = values
            .each_ref()
            .map(|value| std::ptr::from_ref::<CFType>(value).cast::<c_void>());
        let properties = CFDictionary::new(
            None,
            keys.as_mut_ptr(),
            values.as_mut_ptr(),
            4,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )?;
        IOSurfaceRef::new(&properties)
    }
}

/// Metal has nothing to hand over. OpenGL sees what is in the surface once the graphics card is
/// done, and `Finishing` waits for that.
pub fn release(_: &wgpu::Device, _: &wgpu::Texture) -> [wgpu::CommandBuffer; 0] {
    []
}

/// A context of OpenGL that can open surfaces.
pub struct Sharing(());

pub struct Imported {
    pub texture: glow::NativeTexture,
}

impl Sharing {
    pub fn new(gl: &glow::Context, _: &dyn Fn(&str) -> *const c_void) -> Result<Self, String> {
        let version = gl.version();
        let can_swap = (version.major, version.minor) >= (3, 3)
            || ["GL_ARB_texture_swizzle", "GL_EXT_texture_swizzle"]
                .iter()
                .any(|&name| gl.supported_extensions().contains(name));
        if can_swap {
            Ok(Self(()))
        } else {
            Err("OpenGL cannot swap the colours of textures".into())
        }
    }

    pub fn check_identity(&self, identity: Option<Identity>) -> Result<(), String> {
        identity
            .map(|Identity| ())
            .ok_or_else(|| "The pictures are not drawn with Metal".into())
    }

    pub fn import(
        &self,
        gl: &glow::Context,
        picture: &Picture,
        export: &Export,
    ) -> Result<Imported, String> {
        forget_errors(gl);
        let [width, height] = picture.size.map(|side| side as i32);
        let mut error = kCGLNoError;
        // SAFETY: the context of `gl` is current, and OpenGL keeps the surface for as long as it
        // has the texture.
        let texture = with_texture(gl, None, || unsafe {
            error = CGLTexImageIOSurface2D(
                CGLGetCurrentContext(),
                glow::TEXTURE_RECTANGLE,
                glow::RGBA,
                width,
                height,
                glow::BGRA,
                UNSIGNED_INT_8_8_8_8_REV,
                NonNull::from(&*export.0).as_ptr().cast(),
                0,
            );
            show_as(gl, !picture.look.blue_first, picture.look.opaque);
        })?;
        let result = if error == kCGLNoError {
            check(gl, "opening a surface")
        } else {
            // SAFETY: the text is a constant of the system.
            let reason = unsafe { CStr::from_ptr(CGLErrorString(error)) };
            Err(format!("opening a surface: {}", reason.to_string_lossy()))
        };
        crate::IMPORTED.fetch_add(1, Ordering::Relaxed);
        let imported = Imported { texture };
        if let Err(error) = result {
            self.delete(gl, imported);
            return Err(error);
        }
        Ok(imported)
    }

    pub fn delete(&self, gl: &glow::Context, imported: Imported) {
        crate::IMPORTED.fetch_sub(1, Ordering::Relaxed);
        // OpenGL itself waits with this until its commands are done with the texture.
        unsafe { gl.delete_texture(imported.texture) };
    }
}
