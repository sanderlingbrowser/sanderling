//! Hearing of devices that come and go.

use std::ffi::OsStr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::sync::Arc;
use std::time::Duration;

use super::pulse;
use super::wake::{Sleeper, Thread, Woken};
use crate::Running;

pub fn watch(on_change: Box<dyn Fn() + Send + Sync>) -> Option<Running> {
    let on_change: Arc<dyn Fn() + Send + Sync> = on_change.into();
    let also = on_change.clone();
    let changes = pulse::changes(Box::new(move || also()));
    let has_server = changes.is_some();
    let thread = Thread::new("Device changes", move |sleeper| {
        if let Some(file) = open(has_server) {
            run(&sleeper, &file, &*on_change);
        }
    });
    Some(Box::new((changes, thread.ok())))
}

/// Cameras are files in `/dev`, and so are microphones, which only matter without a server.
fn open(has_server: bool) -> Option<OwnedFd> {
    // SAFETY: the file is new and checked, and the names end with a zero.
    unsafe {
        let file = libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK);
        if file < 0 {
            return None;
        }
        let file = OwnedFd::from_raw_fd(file);
        let changes = libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB;
        libc::inotify_add_watch(file.as_raw_fd(), c"/dev".as_ptr(), changes);
        if !has_server {
            libc::inotify_add_watch(file.as_raw_fd(), c"/dev/snd".as_ptr(), changes);
        }
        Some(file)
    }
}

/// Files of one device come one after the other, and their good names last.
const PAUSE: Duration = Duration::from_millis(300);

fn run(sleeper: &Sleeper, file: &OwnedFd, on_change: &dyn Fn()) {
    let mut has_changed = false;
    loop {
        match sleeper.wait(file.as_raw_fd(), has_changed.then_some(PAUSE)) {
            Woken::Stopped => return,
            Woken::Ready => match read(file.as_raw_fd()) {
                Some(is_device) => has_changed |= is_device,
                None => return,
            },
            Woken::TimedOut => {
                has_changed = false;
                on_change();
            }
        }
    }
}

/// Whether a device was among the changes. None if there will be no more.
fn read(file: RawFd) -> Option<bool> {
    let mut data = [0u8; 4096];
    // SAFETY: there is room for as much as asked for.
    let count = unsafe { libc::read(file, data.as_mut_ptr().cast(), data.len()) };
    let mut data = data.get(..usize::try_from(count).ok()?)?;
    let mut is_device = false;
    // Four numbers, of which the last is the length of the name that follows.
    while let Some((head, rest)) = data.split_at_checked(16) {
        let length = u32::from_ne_bytes([head[12], head[13], head[14], head[15]]) as usize;
        let name = rest.get(..length)?;
        let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
        let name = OsStr::from_bytes(name).to_string_lossy();
        let names = ["video", "v4l", "pcm", "snd"];
        is_device |= names.iter().any(|start| name.starts_with(start));
        data = &rest[length..];
    }
    Some(is_device)
}
