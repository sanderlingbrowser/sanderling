//! Makes and uses passkeys where the system has no window for them, which Windows has: on this
//! computer, on security keys that are plugged in, and on phones. README.md says how each works,
//! and what protects it.

#[cfg(not(windows))]
mod asking;
#[cfg(not(windows))]
mod cbor;
#[cfg(not(windows))]
mod crypto;
#[cfg(not(windows))]
mod ctap;
#[cfg(not(windows))]
mod flow;
#[cfg(not(windows))]
mod hid;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(windows))]
mod own;
#[cfg(not(windows))]
mod person;
#[cfg(not(windows))]
mod phone;
mod step;
#[cfg(all(test, not(windows)))]
mod tests;
#[cfg(not(windows))]
mod u2f;

#[cfg(not(windows))]
pub use asking::{Asking, Outside, Plugged, Verified, keeps_passkeys};
#[cfg(not(windows))]
pub use ctap::Trouble;
#[cfg(not(windows))]
pub use hid::{Piece, Wire};
#[cfg(not(windows))]
pub use own::{Passkey, Store, Unusable};
#[cfg(not(windows))]
pub use phone::{NoRadio, PROTOCOL as TUNNEL_PROTOCOL, Radio, Tunnel};
pub use step::{Icon, Reply, Step};
