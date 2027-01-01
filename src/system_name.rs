//! What the system calls itself, such as "Ubuntu 24.04.1 LTS, Wayland". For reports about problems.

use std::env::consts::{ARCH, OS};

/// The longest name of a system. Anybody can make a distribution of Linux.
const LONGEST: usize = 80;

/// With its version, if that can be had.
pub fn get() -> String {
    let name: String = (version().unwrap_or_else(|| OS.into()).chars())
        .filter(|letter| !letter.is_control())
        .take(LONGEST)
        .collect();
    format!("{name} ({ARCH})")
}

#[cfg(target_os = "linux")]
fn version() -> Option<String> {
    // The first is the system outside, for Flatpak.
    let files = ["/run/host/os-release", "/etc/os-release"];
    let text = files.iter().find_map(|file| std::fs::read_to_string(file).ok())?;
    let name = linux_name(&text)?;
    let windows = match std::env::var_os("WAYLAND_DISPLAY") {
        Some(_) => "Wayland",
        None => "X11",
    };
    Some(format!("{name}, {windows}"))
}

#[cfg(any(target_os = "linux", test))]
fn linux_name(text: &str) -> Option<String> {
    let name = text.lines().find_map(|line| line.strip_prefix("PRETTY_NAME="))?;
    let name = name.trim().trim_matches(['"', '\'']);
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(target_os = "macos")]
fn version() -> Option<String> {
    let file = "/System/Library/CoreServices/SystemVersion.plist";
    mac_name(&std::fs::read_to_string(file).ok()?)
}

#[cfg(any(target_os = "macos", test))]
fn mac_name(text: &str) -> Option<String> {
    let (_, rest) = text.split_once("<key>ProductVersion</key>")?;
    let (_, rest) = rest.split_once("<string>")?;
    let (version, _) = rest.split_once("</string>")?;
    Some(format!("macOS {version}"))
}

/// Windows 11 still calls itself 10 here, so the number of the build says which it is.
#[cfg(windows)]
fn version() -> Option<String> {
    let build = registry("CurrentBuildNumber")?;
    let edition = registry("DisplayVersion").unwrap_or_default();
    Some(windows_name(&build, &edition))
}

#[cfg(any(windows, test))]
fn windows_name(build: &str, edition: &str) -> String {
    let is_11 = build.parse::<u32>().is_ok_and(|build| build >= 22000);
    let name = if is_11 { "Windows 11" } else { "Windows 10" };
    let words = [name, edition, "build", build];
    words.into_iter().filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

#[cfg(windows)]
fn registry(name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows_sys::core::w;

    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut value = [0_u16; 64];
    let mut size = size_of_val(&value) as u32;
    // SAFETY: the name ends with a zero, and `size` is that of the buffer.
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let end = value.iter().position(|letter| *letter == 0)?;
    (result == 0).then(|| String::from_utf16_lossy(&value[..end]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(get().ends_with(&format!("({ARCH})")));
        let text = "ID=ubuntu\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\n";
        assert_eq!(linux_name(text).as_deref(), Some("Ubuntu 24.04.1 LTS"));
        assert_eq!(linux_name("ID=x\nPRETTY_NAME=\"\""), None);
        let text = "<key>ProductVersion</key>\n\t<string>15.7</string>\n";
        assert_eq!(mac_name(text).as_deref(), Some("macOS 15.7"));
        assert_eq!(mac_name("<key>ProductVersion</key>"), None);
        assert_eq!(windows_name("26100", "24H2"), "Windows 11 24H2 build 26100");
        assert_eq!(windows_name("19045", ""), "Windows 10 build 19045");
    }
}
