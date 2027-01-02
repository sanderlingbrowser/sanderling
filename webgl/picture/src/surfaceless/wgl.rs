//! An OpenGL context with a window that never appears.

use std::ffi::{CString, c_void};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{GetDC, HDC, ReleaseDC};
use windows_sys::Win32::Graphics::OpenGL::*;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryA};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{Known, Tell};

pub struct Context {
    window: HWND,
    surface: HDC,
    context: HGLRC,
}

/// From `WGL_ARB_create_context`.
const MAJOR_VERSION: i32 = 0x2091;
const MINOR_VERSION: i32 = 0x2092;
const PROFILE_MASK: i32 = 0x9126;
const CORE_PROFILE: i32 = 1;

impl Context {
    /// Changes to a context with what pages need. Only one that exists can tell how to make it.
    /// Without a driver, Windows has OpenGL 1.1.
    unsafe fn use_core(&mut self) -> Result<(), String> {
        type Create = unsafe extern "system" fn(HDC, HGLRC, *const i32) -> HGLRC;
        // SAFETY: the function has this signature, and the list ends with a zero.
        unsafe {
            let create = wglGetProcAddress(c"wglCreateContextAttribsARB".as_ptr().cast())
                .ok_or("There is no driver for OpenGL")?;
            let create = std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(create);
            let wanted =
                [MAJOR_VERSION, 3, MINOR_VERSION, 2, PROFILE_MASK, CORE_PROFILE, 0];
            let core = create(self.surface, std::ptr::null_mut(), wanted.as_ptr());
            if core.is_null() {
                return Err("The driver does not have OpenGL 3.2".into());
            }
            let old = std::mem::replace(&mut self.context, core);
            if wglMakeCurrent(self.surface, core) == 0 {
                let error = std::io::Error::last_os_error();
                return Err(format!("wglMakeCurrent with OpenGL 3.2: {error}"));
            }
            wglDeleteContext(old);
        }
        Ok(())
    }

    /// Makes a context and makes it current.
    pub fn new() -> Result<Self, String> {
        let failed = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
        let class: Vec<u16> = "SanderlingPages\0".encode_utf16().collect();
        // SAFETY: all strings end with a zero, and what is made is checked before it is used.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let description = WNDCLASSW {
                style: CS_OWNDC,
                lpfnWndProc: Some(DefWindowProcW),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            // Fails harmlessly the second time.
            RegisterClassW(&description);
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP,
                0,
                0,
                16,
                16,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            if window.is_null() {
                return Err(failed("CreateWindowExW"));
            }
            let mut this = Self {
                window,
                surface: GetDC(window),
                context: std::ptr::null_mut(),
            };
            let format = PIXELFORMATDESCRIPTOR {
                nSize: size_of::<PIXELFORMATDESCRIPTOR>() as u16,
                nVersion: 1,
                dwFlags: PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER,
                iPixelType: PFD_TYPE_RGBA,
                cColorBits: 32,
                ..std::mem::zeroed()
            };
            // Stays loaded. The program only loads it when it first uses it, and until then the
            // functions here load it for as long as they run: the format would be gone after that.
            LoadLibraryA(c"opengl32.dll".as_ptr().cast());
            let index = ChoosePixelFormat(this.surface, &format);
            if index == 0 || SetPixelFormat(this.surface, index, &format) == 0 {
                return Err(failed("SetPixelFormat"));
            }
            this.context = wglCreateContext(this.surface);
            if this.context.is_null() {
                return Err(failed("wglCreateContext"));
            }
            if wglMakeCurrent(this.surface, this.context) == 0 {
                return Err(failed("wglMakeCurrent"));
            }
            this.use_core()?;
            Ok(this)
        }
    }

    /// The driver has no way to be given shaders that it has compiled before.
    pub fn use_shaders(&self, known: Known, tell: Tell) -> Option<(Known, Tell)> {
        Some((known, tell))
    }

    /// Makes it the one that functions of OpenGL work with on this thread.
    pub fn make_current(&self) {
        // SAFETY: both exist, and only this thread has them.
        if unsafe { wglMakeCurrent(self.surface, self.context) } == 0 {
            log::error!("wglMakeCurrent: {}", std::io::Error::last_os_error());
        }
    }

    pub fn load(&self, name: &str) -> *const c_void {
        let Ok(name) = CString::new(name) else {
            return std::ptr::null();
        };
        // SAFETY: the names end with a zero, and a context is current.
        unsafe {
            // Only functions that are newer than OpenGL 1.1 come from the driver. For others some
            // drivers answer with small numbers instead of null.
            if let Some(function) = wglGetProcAddress(name.as_ptr().cast())
                && !(-1..=3).contains(&(function as usize as isize))
            {
                return function as *const c_void;
            }
            let library = LoadLibraryA(c"opengl32.dll".as_ptr().cast());
            match GetProcAddress(library, name.as_ptr().cast()) {
                Some(function) => function as *const c_void,
                None => std::ptr::null(),
            }
        }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: nothing uses them any more.
        unsafe {
            wglMakeCurrent(std::ptr::null_mut(), std::ptr::null_mut());
            if !self.context.is_null() {
                wglDeleteContext(self.context);
            }
            ReleaseDC(self.window, self.surface);
            DestroyWindow(self.window);
        }
    }
}
