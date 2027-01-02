//! An OpenGL context without any window.

use std::ffi::{CString, c_void};
use std::ptr::null_mut;

use cgl::*;

use super::{Known, Tell};

/// The core profile of OpenGL 3.2 and later. Apple gives the newest one, 4.1.
const PROFILE_3_2_CORE: CGLPixelFormatAttribute = 0x3200;

pub struct Context(CGLContextObj);

unsafe extern "C" {
    fn dlsym(library: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void;
}

/// Looks in everything that is loaded.
const RTLD_DEFAULT: *mut c_void = -2_isize as *mut c_void;

impl Context {
    /// Makes a context and makes it current.
    pub fn new() -> Result<Self, String> {
        let check = |what: &str, error: CGLError| {
            let result = if error == kCGLNoError {
                Ok(())
            } else {
                Err(error)
            };
            result.map_err(|error| format!("{what}: error {error}"))
        };
        let attributes = [
            kCGLPFAOpenGLProfile,
            PROFILE_3_2_CORE,
            kCGLPFAAllowOfflineRenderers,
            0,
        ];
        let (mut format, mut count, mut context) = (null_mut(), 0, null_mut());
        // SAFETY: the list ends with a zero, and what is made is used only if there was no error.
        unsafe {
            let error = CGLChoosePixelFormat(attributes.as_ptr(), &mut format, &mut count);
            check("CGLChoosePixelFormat", error)?;
            let error = CGLCreateContext(format, null_mut(), &mut context);
            CGLReleasePixelFormat(format);
            check("CGLCreateContext", error)?;
            let this = Self(context);
            check("CGLSetCurrentContext", CGLSetCurrentContext(context))?;
            Ok(this)
        }
    }

    pub fn load(&self, name: &str) -> *const c_void {
        let Ok(name) = CString::new(name) else {
            return std::ptr::null();
        };
        // The program is linked with OpenGL, so its functions are already there.
        // SAFETY: the name ends with a zero.
        unsafe { dlsym(RTLD_DEFAULT, name.as_ptr()) }
    }

    /// The driver has no way to be given shaders that it has compiled before.
    pub fn use_shaders(&self, known: Known, tell: Tell) -> Option<(Known, Tell)> {
        Some((known, tell))
    }

    /// Makes it the one that functions of OpenGL work with on this thread.
    pub fn make_current(&self) {
        // SAFETY: the context exists, and only this thread has it.
        let error = unsafe { CGLSetCurrentContext(self.0) };
        if error != kCGLNoError {
            log::error!("CGLSetCurrentContext: error {error}");
        }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: nothing uses it any more.
        unsafe {
            CGLSetCurrentContext(null_mut());
            CGLDestroyContext(self.0);
        }
    }
}
