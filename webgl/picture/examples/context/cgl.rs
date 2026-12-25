//! An OpenGL context without any window.

use std::ffi::{CString, c_void};
use std::ptr::null_mut;

use cgl::*;

/// The core profile of OpenGL 3.2 and later. Apple gives the newest one, 4.1.
const PROFILE_3_2_CORE: CGLPixelFormatAttribute = 0x3200;

pub struct Context(CGLContextObj);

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
        unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        unsafe {
            CGLSetCurrentContext(null_mut());
            CGLDestroyContext(self.0);
        }
    }
}
