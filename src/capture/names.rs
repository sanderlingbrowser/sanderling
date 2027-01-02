//! What sites are called in questions and settings, and what pages call devices.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use sanderling::extensions::SCHEME;
use sanderling_capture::Device;
use servo_url::ImmutableOrigin;
use sha2::{Digest, Sha256};

/// How a site stands in the settings: `example.com` for its secure pages, and otherwise the whole
/// origin. None if it has no name that lasts, such as a file. Unlike for pop-ups, a site is one
/// host: others under the same domain can belong to anybody.
pub fn site(origin: &ImmutableOrigin) -> Option<String> {
    let ImmutableOrigin::Tuple(scheme, host, port) = origin else {
        return None;
    };
    Some(match (scheme.as_str(), port) {
        ("https", 443) => host.to_string(),
        ("https", port) => format!("{host}:{port}"),
        (SCHEME, _) => format!("{scheme}://{host}"),
        _ => origin.ascii_serialization().into_owned(),
    })
}

const FILE: &str = "device-names";

/// What names are made of. Nobody but this profile knows it, and it changes when the user deletes
/// what sites keep.
struct Secret {
    /// None in private windows, which forget it.
    folder: Option<PathBuf>,
    bytes: Option<[u8; 32]>,
}

static SECRET: Mutex<Secret> = Mutex::new(Secret { folder: None, bytes: None });

fn secret() -> MutexGuard<'static, Secret> {
    SECRET.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps the secret in the folder of the profile. Without this it lasts as long as the process.
pub fn keep_in(folder: PathBuf) {
    *secret() = Secret { folder: Some(folder), bytes: None };
}

/// Gives all devices new names on all sites.
pub fn forget() {
    let mut secret = secret();
    secret.bytes = None;
    if let Some(folder) = &secret.folder {
        let _ = std::fs::remove_file(folder.join(FILE));
    }
}

fn read(folder: &Path) -> Option<[u8; 32]> {
    let mut bytes = [0; 32];
    std::fs::File::open(folder.join(FILE)).ok()?.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

impl Secret {
    fn bytes(&mut self) -> [u8; 32] {
        if let Some(bytes) = self.bytes {
            return bytes;
        }
        let kept = self.folder.as_deref().and_then(read);
        let bytes = kept.unwrap_or_else(|| {
            let mut bytes = [0; 32];
            getrandom::fill(&mut bytes).expect("the system has random numbers");
            if let Some(folder) = &self.folder
                && let Err(error) = std::fs::write(folder.join(FILE), bytes)
            {
                eprintln!("sanderling: sites will have to choose devices anew next time: {error}");
            }
            bytes
        });
        self.bytes = Some(bytes);
        bytes
    }
}

fn name(secret: &[u8; 32], origin: &ImmutableOrigin, what: &str, real: &str) -> String {
    let origin = match origin {
        ImmutableOrigin::Tuple(..) => origin.ascii_serialization(),
        // Each file is on its own, but all of them would be "null".
        ImmutableOrigin::Opaque(_) => format!("{origin:?}").into(),
    };
    let mut hash = Sha256::new();
    hash.update(secret);
    for part in [&*origin, what, real] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The id of a device and that of its group for a site. The real ones would tell sites that it is
/// the same person.
pub fn ids(origin: &ImmutableOrigin, device: &Device) -> (String, String) {
    let secret = secret().bytes();
    let group = match &*device.group {
        "" => String::new(),
        group => name(&secret, origin, "group", group),
    };
    (name(&secret, origin, "device", &device.id), group)
}

/// The same for a screen or a window.
pub fn source_id(origin: &ImmutableOrigin, id: &str) -> String {
    name(&secret().bytes(), origin, "source", id)
}

#[cfg(test)]
mod tests {
    use servo::ServoUrl;

    use super::*;

    fn origin(address: &str) -> ImmutableOrigin {
        ServoUrl::parse(address).unwrap().origin()
    }

    #[test]
    fn sites() {
        let site = |address| site(&origin(address));
        assert_eq!(site("https://meet.example.com/a?b").unwrap(), "meet.example.com");
        assert_eq!(site("https://example.com:8443/").unwrap(), "example.com:8443");
        assert_eq!(site("http://localhost:3000/").unwrap(), "http://localhost:3000");
        assert_eq!(site("chrome-extension://abc/page.html").unwrap(), "chrome-extension://abc");
        assert_eq!(site("file:///tmp/a.html"), None);
    }

    #[test]
    fn names_differ() {
        let (one, other) = (origin("https://a.test/"), origin("https://b.test/"));
        let all = [
            name(&[1; 32], &one, "device", "camera"),
            name(&[2; 32], &one, "device", "camera"),
            name(&[1; 32], &other, "device", "camera"),
            name(&[1; 32], &one, "group", "camera"),
            name(&[1; 32], &one, "device", "camera2"),
            name(&[1; 32], &origin("file:///a"), "device", "camera"),
            name(&[1; 32], &origin("file:///b"), "device", "camera"),
        ];
        for (at, one) in all.iter().enumerate() {
            assert_eq!(one.len(), 64);
            assert!(!all[..at].contains(one));
        }
        assert_eq!(all[0], name(&[1; 32], &one, "device", "camera"));
    }

    #[test]
    fn the_secret_stays_until_it_is_forgotten() {
        let folder = std::env::temp_dir().join(format!("sanderling-names-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let new = || Secret { folder: Some(folder.clone()), bytes: None };
        let first = new().bytes();
        assert_ne!(first, [0; 32]);
        assert_eq!(new().bytes(), first);
        std::fs::remove_file(folder.join(FILE)).unwrap();
        assert_ne!(new().bytes(), first);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
