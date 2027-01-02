//! An OpenGL context without any surface.

use std::ffi::c_void;

use khronos_egl as egl;
use parking_lot::Mutex;

use super::{Known, Tell};

type Egl = egl::DynamicInstance<egl::EGL1_5>;

const PLATFORM_SURFACELESS: egl::Enum = 0x31DD;

pub struct Context {
    egl: Egl,
    display: egl::Display,
    context: egl::Context,
}

impl Context {
    /// Makes a context and makes it current.
    pub fn new() -> Result<Self, String> {
        let error = |error: egl::Error| error.to_string();
        unsafe {
            let egl = Egl::load_required().map_err(|error| error.to_string())?;
            let display = egl
                .get_platform_display(
                    PLATFORM_SURFACELESS,
                    std::ptr::null_mut(),
                    &[egl::ATTRIB_NONE],
                )
                .map_err(error)?;
            egl.initialize(display).map_err(error)?;
            egl.bind_api(egl::OPENGL_API).map_err(error)?;
            let config = egl
                .choose_first_config(
                    display,
                    &[
                        egl::SURFACE_TYPE,
                        egl::PBUFFER_BIT,
                        egl::RENDERABLE_TYPE,
                        egl::OPENGL_BIT,
                        egl::NONE,
                    ],
                )
                .map_err(error)?
                .ok_or("no EGL configuration")?;
            let attributes = [
                egl::CONTEXT_MAJOR_VERSION,
                3,
                egl::CONTEXT_MINOR_VERSION,
                3,
                egl::NONE,
            ];
            let context = egl
                .create_context(display, config, None, &attributes)
                .map_err(error)?;
            egl.make_current(display, None, None, Some(context))
                .map_err(error)?;
            Ok(Self {
                egl,
                display,
                context,
            })
        }
    }

    /// Makes it the one that functions of OpenGL work with on this thread.
    pub fn make_current(&self) {
        let context = Some(self.context);
        if let Err(error) = self.egl.make_current(self.display, None, None, context) {
            log::error!("EGL: {error}");
        }
    }

    pub fn load(&self, name: &str) -> *const c_void {
        match self.egl.get_proc_address(name) {
            Some(function) => function as *const c_void,
            None => std::ptr::null(),
        }
    }
}

/// The compiled shaders of all contexts of this process.
static SHADERS: Mutex<Option<(Known, Tell)>> = Mutex::new(None);

unsafe extern "C" fn keep(key: *const c_void, key_size: isize, value: *const c_void, size: isize) {
    let (Ok(key_size), Ok(size)) = (usize::try_from(key_size), usize::try_from(size)) else {
        return;
    };
    // SAFETY: the driver passes what it says.
    let (key, value) = unsafe {
        let key = std::slice::from_raw_parts(key.cast::<u8>(), key_size);
        (key, std::slice::from_raw_parts(value.cast::<u8>(), size))
    };
    if let Some((known, tell)) = &mut *SHADERS.lock() {
        tell(key, value);
        known.insert(key.into(), value.into());
    }
}

unsafe extern "C" fn find(
    key: *const c_void,
    key_size: isize,
    value: *mut c_void,
    size: isize,
) -> isize {
    let Ok(key_size) = usize::try_from(key_size) else {
        return 0;
    };
    // SAFETY: the driver passes what it says.
    let key = unsafe { std::slice::from_raw_parts(key.cast::<u8>(), key_size) };
    let shaders = SHADERS.lock();
    let Some(found) = shaders.as_ref().and_then(|(known, _)| known.get(key)) else {
        return 0;
    };
    // If there is too little room, it asks again with more.
    if usize::try_from(size).is_ok_and(|size| size >= found.len()) {
        // SAFETY: there is room for it.
        unsafe { value.cast::<u8>().copy_from_nonoverlapping(found.as_ptr(), found.len()) };
    }
    found.len() as isize
}

impl Context {
    /// Gives the driver the shaders that it has compiled before, as it cannot open files itself.
    /// `tell` gets new ones, to keep them. Drivers without `EGL_ANDROID_blob_cache` cannot use them,
    /// and then both come back.
    pub fn use_shaders(&self, known: Known, tell: Tell) -> Option<(Known, Tell)> {
        type Keep = unsafe extern "C" fn(*const c_void, isize, *const c_void, isize);
        type Find = unsafe extern "C" fn(*const c_void, isize, *mut c_void, isize) -> isize;
        type SetFunctions = unsafe extern "C" fn(*mut c_void, Keep, Find);

        let has = self
            .egl
            .query_string(Some(self.display), egl::EXTENSIONS)
            .is_ok_and(|all| all.to_string_lossy().contains("EGL_ANDROID_blob_cache"));
        let function = self.egl.get_proc_address("eglSetBlobCacheFuncsANDROID");
        let (true, Some(function)) = (has, function) else {
            return Some((known, tell));
        };
        let is_first = SHADERS.lock().replace((known, tell)).is_none();
        if is_first {
            // SAFETY: the extension gives the function this signature, and the functions stay.
            unsafe {
                let set = std::mem::transmute::<extern "system" fn(), SetFunctions>(function);
                set(self.display.as_ptr(), keep, find);
            }
        }
        None
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
    }
}
