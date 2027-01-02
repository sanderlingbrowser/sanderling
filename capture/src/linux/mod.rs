//! Linux: cameras through its own interface, sound through PulseAudio (which PipeWire speaks too)
//! or ALSA, screens through X11 or the portal of the desktop.

mod alsa;
mod bus;
mod cameras;
mod library;
mod pipewire;
mod portal;
mod pulse;
mod wake;
mod watch;
mod x11;

pub use cameras::open as open_camera;
pub use watch::watch;

use crate::sound::Blocks;
use crate::{
    Access, Device, Effects, OnEnd, OnPicture, Permission, Problem, Running, Source, SourceKind,
    Wish,
};

pub fn devices() -> Vec<Device> {
    let mut devices = cameras::devices();
    devices.extend(match pulse::devices() {
        Some(devices) => devices,
        None => alsa::devices(),
    });
    devices
}

/// Linux has no such settings. Where a sandbox around the browser forbids something, that shows
/// when it is opened.
pub fn permission(_: Access) -> Permission {
    Permission::Granted
}

pub fn ask(_: Access, on_answer: Box<dyn FnOnce(bool) + Send>) {
    on_answer(true);
}

pub fn open_microphone(
    id: Option<&str>,
    effects: Effects,
    start: impl FnOnce(u16, Effects) -> Blocks,
    on_end: OnEnd,
) -> Result<Running, Problem> {
    // Those of the two have different names.
    if id.is_some_and(alsa::is_id) {
        return alsa::open(id, effects, start, on_end);
    }
    match pulse::open(id) {
        Ok(found) => found.start(effects, start, on_end),
        Err(pulse::Missing::Server) if id.is_none() => alsa::open(id, effects, start, on_end),
        Err(pulse::Missing::Server | pulse::Missing::Device) => Err(Problem::NotFound),
    }
}

/// Under Wayland, X11 shows only some windows, and not the screen.
fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
}

pub fn sources(previews: bool) -> Result<Vec<Source>, Problem> {
    if is_wayland() {
        return Ok(vec![portal::source()]);
    }
    x11::sources(previews)
}

pub fn open_screen(
    id: &str,
    wish: Wish,
    show_cursor: bool,
    on_picture: OnPicture,
    on_end: OnEnd,
) -> Result<(Option<SourceKind>, Running), Problem> {
    if id == portal::ID {
        return portal::open(wish, show_cursor, on_picture, on_end);
    }
    x11::open(id, wish, show_cursor, on_picture, on_end)
}
