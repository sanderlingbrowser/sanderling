//! Finds the browsers and profiles on this computer.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::read_json;

/// A browser based on Chromium.
pub struct Browser {
    pub name: &'static str,
    /// The address of its extensions.
    pub extensions: &'static str,
    /// Whether it searches with Google unless the user has chosen something else.
    pub has_google: bool,
    /// Where it keeps its profiles, in the folder for programs' data.
    folder: &'static str,
    /// What the names of its registration with the system start with.
    registration: &'static str,
    /// The names of its program.
    programs: &'static [&'static str],
    /// Its name in Flatpak.
    #[cfg(target_os = "linux")]
    flatpak: &'static str,
}

#[cfg(windows)]
const BROWSERS: &[Browser] = &[
    Browser {
        name: "Brave",
        extensions: "brave://extensions",
        has_google: false,
        folder: r"BraveSoftware\Brave-Browser\User Data",
        registration: "BraveHTML",
        programs: &["brave.exe"],
    },
    Browser {
        name: "Chrome",
        extensions: "chrome://extensions",
        has_google: true,
        folder: r"Google\Chrome\User Data",
        registration: "ChromeHTML",
        programs: &["chrome.exe"],
    },
];

#[cfg(target_os = "macos")]
const BROWSERS: &[Browser] = &[
    Browser {
        name: "Brave",
        extensions: "brave://extensions",
        has_google: false,
        folder: "BraveSoftware/Brave-Browser",
        registration: "Brave Browser.app",
        programs: &["Brave Browser"],
    },
    Browser {
        name: "Chrome",
        extensions: "chrome://extensions",
        has_google: true,
        folder: "Google/Chrome",
        registration: "Google Chrome.app",
        programs: &["Google Chrome"],
    },
    Browser {
        name: "Chromium",
        extensions: "chrome://extensions",
        has_google: true,
        folder: "Chromium",
        registration: "Chromium.app",
        programs: &["Chromium"],
    },
];

#[cfg(not(any(windows, target_os = "macos")))]
const BROWSERS: &[Browser] = &[
    Browser {
        name: "Brave",
        extensions: "brave://extensions",
        has_google: false,
        folder: "BraveSoftware/Brave-Browser",
        registration: "brave-browser",
        programs: &["brave-browser", "brave"],
        #[cfg(target_os = "linux")]
        flatpak: "com.brave.Browser",
    },
    Browser {
        name: "Chrome",
        extensions: "chrome://extensions",
        has_google: true,
        folder: "google-chrome",
        registration: "google-chrome",
        programs: &["google-chrome", "google-chrome-stable"],
        #[cfg(target_os = "linux")]
        flatpak: "com.google.Chrome",
    },
    Browser {
        name: "Chromium",
        extensions: "chrome://extensions",
        has_google: true,
        folder: "chromium",
        registration: "chromium",
        programs: &["chromium", "chromium-browser"],
        #[cfg(target_os = "linux")]
        flatpak: "org.chromium.Chromium",
    },
];

/// One profile of a browser.
#[derive(Clone)]
pub struct Source {
    pub browser: &'static Browser,
    /// What the user calls the profile.
    pub name: String,
    /// The folder of the browser.
    pub data: PathBuf,
    /// The name of the profile's folder in it.
    pub profile: String,
}

impl Source {
    /// Opens the browser with this profile. Returns whether that worked.
    pub fn open(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self.data.iter().any(|part| part == self.browser.flatpak) {
            return Command::new("flatpak")
                .args(["run", self.browser.flatpak])
                .arg(format!("--profile-directory={}", self.profile))
                .spawn()
                .is_ok();
        }
        self.browser.programs.iter().any(|program| {
            let profile = format!("--profile-directory={}", self.profile);
            if cfg!(target_os = "macos") {
                // It only starts the app, and fails if there is none of this name. Without `-n` an
                // app that runs already would not get the argument.
                let mut open = Command::new("open");
                open.args(["-na", program, "--args", &profile]);
                return open.status().is_ok_and(|status| status.success());
            }
            Command::new(installed(program))
                .arg(profile)
                .spawn()
                .is_ok()
        })
    }
}

/// All profiles there are. The default browser comes first, and the profile that was used last
/// comes first in each.
pub fn find() -> Vec<Source> {
    let default = default_browser().unwrap_or_default();
    let mut browsers: Vec<_> = BROWSERS.iter().collect();
    browsers.sort_by_key(|browser| !default.starts_with(browser.registration));
    browsers
        .into_iter()
        .flat_map(|browser| {
            data_folders(browser)
                .into_iter()
                .flat_map(|folder| profiles(browser, &folder))
        })
        .collect()
}

