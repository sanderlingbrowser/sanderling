//! The signed file that says what the newest version is.
//!
//! It is one text: the four lines of a minisign signature, then JSON. In one file, so that the
//! two always belong together. Everybody gets the same one.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Where it is. The address belongs to us, whoever keeps the files behind it.
#[cfg_attr(feature = "test-updates", allow(dead_code))]
const ADDRESS: &str = "https://updates.sanderlingbrowser.com/v1/preview.txt";
/// The keys that can sign it.
#[cfg_attr(feature = "test-updates", allow(dead_code))]
const KEYS: &str = include_str!("../../packaging/update-keys.txt");

/// So that a signed file for something else cannot be used here.
pub const PRODUCT: &str = "sanderling";
pub const CHANNEL: &str = "preview";

/// The longest that an announcement can be, in bytes.
pub const LONGEST: usize = 64 << 10;
/// The largest package there can be, in bytes.
const LARGEST_PACKAGE: u64 = 512 << 20;
const SIGNATURE_LINES: usize = 4;

const WINDOWS_ARM64: &str = "windows-arm64";
const MACOS_ARM64: &str = "macos-arm64";
/// What a version for x64 takes on a computer with an ARM processor.
pub const FOR_ARM: &str = if cfg!(target_os = "macos") {
    MACOS_ARM64
} else {
    WINDOWS_ARM64
};

/// Whether this is the version for x64, and the system translates it for an ARM processor.
pub fn is_translated() -> bool {
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        use windows::Win32::System::SystemInformation::{
            IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_ARM64,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2};
        let (mut own, mut native) = (IMAGE_FILE_MACHINE(0), IMAGE_FILE_MACHINE(0));
        // SAFETY: both are written before it returns.
        let answer = unsafe { IsWow64Process2(GetCurrentProcess(), &mut own, Some(&mut native)) };
        answer.is_ok() && native == IMAGE_FILE_MACHINE_ARM64
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        let mut answer: libc::c_int = 0;
        let mut size = size_of_val(&answer);
        // SAFETY: the name ends with a zero, and there is room for the answer. Without a translator
        // there is no such name, and the answer stays.
        let result = unsafe {
            libc::sysctlbyname(
                c"sysctl.proc_translated".as_ptr(),
                (&raw mut answer).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        result == 0 && answer == 1
    }
    #[cfg(not(all(any(windows, target_os = "macos"), target_arch = "x86_64")))]
    false
}

/// The system this is built for, as packages call it.
pub const SYSTEM: &str = if cfg!(all(windows, target_arch = "x86_64")) {
    "windows-x64"
} else if cfg!(all(windows, target_arch = "aarch64")) {
    WINDOWS_ARM64
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    MACOS_ARM64
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    "macos-x64"
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    "linux-x64"
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    "linux-arm64"
} else {
    "other"
};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Announcement {
    pub product: String,
    pub channel: String,
    pub version: Version,
    /// Whether it closes a hole that people should not wait with.
    #[serde(default)]
    pub is_urgent: bool,
    /// The oldest version without a hole that is known to be used. When a new version does not
    /// start, the browser never goes back to one before this.
    pub oldest_safe: Version,
    /// In seconds since 1970. Later it is not accepted, so that nobody can hide a newer one by
    /// showing this for ever.
    pub expires: u64,
    /// By the names that `SYSTEM` has.
    pub packages: BTreeMap<String, Package>,
}

/// The files of one version for one system.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Package {
    pub url: String,
    pub size: u64,
    /// In hexadecimal.
    pub sha256: String,
}

/// Where to look for updates, and whose to accept.
#[derive(Clone)]
pub struct Source {
    pub address: String,
    pub keys: Vec<PublicKey>,
}

impl Source {
    /// Returns None for a build without keys, which cannot be updated.
    pub fn of_this_build() -> Option<Self> {
        #[cfg(feature = "test-updates")]
        let (address, keys) = (
            std::env::var("SANDERLING_TEST_UPDATES").ok()?,
            std::env::var("SANDERLING_TEST_UPDATE_KEYS").ok()?,
        );
        #[cfg(not(feature = "test-updates"))]
        let (address, keys) = (ADDRESS.to_owned(), KEYS.to_owned());
        let keys = read_keys(&keys);
        (!keys.is_empty()).then_some(Self { address, keys })
    }

    /// Reads an announcement, if one of the keys has signed it and it is for this program.
    pub fn read(&self, text: &[u8]) -> Result<Announcement, String> {
        if text.len() > LONGEST {
            return Err("it is too long".into());
        }
        let (signature, content) = split(text).ok_or("it has no signature")?;
        let signature = Signature::decode(signature).map_err(|error| error.to_string())?;
        let is_signed = |key: &PublicKey| key.verify(content, &signature, false).is_ok();
        if !self.keys.iter().any(is_signed) {
            return Err("none of our keys has signed it".into());
        }
        let announcement: Announcement =
            serde_json::from_slice(content).map_err(|error| error.to_string())?;
        if announcement.product != PRODUCT || announcement.channel != CHANNEL {
            return Err("it is for something else".into());
        }
        if announcement.expires < now() {
            return Err("it is too old, or the clock of this computer is wrong".into());
        }
        Ok(announcement)
    }
}

fn read_keys(text: &str) -> Vec<PublicKey> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| PublicKey::from_base64(line).ok())
        .collect()
}

/// The signature and what it is for.
fn split(text: &[u8]) -> Option<(&str, &[u8])> {
    let mut ends = (0..text.len()).filter(|index| text[*index] == b'\n');
    let end = ends.nth(SIGNATURE_LINES - 1)?;
    let signature = std::str::from_utf8(&text[..end]).ok()?;
    Some((signature, &text[end + 1..]))
}

impl Package {
    /// Whether it is worth fetching.
    pub fn is_sound(&self) -> bool {
        let is_safe = self.url.starts_with("https://")
            || cfg!(feature = "test-updates") && self.url.starts_with("http://127.0.0.1:");
        is_safe && self.size <= LARGEST_PACKAGE && self.sha256.len() == 64
    }

    /// Whether this is what was signed.
    pub fn is(&self, content: &[u8]) -> bool {
        content.len() as u64 == self.size && self.sha256.eq_ignore_ascii_case(&sha256(content))
    }
}

pub fn sha256(content: &[u8]) -> String {
    let hash = Sha256::digest(content);
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// In seconds since 1970.
pub fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_this_build() {
        let lines = KEYS
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'));
        // One with a typing error would be left out without a word.
        assert_eq!(read_keys(KEYS).len(), lines.count());
        assert!(ADDRESS.starts_with("https://"));
    }

    #[test]
    fn checks_packages() {
        let content = b"a package";
        let package = Package {
            url: "https://example.com/a".into(),
            size: 9,
            sha256: sha256(content),
        };
        assert!(package.is_sound());
        assert!(package.is(content));
        assert!(!package.is(b"b package"));
        assert!(!package.is(b"a package and more"));
        let plain = Package {
            url: "http://example.com/a".into(),
            ..package
        };
        assert!(!plain.is_sound());
    }
}
