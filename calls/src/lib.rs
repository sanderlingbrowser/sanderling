//! Calls: everything of WebRTC but the codecs and the objects that pages see.
//!
//! It is in two parts. [`Calls`] and its [`Peer`]s run in the process of the page, which has no
//! sockets: descriptions, ICE, DTLS, SRTP, SCTP, and TURN. [`relay`] runs in the browser process,
//! owns the sockets, and lets through only what a page may do in the network. [`relay::ToRelay`]
//! and [`relay::FromRelay`] go between them.
//!
//! Sound and pictures go in and out [`Encoded`].

#[cfg(test)]
extern crate self as sanderling_calls;

mod candidate;
mod certificate;
mod codec;
mod crypto;
mod engine;
mod gather;
mod peer;
pub mod relay;
mod sdp;
mod servers;
mod session;
mod stun;
#[cfg(test)]
mod tests;
mod turn;
mod types;

pub use certificate::Certificate;
pub use codec::{header_extensions, usual_codecs};
pub use engine::Network;
pub use peer::{Calls, Handle, Inbox, Peer};
pub use session::{Sending, Session, Transceiver};
pub use types::*;
