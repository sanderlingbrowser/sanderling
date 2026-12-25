//! How large the user wants text, as set in the system.
//!
//! - Windows: Settings, Accessibility, Text size. winit does not know it.
//! - Linux with X11: the desktop puts it into `Xft.dpi`, which is in winit's scale already.
//! - Linux with Wayland: only GNOME's setting says it, "Large Text" for example.
//! - macOS: the setting is for Apple's own programs, and others cannot read it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use servo::EventLoopWaker;
use winit::window::Window;

/// Follows the setting while the browser runs.
pub struct TextSize {
    /// In thousandths.
    size: Arc<AtomicU32>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    waker: Box<dyn EventLoopWaker>,
}

impl TextSize {
    pub fn new(waker: Box<dyn EventLoopWaker>) -> Self {
        let size = Arc::new(AtomicU32::new(1000));
        #[cfg(windows)]
        windows::follow(size.clone(), waker.clone_box());
        Self { size, waker }
    }

    /// 1 is the normal size.
    pub fn get(&self) -> f64 {
        f64::from(self.size.load(Ordering::Relaxed)) / 1000.0
    }

    /// Looks again, where nothing tells of a change. The settings are another window, so the
    /// browser gets the focus after they were changed.
    #[cfg(target_os = "linux")]
    pub fn refresh(&self, window: &Window) {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let handle = window.window_handle().map(|handle| handle.as_raw());
        if !matches!(handle, Ok(RawWindowHandle::Wayland(_))) {
            return;
        }
        let (size, waker) = (self.size.clone(), self.waker.clone_box());
        std::thread::spawn(move || {
            let answer = std::process::Command::new("gsettings")
                .args(["get", "org.gnome.desktop.interface", "text-scaling-factor"])
                .output();
            let answer = answer.ok().filter(|answer| answer.status.success());
            let Some(wanted) = answer.and_then(|answer| parse(&answer.stdout)) else {
                return;
            };
            if size.swap(wanted, Ordering::Relaxed) != wanted {
                waker.wake();
            }
        });
    }

    #[cfg(not(target_os = "linux"))]
    pub fn refresh(&self, _: &Window) {}
}

/// Reads `1.25`. GNOME takes sizes from 0.5 to 3.
#[cfg(target_os = "linux")]
fn parse(answer: &[u8]) -> Option<u32> {
    let size: f64 = std::str::from_utf8(answer).ok()?.trim().parse().ok()?;
    (0.5..=3.0)
        .contains(&size)
        .then(|| (size * 1000.0).round() as u32)
}

#[cfg(windows)]
mod windows {
    use std::ptr::{null, null_mut};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread;

    use servo::EventLoopWaker;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, KEY_QUERY_VALUE, REG_NOTIFY_CHANGE_LAST_SET,
        RRF_RT_REG_DWORD, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW,
    };
    use windows_sys::w;

    /// An open registry key.
    struct Key(HKEY);

    // SAFETY: Windows lets every thread use the keys of its process.
    unsafe impl Send for Key {}

    impl Key {
        fn open() -> Option<Self> {
            let mut key = null_mut();
            // SAFETY: the name ends with a zero, and `key` has room for the answer.
            let result = unsafe {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    w!("Software\\Microsoft\\Accessibility"),
                    0,
                    KEY_QUERY_VALUE | KEY_NOTIFY,
                    &mut key,
                )
            };
            (result == 0).then_some(Self(key))
        }

        /// In thousandths. Without the value, the size was never changed.
        fn size(&self) -> u32 {
            let mut percent = 0_u32;
            let mut length = size_of::<u32>() as u32;
            // SAFETY: the name ends with a zero, and `length` is the room in `percent`.
            let result = unsafe {
                RegGetValueW(
                    self.0,
                    null(),
                    w!("TextScaleFactor"),
                    RRF_RT_REG_DWORD,
                    null_mut(),
                    (&raw mut percent).cast(),
                    &mut length,
                )
            };
            // What the slider in the settings offers.
            if result == 0 && (100..=225).contains(&percent) {
                percent * 10
            } else {
                1000
            }
        }

        /// Returns after the next change, or false if Windows cannot tell of one.
        fn wait(&self) -> bool {
            // SAFETY: the key is open, and without an event the call waits.
            let result = unsafe {
                RegNotifyChangeKeyValue(self.0, 0, REG_NOTIFY_CHANGE_LAST_SET, null_mut(), 0)
            };
            result == 0
        }
    }

    /// Sets the size before it returns, and then whenever it changes. The key stays open until the
    /// browser ends.
    pub fn follow(size: Arc<AtomicU32>, waker: Box<dyn EventLoopWaker>) {
        let Some(key) = Key::open() else {
            return;
        };
        size.store(key.size(), Ordering::Relaxed);
        thread::spawn(move || {
            let key = key;
            while key.wait() {
                let wanted = key.size();
                if size.swap(wanted, Ordering::Relaxed) != wanted {
                    waker.wake();
                }
            }
        });
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn reading_the_size() {
        assert_eq!(super::parse(b"1.25\n"), Some(1250));
        assert_eq!(super::parse(b"1.1100000000000001\n"), Some(1110));
        assert_eq!(super::parse(b"0.0\n"), None);
        assert_eq!(super::parse(b"No such schema"), None);
    }
}
