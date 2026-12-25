//! Output on Windows, where the browser has no console of its own.

use sanderling::NAME;
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

/// Lets a browser started from a terminal write there. Leaves output that already goes somewhere,
/// such as to the benchmark, as it is.
pub fn attach() {
    if !has_output() {
        // SAFETY: this takes no pointers. It fails if there is no terminal, which is fine.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

/// Shows an error in a window if no one would see it otherwise.
pub fn show_error(error: &str) {
    if has_output() {
        return;
    }
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (error, title) = (wide(error), wide(NAME));
    // SAFETY: both texts end with a zero and outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            error.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

fn has_output() -> bool {
    // SAFETY: this takes no pointers.
    let handle = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    !handle.is_null() && handle as isize != -1
}
