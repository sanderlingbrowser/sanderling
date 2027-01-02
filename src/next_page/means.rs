//! Whether the computer has enough of everything to load a page that may never be opened: power,
//! data that costs nothing, and memory.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{cell::Cell, thread};

use sanderling::memory;

/// How much memory has to be free to begin with a page, in bytes.
const TO_BEGIN: u64 = 2 << 30;
/// Below this the page goes, before the system takes memory from others.
const TO_KEEP: u64 = 1 << 30;
/// Cables are pulled and networks change while the browser runs.
const ASK_AGAIN: Duration = Duration::from_secs(20);

pub struct Means {
    /// Whether there is power and free data. Not before the system has said so.
    is_plenty: Arc<AtomicBool>,
    asked_at: Cell<Option<Instant>>,
}

impl Means {
    pub fn new() -> Self {
        let means = Self {
            is_plenty: Arc::new(AtomicBool::new(false)),
            asked_at: Cell::new(None),
        };
        means.ask();
        means
    }

    /// The system can take its time to answer, so this is for the next question.
    fn ask(&self) {
        if self.asked_at.get().is_some_and(|at| at.elapsed() < ASK_AGAIN) {
            return;
        }
        self.asked_at.set(Some(Instant::now()));
        let is_plenty = self.is_plenty.clone();
        let _ = thread::Builder::new().name("Means".to_owned()).spawn(move || {
            is_plenty.store(!is_on_battery() && !is_metered(), Ordering::Relaxed);
        });
    }

    pub fn are_enough_to_begin(&self) -> bool {
        self.ask();
        self.is_plenty.load(Ordering::Relaxed)
            && memory::available().is_none_or(|free| free >= TO_BEGIN)
    }

    pub fn are_enough_to_keep(&self) -> bool {
        memory::available().is_none_or(|free| free >= TO_KEEP)
    }
}

/// For tests: what stands for the system's answers, as in "battery" or "metered".
fn is_told(what: &str) -> bool {
    std::env::var("SANDERLING_TEST_MEANS").is_ok_and(|means| means == what)
}

fn is_on_battery() -> bool {
    is_told("battery") || system::is_on_battery()
}

fn is_metered() -> bool {
    is_told("metered") || system::is_metered()
}

#[cfg(target_os = "linux")]
mod system {
    use std::fs;
    use std::path::Path;

    pub fn is_on_battery() -> bool {
        uses_battery(Path::new("/sys/class/power_supply"))
    }

    /// Whether one of the batteries gets empty. Those of mice and keyboards don't count.
    pub(super) fn uses_battery(supplies: &Path) -> bool {
        let Ok(supplies) = fs::read_dir(supplies) else {
            return false;
        };
        supplies.flatten().any(|supply| {
            let is = |name, value| {
                fs::read_to_string(supply.path().join(name)).is_ok_and(|text| text.trim() == value)
            };
            is("type", "Battery") && is("status", "Discharging") && !is("scope", "Device")
        })
    }

    /// As NetworkManager says it, if it is there.
    pub fn is_metered() -> bool {
        const NAME: &str = "org.freedesktop.NetworkManager";
        let ask = || -> zbus::Result<u32> {
            let bus = zbus::blocking::Connection::system()?;
            zbus::blocking::Proxy::new(&bus, NAME, "/org/freedesktop/NetworkManager", NAME)?
                .get_property("Metered")
        };
        // Yes, or most likely.
        matches!(ask(), Ok(1 | 3))
    }
}

#[cfg(windows)]
mod system {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    use windows_sys::{s, w};

    pub fn is_on_battery() -> bool {
        let mut status = SYSTEM_POWER_STATUS::default();
        // SAFETY: `status` is what it fills in.
        let is_known = unsafe { GetSystemPowerStatus(&mut status) } != 0;
        // The second is the battery saver, which the user can also turn on by hand.
        is_known && (status.ACLineStatus == 0 || status.SystemStatusFlag == 1)
    }

    /// `NL_NETWORK_CONNECTIVITY_HINT`.
    #[repr(C)]
    #[derive(Default)]
    struct Hint {
        level: i32,
        cost: i32,
        is_near_limit: u8,
        is_over_limit: u8,
        is_roaming: u8,
    }

    const FIXED: i32 = 2;
    const VARIABLE: i32 = 3;

    pub fn is_metered() -> bool {
        type GetHint = unsafe extern "system" fn(*mut Hint) -> u32;

        // Windows has it since version 2004. The browser also has to start on older ones.
        // SAFETY: both names end with a zero, and the library comes from the system's folder.
        let function = unsafe {
            let library = LoadLibraryExW(
                w!("iphlpapi.dll"),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            if library.is_null() {
                return false;
            }
            GetProcAddress(library, s!("GetNetworkConnectivityHint"))
        };
        let Some(function) = function else {
            return false;
        };
        let mut hint = Hint::default();
        // SAFETY: this is how Windows describes the function, and `hint` is what it fills in.
        let result = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, GetHint>(function)(&mut hint)
        };
        result == 0
            && (matches!(hint.cost, FIXED | VARIABLE)
                || hint.is_near_limit != 0
                || hint.is_over_limit != 0
                || hint.is_roaming != 0)
    }
}

#[cfg(target_os = "macos")]
mod system {
    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        /// Seconds, or -1 if it is not known yet, or -2 on a cable.
        safe fn IOPSGetTimeRemainingEstimate() -> f64;
    }

    pub fn is_on_battery() -> bool {
        IOPSGetTimeRemainingEstimate() > -1.5
    }

    /// macOS only tells this to programs that watch the network all the time.
    pub fn is_metered() -> bool {
        false
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod system {
    pub fn is_on_battery() -> bool {
        false
    }

    pub fn is_metered() -> bool {
        false
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::fs;

    use super::system::uses_battery;

    #[test]
    fn finds_batteries_that_get_empty() {
        let folder = std::env::temp_dir().join(format!("sanderling-means-{}", std::process::id()));
        let put = |supply: &str, files: &[(&str, &str)]| {
            fs::create_dir_all(folder.join(supply)).unwrap();
            for (name, text) in files {
                fs::write(folder.join(supply).join(name), format!("{text}\n")).unwrap();
            }
        };
        assert!(!uses_battery(&folder));
        put("AC", &[("type", "Mains"), ("online", "1")]);
        put("mouse", &[("type", "Battery"), ("status", "Discharging"), ("scope", "Device")]);
        put("BAT0", &[("type", "Battery"), ("status", "Charging")]);
        assert!(!uses_battery(&folder));
        put("BAT0", &[("status", "Discharging")]);
        assert!(uses_battery(&folder));
        fs::remove_dir_all(&folder).unwrap();
    }
}