fn profiles(browser: &'static Browser, data: &Path) -> Vec<Source> {
    let state = read_json(&data.join("Local State")).unwrap_or_default();
    let last = state["profile"]["last_used"].as_str().unwrap_or("Default");
    let known = state["profile"]["info_cache"].as_object();
    let mut profiles: Vec<_> = known
        .into_iter()
        .flatten()
        .map(|(folder, about)| (folder.clone(), about["name"].as_str().unwrap_or(folder)))
        .collect();
    if profiles.is_empty() {
        profiles.push(("Default".into(), "Default"));
    }
    profiles.sort_by_key(|(folder, _)| folder != last);
    profiles
        .into_iter()
        // The names come from a file, and must not lead out of the browser's folder.
        .filter(|(folder, _)| !folder.contains(['/', '\\', ':']) && folder != "..")
        .filter(|(folder, _)| data.join(folder).join("Preferences").is_file())
        .map(|(folder, name)| Source {
            browser,
            name: name.to_owned(),
            data: data.to_owned(),
            profile: folder,
        })
        .collect()
}

/// Where the browser may keep its profiles. Those that are not there do no harm.
fn data_folders(browser: &Browser) -> Vec<PathBuf> {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut folders: Vec<_> = data_folder()
        .map(|folder| folder.join(browser.folder))
        .into_iter()
        .collect();
    // Flatpak and Snap give each program folders of its own.
    #[cfg(target_os = "linux")]
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        folders.push(
            home.join(".var/app")
                .join(browser.flatpak)
                .join("config")
                .join(browser.folder),
        );
        match browser.name {
            "Brave" => folders.push(home.join("snap/brave/current/.config").join(browser.folder)),
            "Chromium" => folders.push(home.join("snap/chromium/common/chromium")),
            _ => {}
        }
    }
    folders
}

#[cfg(windows)]
fn data_folder() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

#[cfg(target_os = "macos")]
fn data_folder() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    Some(home.join("Library/Application Support"))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn data_folder() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))
}

/// How the browser that opens links is registered with the system.
#[cfg(windows)]
fn default_browser() -> Option<String> {
    use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;

    let key = r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice";
    registry_text(HKEY_CURRENT_USER, key, "ProgId")
}

/// The name of the app that opens links.
#[cfg(target_os = "macos")]
fn default_browser() -> Option<String> {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSURL, ns_string};

    // SAFETY: these only ask, with a valid address.
    let path = unsafe {
        let link = NSURL::URLWithString(ns_string!("https://example.com"))?;
        let app = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&link)?;
        app.path()?.to_string()
    };
    Some(Path::new(&path).file_name()?.to_str()?.to_owned())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn default_browser() -> Option<String> {
    let output = Command::new("xdg-settings")
        .args(["get", "default-web-browser"])
        .output()
        .ok()?;
    String::from_utf8(output.stdout).ok()
}

/// Where a program is, if the system knows.
#[cfg(windows)]
fn installed(program: &str) -> PathBuf {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    let key = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{program}");
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .find_map(|root| registry_text(root, &key, ""))
        .map_or_else(
            || PathBuf::from(program),
            |path| PathBuf::from(path.trim_matches('"')),
        )
}

#[cfg(not(windows))]
fn installed(program: &str) -> PathBuf {
    PathBuf::from(program)
}

/// A text from the registry. An empty name is for the key's own value.
#[cfg(windows)]
fn registry_text(
    root: windows_sys::Win32::System::Registry::HKEY,
    key: &str,
    name: &str,
) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};

    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let (key, name) = (wide(key), wide(name));
    let mut text = [0_u16; 1024];
    let mut size = size_of_val(&text) as u32;
    // SAFETY: both names end with a zero, and `size` is how many bytes there is room for.
    let result = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let length = text.iter().position(|unit| *unit == 0)?;
    (result == 0 && length > 0).then(|| String::from_utf16_lossy(&text[..length]))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn finding_profiles() {
        let data = std::env::temp_dir().join(format!("sanderling-profiles-{}", std::process::id()));
        for folder in ["Default", "Profile 1"] {
            std::fs::create_dir_all(data.join(folder)).unwrap();
            std::fs::write(data.join(folder).join("Preferences"), "{}").unwrap();
        }
        let found = || -> Vec<_> {
            profiles(&BROWSERS[0], &data)
                .into_iter()
                .map(|source| (source.profile, source.name))
                .collect()
        };
        let pair = |folder: &str, name: &str| (folder.to_owned(), name.to_owned());
        assert_eq!(found(), [pair("Default", "Default")]);

        let state = json!({"profile": {
            "last_used": "Profile 1",
            "info_cache": {
                "Default": {"name": "Home"},
                "Profile 1": {"name": "Work"},
                "Profile 2": {"name": "Deleted"},
                "../elsewhere": {"name": "Bad"},
            },
        }});
        std::fs::write(data.join("Local State"), state.to_string()).unwrap();
        assert_eq!(
            found(),
            [pair("Profile 1", "Work"), pair("Default", "Home")]
        );
        std::fs::remove_dir_all(&data).unwrap();
    }
}
