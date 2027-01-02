//! Keeps the screen on while somebody watches a film or is in a call, and while a page asks for it.
//! The engine says when: see `Document::update_screen`.

use std::sync::{LazyLock, Mutex, PoisonError, mpsc};
use std::thread;

/// Tells the system. That can take a while, so a thread of its own does it. It stays, as Windows
/// forgets what a thread has wanted when it ends.
pub fn keep_screen_on(is_kept: bool) {
    static WANTED: LazyLock<Mutex<mpsc::Sender<bool>>> = LazyLock::new(|| {
        let (sender, wanted) = mpsc::channel();
        let thread = thread::Builder::new().name("Screen".into()).spawn(move || listen(&wanted));
        if let Err(error) = thread {
            eprintln!("No thread for the screen: {error}");
        }
        Mutex::new(sender)
    });
    let _ = WANTED.lock().unwrap_or_else(PoisonError::into_inner).send(is_kept);
}

fn listen(wanted: &mpsc::Receiver<bool>) {
    // What is held here keeps the screen on.
    let mut held = None;
    while let Ok(mut is_kept) = wanted.recv() {
        // Only the last word counts.
        while let Ok(newer) = wanted.try_recv() {
            is_kept = newer;
        }
        if !is_kept {
            held = None;
        } else if held.is_none() {
            match system::Kept::new() {
                Ok(kept) => held = Some(kept),
                Err(error) => eprintln!("The screen may go dark: {error}"),
            }
        }
    }
    drop(held);
}

#[cfg(windows)]
mod system {
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };

    pub struct Kept;

    impl Kept {
        pub fn new() -> Result<Self, String> {
            // SAFETY: it only takes flags.
            let before = unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)
            };
            if before == 0 { Err("Windows refuses".into()) } else { Ok(Self) }
        }
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            // SAFETY: as above.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr;

    /// `kCFStringEncodingUTF8`
    const UTF_8: u32 = 0x0800_0100;
    /// `kIOPMAssertionLevelOn`
    const ON: u32 = 255;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            allocator: *const c_void,
            text: *const c_char,
            encoding: u32,
        ) -> *const c_void;
        fn CFRelease(object: *const c_void);
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            kind: *const c_void,
            level: u32,
            name: *const c_void,
            id: *mut u32,
        ) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }

    struct Text(*const c_void);

    impl Text {
        fn new(text: &CStr) -> Option<Self> {
            // SAFETY: the text ends with a zero and is copied.
            let text = unsafe { CFStringCreateWithCString(ptr::null(), text.as_ptr(), UTF_8) };
            (!text.is_null()).then_some(Self(text))
        }
    }

    impl Drop for Text {
        fn drop(&mut self) {
            // SAFETY: it is ours, and not null.
            unsafe { CFRelease(self.0) };
        }
    }

    pub struct Kept(u32);

    impl Kept {
        pub fn new() -> Result<Self, String> {
            let kind = Text::new(c"PreventUserIdleDisplaySleep").ok_or("no text")?;
            let name = Text::new(c"A film or a call in Sanderling").ok_or("no text")?;
            let mut id = 0;
            // SAFETY: both texts live until after the call, and `id` is there for the answer.
            let result = unsafe { IOPMAssertionCreateWithName(kind.0, ON, name.0, &mut id) };
            if result == 0 { Ok(Self(id)) } else { Err(format!("macOS says {result:#x}")) }
        }
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            // SAFETY: the id came from the call above, and is given back once.
            unsafe { IOPMAssertionRelease(self.0) };
        }
    }
}

#[cfg(target_os = "linux")]
mod system {
    use std::collections::HashMap;

    use zbus::blocking::Connection;
    use zbus::zvariant::{OwnedObjectPath, Value};

    const WHY: &str = "A film or a call";

    /// What a desktop has given for it. All of them also forget it when the connection closes.
    enum Receipt {
        /// From `org.freedesktop.ScreenSaver`, which most desktops have.
        Cookie(u32),
        /// From the portal, which programs in a Flatpak may always ask.
        Request(OwnedObjectPath),
    }

    pub struct Kept {
        bus: Connection,
        receipt: Receipt,
    }

    impl Kept {
        pub fn new() -> Result<Self, String> {
            let bus = Connection::session().map_err(|error| error.to_string())?;
            let cookie = || -> zbus::Result<u32> {
                let answer = bus.call_method(
                    Some("org.freedesktop.ScreenSaver"),
                    "/org/freedesktop/ScreenSaver",
                    Some("org.freedesktop.ScreenSaver"),
                    "Inhibit",
                    &("Sanderling", WHY),
                )?;
                answer.body().deserialize()
            };
            let request = || -> zbus::Result<OwnedObjectPath> {
                /// The session is not idle.
                const IDLE: u32 = 8;
                let options = HashMap::from([("reason", Value::from(WHY))]);
                let answer = bus.call_method(
                    Some("org.freedesktop.portal.Desktop"),
                    "/org/freedesktop/portal/desktop",
                    Some("org.freedesktop.portal.Inhibit"),
                    "Inhibit",
                    &("", IDLE, options),
                )?;
                answer.body().deserialize()
            };
            let receipt = match cookie() {
                Ok(cookie) => Receipt::Cookie(cookie),
                Err(first) => match request() {
                    Ok(path) => Receipt::Request(path),
                    Err(error) => return Err(format!("{first}; {error}")),
                },
            };
            Ok(Self { bus, receipt })
        }
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            let result = match &self.receipt {
                Receipt::Cookie(cookie) => self.bus.call_method(
                    Some("org.freedesktop.ScreenSaver"),
                    "/org/freedesktop/ScreenSaver",
                    Some("org.freedesktop.ScreenSaver"),
                    "UnInhibit",
                    cookie,
                ),
                Receipt::Request(path) => self.bus.call_method(
                    Some("org.freedesktop.portal.Desktop"),
                    path,
                    Some("org.freedesktop.portal.Request"),
                    "Close",
                    &(),
                ),
            };
            if let Err(error) = result {
                eprintln!("The desktop keeps the screen on: {error}");
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod system {
    pub struct Kept;

    impl Kept {
        pub fn new() -> Result<Self, String> {
            Err("not on this system".into())
        }
    }
}
