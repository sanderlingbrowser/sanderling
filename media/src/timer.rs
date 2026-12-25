//! Short waits. Windows wakes programs only every 15.6 ms unless one asks for more, which is
//! too seldom for 60 pictures a second. macOS puts off the end of waits to save power, by up to
//! a tenth of a second for a program that it takes for one in the background.

use crate::remote;

/// While one exists, waits end within about a millisecond of their time.
pub struct Precise {
    /// Not in the process of a page, which always waits like that. What this calls needs the window
    /// system, which is not there.
    #[cfg_attr(not(windows), expect(dead_code))]
    is_needed: bool,
}

impl Precise {
    pub fn new() -> Self {
        let is_needed = remote::host().is_none();
        #[cfg(windows)]
        if is_needed {
            // SAFETY: `drop` takes it back.
            unsafe { windows::Win32::Media::timeBeginPeriod(1) };
        }
        #[cfg(target_os = "macos")]
        // SAFETY: it only changes this thread, which stays as it is then: all are for playing.
        unsafe {
            pthread_set_qos_class_self_np(USER_INTERACTIVE, 0)
        };
        Self { is_needed }
    }
}

#[cfg(target_os = "macos")]
const USER_INTERACTIVE: u32 = 0x21;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn pthread_set_qos_class_self_np(class: u32, priority: i32) -> i32;
}

#[cfg(windows)]
impl Drop for Precise {
    fn drop(&mut self) {
        if self.is_needed {
            // SAFETY: matches the call in `new`.
            unsafe { windows::Win32::Media::timeEndPeriod(1) };
        }
    }
}
