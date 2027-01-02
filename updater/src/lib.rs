//! Installs Sanderling and keeps it up to date. See README.md.

pub mod announcement;
#[cfg(windows)]
pub mod default_browser;
pub mod install;
pub mod whole;
#[cfg(windows)]
pub mod windows;

pub use minisign_verify::PublicKey;
pub use semver::Version;

/// What the program is called, wherever people see it.
pub const NAME: &str = "Sanderling";

/// Goes before an address from another program. Nothing after it is an option, whatever quotes and
/// spaces are in it: an address could otherwise tell the browser to do anything.
pub const OPEN: &str = "--open";

/// The browser's program in the folder of its version, and the launcher in the one above.
pub const PROGRAM: &str = if cfg!(windows) {
    "sanderling.exe"
} else {
    "sanderling"
};

/// The launcher in the folder of a version, from where it is copied to its place.
pub const LAUNCHER: &str = if cfg!(windows) {
    "launcher.exe"
} else {
    "launcher"
};

/// The program that removes Sanderling. Only for Windows.
pub const UNINSTALLER: &str = "uninstall.exe";
