//! An OpenGL context without any window.

use std::ffi::c_void;

use khronos_egl as egl;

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

    pub fn load(&self, name: &str) -> *const c_void {
        match self.egl.get_proc_address(name) {
            Some(function) => function as *const c_void,
            None => std::ptr::null(),
        }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
    }
}
