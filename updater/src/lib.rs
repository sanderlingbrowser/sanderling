//! Installs Sanderling and keeps it up to date. See README.md.

pub mod announcement;
pub mod bundle;
pub mod install;
#[cfg(windows)]
pub mod windows;

pub use minisign_verify::PublicKey;
pub use semver::Version;

/// What the program is called, wherever people see it.
pub const NAME: &str = "Sanderling";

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
