//! Opens memory of Vulkan in OpenGL (`GL_EXT_memory_object`).

use std::ffi::c_void;
use std::sync::atomic::Ordering;

use glow::HasContext;

use crate::chain::Picture;
use crate::importer::{check, forget_errors, show_as, with_texture};
use crate::vulkan::{Export, Identity};

// From GL_EXT_memory_object and its companions.
const DEDICATED_MEMORY_OBJECT: u32 = 0x9581;
#[cfg(unix)]
const HANDLE_TYPE_OPAQUE_FD: u32 = 0x9586;
#[cfg(windows)]
const HANDLE_TYPE_OPAQUE_WIN32: u32 = 0x9587;
const NUM_DEVICE_UUIDS: u32 = 0x9596;
const DEVICE_UUID: u32 = 0x9597;
const DRIVER_UUID: u32 = 0x9598;

macro_rules! functions {
    ($($field:ident: $name:literal ($($argument:ty),*);)*) => {
        /// What glow does not know.
        struct Functions { $($field: unsafe extern "system" fn($($argument),*),)* }

        impl Functions {
            fn load(load: &dyn Fn(&str) -> *const c_void) -> Option<Self> {
                Some(Self { $($field: {
                    let address = load($name);
                    // SAFETY: the specification gives the function this signature.
                    unsafe {
                        std::mem::transmute::<
                            *const c_void,
                            Option<unsafe extern "system" fn($($argument),*)>,
                        >(address)
                    }?
                },)* })
            }
        }
    };
}

functions! {
    create_memory: "glCreateMemoryObjectsEXT" (i32, *mut u32);
    delete_memory: "glDeleteMemoryObjectsEXT" (i32, *const u32);
    memory_parameter: "glMemoryObjectParameterivEXT" (u32, u32, *const i32);
    storage: "glTexStorageMem2DEXT" (u32, i32, u32, i32, i32, u32, u64);
    get_bytes: "glGetUnsignedBytevEXT" (u32, *mut u8);
    get_indexed_bytes: "glGetUnsignedBytei_vEXT" (u32, u32, *mut u8);
}

#[cfg(unix)]
type ImportMemory = unsafe extern "system" fn(u32, u64, u32, i32);
#[cfg(windows)]
type ImportMemory = unsafe extern "system" fn(u32, u64, u32, *mut c_void);

pub struct Sharing {
    functions: Functions,
    import: ImportMemory,
    /// One for each graphics card that this context may use.
    identities: Vec<Identity>,
}

impl Sharing {
    pub fn new(gl: &glow::Context, load: &dyn Fn(&str) -> *const c_void) -> Result<Self, String> {
        #[cfg(unix)]
        let (extension, import) = ("GL_EXT_memory_object_fd", "glImportMemoryFdEXT");
        #[cfg(windows)]
        let (extension, import) = ("GL_EXT_memory_object_win32", "glImportMemoryWin32HandleEXT");
        for extension in ["GL_EXT_memory_object", extension] {
            if !gl.supported_extensions().contains(extension) {
                return Err(format!("OpenGL does not have {extension}"));
            }
        }
        // SAFETY: the specification gives the function this signature.
        let import =
            unsafe { std::mem::transmute::<*const c_void, Option<ImportMemory>>(load(import)) };
        let (Some(functions), Some(import)) = (Functions::load(load), import) else {
            return Err("OpenGL lacks functions of GL_EXT_memory_object".into());
        };
        forget_errors(gl);
        let mut driver = [0; 16];
        let count = unsafe {
            (functions.get_bytes)(DRIVER_UUID, driver.as_mut_ptr());
            gl.get_parameter_i32(NUM_DEVICE_UUIDS)
        };
        let identities = (0..count.clamp(0, 64) as u32)
            .map(|index| {
                let mut device = [0; 16];
                unsafe { (functions.get_indexed_bytes)(DEVICE_UUID, index, device.as_mut_ptr()) };
                Identity { device, driver }
            })
            .collect();
        check(gl, "asking for the graphics card")?;
        Ok(Self {
            functions,
            import,
            identities,
        })
    }

    pub fn check_identity(&self, identity: Option<Identity>) -> Result<(), String> {
        match identity {
            Some(identity) if self.identities.contains(&identity) => Ok(()),
            identity => Err(format!(
                "OpenGL and Vulkan use different graphics cards or drivers: {:x?} and {identity:x?}",
                self.identities
            )),
        }
    }

    pub fn import(
        &self,
        gl: &glow::Context,
        picture: &Picture,
        export: &Export,
    ) -> Result<Imported, String> {
        forget_errors(gl);
        #[cfg(unix)]
        let handle = {
            // OpenGL takes the descriptor and closes it.
            let copy = export.handle.try_clone();
            std::os::fd::IntoRawFd::into_raw_fd(copy.map_err(|error| error.to_string())?)
        };
        let [width, height] = picture.size.map(|side| side as i32);
        let functions = &self.functions;
        // SAFETY: the memory was exported with these parameters, for an image like this one.
        unsafe {
            let mut memory = 0;
            (functions.create_memory)(1, &mut memory);
            if export.dedicated {
                (functions.memory_parameter)(memory, DEDICATED_MEMORY_OBJECT, &1);
            }
            #[cfg(unix)]
            (self.import)(memory, export.bytes, HANDLE_TYPE_OPAQUE_FD, handle);
            #[cfg(windows)]
            (self.import)(
                memory,
                export.bytes,
                HANDLE_TYPE_OPAQUE_WIN32,
                std::os::windows::io::AsRawHandle::as_raw_handle(&export.handle),
            );
            if let Err(error) = check(gl, "importing memory") {
                // Mesa has closed the descriptor even then, others may not have. Sharing is not
                // tried again after this, so one that stays open does no harm.
                (functions.delete_memory)(1, &memory);
                return Err(error);
            }
            let texture = with_texture(gl, None, || {
                (functions.storage)(glow::TEXTURE_2D, 1, glow::RGBA8, width, height, memory, 0);
                // Pictures with blue first are in memory for red first too.
                show_as(gl, picture.look.blue_first, picture.look.opaque);
            })
            .inspect_err(|_| (functions.delete_memory)(1, &memory))?;
            crate::IMPORTED.fetch_add(1, Ordering::Relaxed);
            let imported = Imported { texture, memory };
            if let Err(error) = check(gl, "making a texture of imported memory") {
                self.delete(gl, imported);
                return Err(error);
            }
            Ok(imported)
        }
    }

    pub fn delete(&self, gl: &glow::Context, imported: Imported) {
        crate::IMPORTED.fetch_sub(1, Ordering::Relaxed);
        // OpenGL itself waits with this until its commands are done with the texture.
        unsafe {
            gl.delete_texture(imported.texture);
            (self.functions.delete_memory)(1, &imported.memory);
        }
    }
}

pub struct Imported {
    pub texture: glow::NativeTexture,
    memory: u32,
}
