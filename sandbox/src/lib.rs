//! Starts a process with as few rights as the system can give it, for running web pages.
//!
//! On Linux, see `linux.rs`, and on macOS, `macos.rs`. On Windows, the process gets nothing but the handles that it is given. What holds it:
//!
//! - An app container of its own. It cannot open the user's files, connect to the network, or
//!   open other processes, those of other pages included.
//! - A job. It cannot start programs, and ends with the browser.
//! - Mitigation policies. Among others, the part of the Windows kernel that draws windows, which
//!   most sandbox escapes went through, is switched off.
//!
//! Films and sound are decoded in other such processes, which have the decoders of the system and
//! need a little more for them.

#![cfg(any(windows, target_os = "linux", target_os = "macos"))]

#[cfg(windows)]
mod drivers;
#[cfg(windows)]
mod launch;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod outside;
#[cfg(windows)]
mod socket;

#[cfg(windows)]
pub use drivers::open_vulkan_drivers;
#[cfg(windows)]
pub use launch::{Child, Policy, spawn};
#[cfg(target_os = "linux")]
pub use linux::{Kind, close_inherited, confine, confine_to_drivers};
#[cfg(target_os = "macos")]
pub use macos::{Child, Kind, confine, spawn};
#[cfg(windows)]
pub use outside::{Outside, spawn_outside};
#[cfg(windows)]
pub use socket::{give_socket, take_socket};

use std::fs::File;
use std::io::{PipeWriter, Read, Write};
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, OwnedHandle, RawHandle};
use std::sync::LazyLock;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
};

/// For tests: what page processes report goes to the end of the file that this variable names.
const ERROR_FILE: &str = "SANDERLING_PAGE_ERRORS";

/// Where page processes write what goes wrong, such as errors in the scripts of pages: a file for
/// tests, or else the error output of this process, if it has one.
#[cfg(unix)]
pub fn error_output() -> Option<std::os::fd::BorrowedFd<'static>> {
    use std::os::fd::AsFd;

    static FILE: LazyLock<Option<File>> = LazyLock::new(|| {
        let path = std::env::var_os(ERROR_FILE)?;
        File::options().create(true).append(true).open(path).ok()
    });
    static PIPE: LazyLock<Option<PipeWriter>> = LazyLock::new(pass_errors_on);
    match &*FILE {
        Some(file) => Some(file.as_fd()),
        None => PIPE.as_ref().map(AsFd::as_fd),
    }
}

/// Where page processes write what goes wrong, such as errors in the scripts of pages: a file for
/// tests, or else the error output of this process, if it has one.
#[cfg(windows)]
pub fn error_output() -> Option<RawHandle> {
    static OUTPUT: LazyLock<Option<OwnedHandle>> = LazyLock::new(|| {
        let output: OwnedHandle = match std::env::var_os(ERROR_FILE) {
            Some(path) => {
                let file = File::options().create(true).append(true).open(path).ok()?;
                file.into()
            }
            None => pass_errors_on()?.into(),
        };
        // SAFETY: the handle is open.
        unsafe {
            SetHandleInformation(
                output.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        };
        Some(output)
    });
    OUTPUT.as_ref().map(AsRawHandle::as_raw_handle)
}

/// A pipe for all page processes. They do not get our own error output, because a program that has
/// the handle of a console can also type into it.
fn pass_errors_on() -> Option<PipeWriter> {
    // There is none when the browser was not started from a console or by another program.
    #[cfg(windows)]
    {
        let own = std::io::stderr().as_raw_handle();
        if own.is_null() || own == INVALID_HANDLE_VALUE {
            return None;
        }
    }
    let (reader, writer) = std::io::pipe().ok()?;
    std::thread::Builder::new()
        .name("PageErrors".to_owned())
        .stack_size(128 * 1024)
        .spawn(move || copy_text(reader, std::io::stderr()))
        .ok()?;
    Some(writer)
}

/// Leaves out what could give orders to a console, as a page chooses some of the text.
fn copy_text(mut from: impl Read, mut to: impl Write) {
    let mut bytes = [0; 4096];
    let mut last = 0;
    while let Ok(count @ 1..) = from.read(&mut bytes) {
        let text = &mut bytes[..count];
        for byte in text.iter_mut() {
            // The second kind has two bytes, 0xc2 and one of these.
            let is_order = byte.is_ascii_control() && !matches!(byte, b'\n' | b'\r' | b'\t')
                || last == 0xc2 && matches!(byte, 0x80..=0x9f);
            last = *byte;
            if is_order {
                *byte = b'?';
            }
        }
        // Goes on reading if nobody listens any more, or the pages would have to wait.
        let _ = to.write_all(text);
    }
}

/// Whether a process that this one has started is over. It stays as it is for who waits for it, so
/// the number is still its own.
#[cfg(unix)]
pub fn has_ended(process: u32) -> bool {
    // SAFETY: plain numbers, for which zero is fine, and the call may write them.
    unsafe {
        let mut news: libc::siginfo_t = std::mem::zeroed();
        let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        libc::waitid(libc::P_PID, process as libc::id_t, &mut news, options) == 0
            && news.si_pid() != 0
    }
}

/// For this process, waiting is not rounded up to 15.6 ms. `timeBeginPeriod` does the same, but
/// belongs to a library that needs the window system.
#[cfg(windows)]
pub fn wait_exactly() {
    windows_link::link!("ntdll.dll" "system" fn NtSetTimerResolution(
        wanted: u32,
        set: u8,
        now: *mut u32,
    ) -> i32);
    let mut now = 0;
    // SAFETY: `now` can be written. Times are in units of 100 ns.
    unsafe { NtSetTimerResolution(10_000, 1, &mut now) };
}

#[cfg(test)]
mod tests {
    #[test]
    fn pages_cannot_give_orders_to_a_console() {
        let mut copy = Vec::new();
        super::copy_text(&b"a\x1b[2Jb\x07\xc2\x9b\r\n\tc \xc3\xa9"[..], &mut copy);
        assert_eq!(copy, b"a?[2Jb?\xc2?\r\n\tc \xc3\xa9");
    }
}
