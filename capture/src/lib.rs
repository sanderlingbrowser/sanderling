//! Cameras, microphones, screens and windows, and the names of speakers.
//!
//! This runs in the browser's own process and asks nobody: whether a page may see or hear
//! anything has to be settled before something is opened here. [`devices`] opens nothing.
//!
//! What is open is a value, and dropping it stops the device before `drop` returns. For that it
//! waits for a call of `on_picture`, `on_sound` or `on_end` that is under way, so it must not be
//! dropped from within one.
//!
//! With `SANDERLING_PRETEND_DEVICES=1` in the environment there are only the made up devices of
//! [`pretend`], and no real one is looked at.

mod mode;
mod picture;
pub mod pretend;
mod repeat;
mod sound;
#[cfg(not(target_os = "macos"))]
mod unpack;

use std::fmt;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub use mode::Wish;
pub use picture::{Layout, Picture};
pub use sound::{Effects, Played, RATE, Sound};

#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod system;
#[cfg(target_os = "macos")]
#[path = "mac/mod.rs"]
mod system;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
use nothing as system;
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod system;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Camera,
    Microphone,
    Speaker,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Stays the same when the device is plugged in again and when the computer starts again, as
    /// far as the system can tell. It can tell devices of a person apart, so pages must not get it.
    pub id: String,
    pub kind: Kind,
    /// As the system shows it to people.
    pub label: String,
    /// The same for a microphone and a speaker, for example, that are in one thing. May be empty.
    pub group: String,
    /// What the system uses if nothing is chosen. None of a kind may have it.
    pub is_default: bool,
}

/// Why something could not be opened, or stopped by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// There is no such thing, or no longer.
    NotFound,
    /// The system's own settings forbid it to this program.
    Denied,
    /// Another program uses it.
    Busy,
    Failed(String),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("not found"),
            Self::Denied => f.write_str("denied by the system's settings"),
            Self::Busy => f.write_str("in use by another program"),
            Self::Failed(why) => write!(f, "failed: {why}"),
        }
    }
}

impl std::error::Error for Problem {}

fn failed(why: impl fmt::Display) -> Problem {
    Problem::Failed(why.to_string())
}

type OnPicture = Box<dyn FnMut(Picture) + Send>;
type OnEnd = Box<dyn FnOnce(Problem) + Send>;
/// Whatever keeps a device open.
type Running = Box<dyn Send>;

/// The clock of pictures and sounds: how long ago something was first captured or asked for.
pub fn now() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

/// All devices that are there. This opens none and the system asks nothing. On macOS, names may
/// be missing before the user has allowed something.
pub fn devices() -> Vec<Device> {
    if pretend::is_on() {
        return pretend::devices();
    }
    system::devices()
}

/// Calls back whenever [`devices`] may have changed, on another thread, until it is dropped.
/// Several changes at once may lead to one call or many.
#[must_use]
pub struct Watch(#[allow(dead_code)] Option<Running>);

pub fn watch(on_change: impl Fn() + Send + Sync + 'static) -> Watch {
    if pretend::is_on() {
        return Watch(None);
    }
    Watch(system::watch(Box::new(on_change)))
}

/// What the system's own settings may keep from this program.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    Camera,
    Microphone,
    Screen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    /// Also where the system has no such setting.
    Granted,
    Denied,
    /// The system will ask, see [`ask`].
    NotAsked,
}

/// What the system's settings say. This shows nothing to the user.
pub fn permission(access: Access) -> Permission {
    if pretend::is_on() {
        return Permission::Granted;
    }
    system::permission(access)
}

/// Has macOS ask the user, if it has not done so before. Elsewhere this answers with
/// [`permission`]. The answer comes on any thread, perhaps before this returns. For
/// [`Access::Screen`], macOS only opens its settings, and the answer is mostly no at first.
pub fn ask(access: Access, on_answer: impl FnOnce(bool) + Send + 'static) {
    if pretend::is_on() {
        return on_answer(true);
    }
    system::ask(access, Box::new(on_answer));
}

/// An open camera.
#[must_use]
pub struct Camera {
    width: u32,
    height: u32,
    frame_rate: f64,
    _running: Running,
}

