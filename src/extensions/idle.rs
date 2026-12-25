//! `chrome.idle`: whether the user is there.

use std::time::{Duration, Instant};

use serde_json::Value;

/// How long without the user counts as idle, if the extension does not say.
const USUAL: Duration = Duration::from_secs(60);
const LEAST: u64 = 15;
/// How often to look at the system. Its keys and clicks elsewhere do not wake the browser.
const LOOK: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Active,
    Idle,
    Locked,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Idle => "idle",
            Self::Locked => "locked",
        }
    }
}

/// `last_input` is the last in the browser's own window.
pub fn state(last_input: Instant, now: Instant, limit: Duration) -> State {
    if system::is_locked() {
        return State::Locked;
    }
    let quiet = now.saturating_duration_since(last_input);
    let quiet = system::quiet().map_or(quiet, |system| system.min(quiet));
    if quiet < limit {
        State::Active
    } else {
        State::Idle
    }
}

/// A limit from a script, in seconds.
pub fn limit(seconds: &Value) -> Result<Duration, String> {
    let seconds = seconds.as_f64().filter(|seconds| *seconds >= 0.0);
    let seconds = seconds.ok_or("The interval must be a number of seconds.")?;
    Ok(Duration::from_secs((seconds as u64).max(LEAST)))
}

/// What one extension knows.
pub struct Watch {
    limit: Duration,
    state: State,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            limit: USUAL,
            state: State::Active,
        }
    }
}

impl Watch {
    pub fn set_limit(&mut self, limit: Duration) {
        self.limit = limit;
    }

    /// Returns the new state if there is one, and when to look again.
    pub fn tick(&mut self, last_input: Instant, now: Instant) -> (Option<State>, Option<Instant>) {
        let state = state(last_input, now, self.limit);
        let is_new = state != self.state;
        self.state = state;
        let next = if system::KNOWS {
            Some(now + LOOK)
        } else {
            // The user's return wakes the browser.
            (state == State::Active).then_some(last_input + self.limit)
        };
        (is_new.then_some(state), next)
    }
}

#[cfg(windows)]
mod system {
    use std::ffi::c_void;
    use std::time::Duration;

    use windows_sys::Win32::System::RemoteDesktop::{
        WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTSFreeMemory, WTSINFOEXW,
        WTSQuerySessionInformationW, WTSSessionInfoEx,
    };
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    pub const KNOWS: bool = true;

    /// How long ago the user has last done something, in any program.
    pub fn quiet() -> Option<Duration> {
        let mut info = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: the size is set, and nothing else is needed.
        let now = unsafe {
            if GetLastInputInfo(&mut info) == 0 {
                return None;
            }
            GetTickCount()
        };
        // Both start again at zero after 49 days.
        Some(Duration::from_millis(now.wrapping_sub(info.dwTime).into()))
    }

    pub fn is_locked() -> bool {
        let mut buffer = std::ptr::null_mut();
        let mut length = 0;
        // SAFETY: a null server is this computer. The buffer is only read if there is one that is
        // large enough, and is freed once.
        unsafe {
            let worked = WTSQuerySessionInformationW(
                std::ptr::null_mut(),
                WTS_CURRENT_SESSION,
                WTSSessionInfoEx,
                &mut buffer,
                &mut length,
            );
            if worked == 0 || buffer.is_null() {
                return false;
            }
            let is_locked = length as usize >= size_of::<WTSINFOEXW>() && {
                let info = buffer.cast::<WTSINFOEXW>().read_unaligned();
                info.Level == 1
                    && info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK
            };
            WTSFreeMemory(buffer.cast::<c_void>());
            is_locked
        }
    }
}

/// Elsewhere only what happens in the browser counts.
#[cfg(not(windows))]
mod system {
    use std::time::Duration;

    pub const KNOWS: bool = false;

    pub fn quiet() -> Option<Duration> {
        None
    }

    pub fn is_locked() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits() {
        assert_eq!(limit(&5.into()), Ok(Duration::from_secs(15)));
        assert_eq!(limit(&90.into()), Ok(Duration::from_secs(90)));
        assert!(limit(&"90".into()).is_err());
    }

    #[test]
    #[cfg(not(windows))]
    fn comes_and_goes() {
        let start = Instant::now();
        let later = |seconds| start + Duration::from_secs(seconds);
        let mut watch = Watch::default();
        assert_eq!(watch.tick(start, later(59)), (None, Some(later(60))));
        assert_eq!(watch.tick(start, later(60)), (Some(State::Idle), None));
        assert_eq!(watch.tick(start, later(99)), (None, None));
        let back = later(100);
        assert_eq!(
            watch.tick(back, back),
            (Some(State::Active), Some(later(160)))
        );
    }
}
