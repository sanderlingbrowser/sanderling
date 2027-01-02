/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The calls of one page: its way to the relay in the browser process, and which connections must
//! not be forgotten.

use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use embedder_traits::EmbedderMsg;
use sanderling_calls::relay::ToRelay;
use sanderling_calls::{Calls, Config, ErrorKind, Event, Handle, Peer};
use sanderling_media::call::CallMedia;
use script_bindings::cell::DomRefCell;
use servo_base::generic_channel::{self, GenericCallback};

use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::rtcpeerconnection::RTCPeerConnection;
use crate::dom::window::Window;

/// Messages of data channels that the page has not looked at yet. If the other side sends faster
/// than the page takes them, the channel closes in the end.
const MOST_UNREAD: usize = 256 << 20;

pub(crate) fn error_of(error: sanderling_calls::Error) -> Error {
    let message = error.message;
    match error.kind {
        ErrorKind::InvalidState => Error::InvalidState(Some(message)),
        ErrorKind::InvalidAccess => Error::InvalidAccess(Some(message)),
        ErrorKind::InvalidModification => Error::InvalidModification(Some(message)),
        ErrorKind::NotSupported => Error::NotSupported(Some(message)),
        ErrorKind::Operation | ErrorKind::SdpSyntax { .. } => Error::Operation(Some(message)),
        ErrorKind::Syntax => Error::Syntax(Some(message)),
        ErrorKind::Type => Error::Type(CString::new(message).unwrap_or_default()),
        ErrorKind::Range => Error::Range(CString::new(message).unwrap_or_default()),
    }
}

#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct PageCalls {
    #[no_trace]
    #[ignore_malloc_size_of = "is in sanderling-calls"]
    calls: RefCell<Option<Calls>>,
    last: Cell<u64>,
    /// Those that do something in the network. They go on also if the page has forgotten them.
    busy: DomRefCell<Vec<Dom<RTCPeerConnection>>>,
}

impl PageCalls {
    /// Makes a connection. Its number is what `find` knows it by.
    pub(crate) fn peer(
        &self,
        window: &Window,
        config: &Config,
        media: &CallMedia,
    ) -> Fallible<(u64, Peer)> {
        let mut calls = self.calls.borrow_mut();
        if calls.is_none() {
            let started = start(window);
            *calls = Some(started.map_err(|error| Error::Operation(Some(error.to_string())))?);
        }
        let calls = calls.as_mut().expect("just made");
        let number = self.last.get() + 1;
        self.last.set(number);

        let task_source =
            window.as_global_scope().task_manager().networking_task_source().to_sendable();
        let trusted = Trusted::new(window);
        let media = media.clone();
        let unread = Arc::new(AtomicUsize::new(0));
        let handle: Arc<OnceLock<Handle>> = Default::default();
        let known = handle.clone();
        let peer = calls.peer(config, move |event| {
            let Some(event) = media.hear(event) else {
                return;
            };
            let size = match &event {
                Event::ChannelMessage { channel, data, .. } => {
                    let size = data.len() + size_of::<Event>();
                    if unread.fetch_add(size, Ordering::Relaxed) > MOST_UNREAD {
                        unread.fetch_sub(size, Ordering::Relaxed);
                        if let Some(handle) = known.get() {
                            handle.close_channel(*channel);
                        }
                        return;
                    }
                    size
                },
                _ => 0,
            };
            let trusted = trusted.clone();
            let unread = unread.clone();
            task_source.queue(task!(call_event: move |cx| {
                unread.fetch_sub(size, Ordering::Relaxed);
                let window = trusted.root();
                if let Some(connection) = window.calls().find(number) {
                    connection.heard(cx, event);
                }
            }));
        });
        let peer = peer.map_err(error_of)?;
        _ = handle.set(peer.handle().clone());
        Ok((number, peer))
    }

    pub(crate) fn find(&self, number: u64) -> Option<DomRoot<RTCPeerConnection>> {
        let busy = self.busy.borrow();
        let found = busy.iter().find(|connection| connection.number() == number)?;
        Some(DomRoot::from_ref(&**found))
    }

    pub(crate) fn keep(&self, connection: &RTCPeerConnection) {
        let mut busy = self.busy.borrow_mut();
        if !busy.iter().any(|other| other.number() == connection.number()) {
            busy.push(Dom::from_ref(connection));
        }
    }

    pub(crate) fn forget(&self, connection: &RTCPeerConnection) {
        self.busy.borrow_mut().retain(|other| other.number() != connection.number());
    }

    /// Whether the page is in a call. That can be without any sound or picture.
    pub(crate) fn is_connected(&self) -> bool {
        let busy = self.busy.borrow();
        busy.iter().any(|connection| connection.is_connected())
    }

    /// Of a page that has gone. Returns whether there was anything to close.
    pub(crate) fn close_all(&self) -> bool {
        let busy: Vec<_> = self.busy.borrow().iter().map(|busy| DomRoot::from_ref(&**busy)).collect();
        for connection in &busy {
            connection.shut();
        }
        // The sockets close with this.
        *self.calls.borrow_mut() = None;
        !busy.is_empty()
    }
}

fn start(window: &Window) -> io::Result<Calls> {
    Calls::start(|inbox| {
        let events = GenericCallback::new(move |event| {
            if let Ok(event) = event {
                inbox.received(event);
            }
        });
        let orders = generic_channel::channel::<ToRelay>();
        // Without the browser there are no candidates, and nothing else is wrong.
        let sender = events.ok().zip(orders).map(|(events, (sender, orders))| {
            window.send_to_embedder(EmbedderMsg::OpenCalls(
                window.webview_id(),
                window.as_global_scope().origin().immutable().clone(),
                orders,
                events,
            ));
            sender
        });
        move |order: ToRelay| {
            if let Some(sender) = &sender {
                _ = sender.send(order);
            }
        }
    })
}

/// Milliseconds since 1970, as in statistics.
pub(crate) fn now() -> f64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0.0, |since| since.as_micros() as f64 / 1000.0)
}
