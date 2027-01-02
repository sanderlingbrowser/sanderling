//! Flatpak runs programs in a sandbox of its own, in which some of the system looks different.

use std::path::Path;

/// The name of this app if it was installed as a Flatpak. Its desktop entry has the same name.
/// Programs that are started from a Flatpak can have the variable without being in one.
pub fn id() -> Option<String> {
    Path::new("/.flatpak-info").exists().then(|| std::env::var("FLATPAK_ID").ok())?
}