impl Camera {
    /// Opens a camera, or the system's first one, in the mode that is nearest to `wish`. Pictures come on
    /// another thread. `on_end` is called when the camera stops by itself, at most once. That
    /// can be right away: whether another program has the camera often shows only then.
    ///
    /// On macOS this and microphones are [`Problem::Denied`] until the user was asked, see [`ask`].
    pub fn open(
        id: Option<&str>,
        wish: Wish,
        on_picture: impl FnMut(Picture) + Send + 'static,
        on_end: impl FnOnce(Problem) + Send + 'static,
    ) -> Result<Self, Problem> {
        let (on_picture, on_end) = (Box::new(on_picture), Box::new(on_end));
        let (mode, running) = if pretend::is_on() {
            pretend::open_camera(id, wish.checked(), on_picture)?
        } else {
            system::open_camera(id, wish.checked(), on_picture, on_end)?
        };
        Ok(Self {
            width: mode.width,
            height: mode.height,
            frame_rate: mode.frame_rate,
            _running: running,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// How many pictures a second the camera promises. In the dark, many send fewer.
    pub fn frame_rate(&self) -> f64 {
        self.frame_rate
    }
}

/// An open microphone.
#[must_use]
pub struct Microphone {
    channels: u16,
    _running: Running,
}

impl Microphone {
    /// Opens a microphone, or the system's default one. Sound comes on another thread.
    ///
    /// Echo is taken out by the system where it can do that. Elsewhere this needs to know what
    /// the browser plays, see [`Played`].
    pub fn open(
        id: Option<&str>,
        effects: Effects,
        on_sound: impl FnMut(Sound) + Send + 'static,
        on_end: impl FnOnce(Problem) + Send + 'static,
    ) -> Result<Self, Problem> {
        let mut made = 0;
        let start = |channels, left| {
            made = channels;
            sound::Blocks::new(channels, left, Box::new(on_sound))
        };
        let running = if pretend::is_on() {
            pretend::open_microphone(id, effects, start)?
        } else {
            system::open_microphone(id, effects, start, Box::new(on_end))?
        };
        Ok(Self {
            channels: made,
            _running: running,
        })
    }

    /// One or two.
    pub fn channels(&self) -> u16 {
        self.channels
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceKind {
    Screen,
    Window,
}

/// Something that can be shared.
#[derive(Clone, Debug)]
pub struct Source {
    /// Holds until the window is closed or the screen is gone, not longer.
    pub id: String,
    pub kind: SourceKind,
    pub title: String,
    /// At most 320 wide, if the system lets us see it without asking.
    pub preview: Option<Picture>,
    /// This stands for whatever the user picks in a window of the system, which comes up when
    /// it is opened. It is then the only one, and our own list makes no sense.
    pub system_asks: bool,
}

/// The screens and windows that can be shared. With many windows, `previews` take a while.
pub fn sources(previews: bool) -> Result<Vec<Source>, Problem> {
    if pretend::is_on() {
        return Ok(pretend::sources());
    }
    system::sources(previews)
}

/// A screen or window that is being captured.
#[must_use]
pub struct Screen {
    kind: Option<SourceKind>,
    _running: Running,
}

impl Screen {
    /// Pictures are at most as large and as many as `wish` says. They keep their shape, and
    /// change their size when the window does. While nothing changes, few come or none.
    ///
    /// `on_end` is called once if the window is closed, the screen is gone or the user stops it
    /// in the system. If the source is one where the system asks, this returns only when the
    /// user has picked something, and with [`Problem::Denied`] if they did not want to.
    pub fn open(
        id: &str,
        wish: Wish,
        show_cursor: bool,
        on_picture: impl FnMut(Picture) + Send + 'static,
        on_end: impl FnOnce(Problem) + Send + 'static,
    ) -> Result<Self, Problem> {
        let (on_picture, on_end) = (Box::new(on_picture), Box::new(on_end));
        let (kind, running) = if pretend::is_on() {
            pretend::open_screen(id, wish.checked(), on_picture, on_end)?
        } else {
            system::open_screen(id, wish.checked(), show_cursor, on_picture, on_end)?
        };
        Ok(Self {
            kind,
            _running: running,
        })
    }

    /// Whether it is a screen or a window, unless the system does not say what the user picked.
    pub fn kind(&self) -> Option<SourceKind> {
        self.kind
    }
}

/// For systems that this knows nothing about.
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod nothing {
    use super::*;
    use crate::mode::Mode;

    pub fn devices() -> Vec<Device> {
        Vec::new()
    }

    pub fn watch(_: Box<dyn Fn() + Send + Sync>) -> Option<Running> {
        None
    }

    pub fn permission(_: Access) -> Permission {
        Permission::Granted
    }

    pub fn ask(_: Access, on_answer: Box<dyn FnOnce(bool) + Send>) {
        on_answer(true);
    }

    pub fn open_camera(
        _: Option<&str>,
        _: Wish,
        _: OnPicture,
        _: OnEnd,
    ) -> Result<(Mode, Running), Problem> {
        Err(Problem::NotFound)
    }

    pub fn open_microphone(
        _: Option<&str>,
        _: Effects,
        _: impl FnOnce(u16, Effects) -> sound::Blocks,
        _: OnEnd,
    ) -> Result<Running, Problem> {
        Err(Problem::NotFound)
    }

    pub fn sources(_: bool) -> Result<Vec<Source>, Problem> {
        Ok(Vec::new())
    }

    pub fn open_screen(
        _: &str,
        _: Wish,
        _: bool,
        _: OnPicture,
        _: OnEnd,
    ) -> Result<(Option<SourceKind>, Running), Problem> {
        Err(Problem::NotFound)
    }
}
