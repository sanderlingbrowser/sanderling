//! Starts a process with as few rights as Windows can give it, for running web pages.
//!
//! The process gets nothing but the handles that it is given. What holds it:
//!
//! - An app container of its own. It cannot open the user's files, connect to the network, or
//!   open other processes, those of other pages included.
//! - A job. It cannot start programs, and ends with the browser.
//! - Mitigation policies. Among others, the part of the Windows kernel that draws windows, which
//!   most sandbox escapes went through, is switched off.

#![cfg(windows)]

mod launch;

pub use launch::{Child, Policy, spawn};

use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle, RawHandle};
use std::sync::LazyLock;

use windows_sys::Win32::Foundation::{
    HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
};

/// For tests: what page processes report goes to the end of the file that this variable names.
const ERROR_FILE: &str = "SANDERLING_PAGE_ERRORS";

/// Where page processes write what goes wrong, such as errors in the scripts of pages: a file for
/// tests, or else the error output of this process, if it has one.
pub fn error_output() -> Option<RawHandle> {
    static OUTPUT: LazyLock<Option<OwnedHandle>> = LazyLock::new(|| {
        let output = match std::env::var_os(ERROR_FILE) {
            Some(path) => {
                let file = File::options().create(true).append(true).open(path).ok()?;
                file.into()
            }
            None => pass_errors_on()?,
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
fn pass_errors_on() -> Option<OwnedHandle> {
    // There is none when the browser was not started from a console or by another program.
    let own = std::io::stderr().as_raw_handle();
    if own.is_null() || own == INVALID_HANDLE_VALUE {
        return None;
    }
    let (reader, writer) = std::io::pipe().ok()?;
    std::thread::Builder::new()
        .name("PageErrors".to_owned())
        .stack_size(128 * 1024)
        .spawn(move || copy_text(reader, std::io::stderr()))
        .ok()?;
    Some(writer.into())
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

/// For this process, waiting is not rounded up to 15.6 ms. `timeBeginPeriod` does the same, but
/// belongs to a library that needs the window system.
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
