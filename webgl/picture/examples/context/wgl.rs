//! An OpenGL context with a window that never appears.

use std::ffi::{CString, c_void};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{GetDC, HDC, ReleaseDC};
use windows_sys::Win32::Graphics::OpenGL::*;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryA};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub struct Context {
    window: HWND,
    surface: HDC,
    context: HGLRC,
}

impl Context {
    /// Makes a context and makes it current.
    pub fn new() -> Result<Self, String> {
        let failed = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
        let class: Vec<u16> = "SanderlingShareTest\0".encode_utf16().collect();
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
            let index = ChoosePixelFormat(this.surface, &format);
            if index == 0 || SetPixelFormat(this.surface, index, &format) == 0 {
                return Err(failed("SetPixelFormat"));
            }
            this.context = wglCreateContext(this.surface);
            if this.context.is_null() || wglMakeCurrent(this.surface, this.context) == 0 {
                return Err(failed("wglMakeCurrent"));
            }
            Ok(this)
        }
    }

    pub fn load(&self, name: &str) -> *const c_void {
        let Ok(name) = CString::new(name) else {
            return std::ptr::null();
        };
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
