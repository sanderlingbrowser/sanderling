//! What the page process works with: [`Calls`] for the page, and a [`Peer`] for each
//! `RTCPeerConnection`.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::certificate::Certificate;
use crate::engine::{Command, Engine, Found, Net, Network, Waiting};
use crate::relay::{FromRelay, ToRelay};
use crate::sdp::with_candidates;
use crate::servers;
use crate::session::{LARGEST_MESSAGE, Session};
use crate::types::*;

/// Bytes that were given to a peer and have not left it. Sites look at `bufferedAmount`, and those
/// that do not get an error, as in other browsers.
const MOST_WAITING: usize = 32 << 20;
/// Pictures and sound that come late are of no use.
const MOST_MEDIA_WAITING: usize = 8 << 20;
const MOST_PEERS: usize = 500;

enum Input {
    New(u32, Box<Engine>),
    Peer(u32, Command),
    Relay(FromRelay),
    Stop,
}

/// Runs all connections of a page, on one thread: none of them has much to do, since encoding and
/// decoding are elsewhere, and a site with many of them would have many threads otherwise.
pub struct Calls {
    inbox: Inbox,
    next: u32,
    open: Arc<AtomicUsize>,
}

/// Takes what the browser process says.
#[derive(Clone)]
pub struct Inbox(mpsc::Sender<Input>);

impl Inbox {
    /// Does not wait.
    pub fn received(&self, event: FromRelay) {
        _ = self.0.send(Input::Relay(event));
    }
}

impl Calls {
    /// `connect` makes the way to the browser process, which has to give its answers to the
    /// [`Inbox`]. In one process it is `|inbox| relay.page(move |event| inbox.received(event))`.
    pub fn start<N: Network + 'static>(connect: impl FnOnce(Inbox) -> N) -> std::io::Result<Calls> {
        let (sender, inputs) = mpsc::channel();
        let inbox = Inbox(sender);
        let network = Box::new(connect(inbox.clone()));
        let open = Arc::new(AtomicUsize::new(0));
        let count = open.clone();
        thread::Builder::new()
            .name("Calls".to_owned())
            .spawn(move || run(&inputs, network, &count))?;
        Ok(Calls {
            inbox,
            next: 0,
            open,
        })
    }

    /// A new connection. `events` is called on the thread of the calls and must not block.
    pub fn peer(
        &mut self,
        config: &Config,
        events: impl Fn(Event) + Send + 'static,
    ) -> Result<Peer, Error> {
        let servers = servers::read(&config.servers)?;
        let certificate = match &config.certificate {
            Some(certificate) if certificate.has_expired() => {
                return Err(Error::new(
                    ErrorKind::InvalidAccess,
                    "the certificate has expired",
                ));
            }
            Some(certificate) => certificate.clone(),
            None => Certificate::generate(None)?,
        };
        if self.open.load(Ordering::Relaxed) >= MOST_PEERS {
            return Err(Error::new(
                ErrorKind::Operation,
                "there are too many connections",
            ));
        }
        self.open.fetch_add(1, Ordering::Relaxed);
        self.next += 1;
        let found = Arc::new(Mutex::new(Found::default()));
        let waiting = Arc::new(Waiting::default());
        let session = Session::new(&config.codecs, &certificate.fingerprint());
        let engine = Engine::new(
            Box::new(events),
            found.clone(),
            waiting.clone(),
            certificate.clone(),
            servers,
            config.only_relays,
        );
        let handle = Handle {
            inbox: self.inbox.clone(),
            peer: self.next,
            waiting,
        };
        _ = self.inbox.0.send(Input::New(self.next, Box::new(engine)));
        Ok(Peer {
            session,
            handle,
            found,
            certificate,
            next_channel: 0,
            negotiated: HashMap::new(),
        })
    }
}

impl Drop for Calls {
    fn drop(&mut self) {
        _ = self.inbox.0.send(Input::Stop);
    }
}

/// Sends to a peer from any thread, such as that of an encoder.
#[derive(Clone)]
pub struct Handle {
    inbox: Inbox,
    peer: u32,
    waiting: Arc<Waiting>,
}

impl Handle {
    fn command(&self, command: Command) {
        _ = self.inbox.0.send(Input::Peer(self.peer, command));
    }

    /// Sends a picture or a packet of sound. It is dropped if the connection is not there yet, or
    /// if it does not go on.
    pub fn write(&self, encoded: Encoded) {
        let length = encoded.data.len();
        if self.waiting.media.fetch_add(length, Ordering::Relaxed) + length > MOST_MEDIA_WAITING {
            self.waiting.media.fetch_sub(length, Ordering::Relaxed);
            return;
        }
        self.command(Command::Write(encoded));
    }

    /// Asks the other side for a key frame, when a decoder cannot go on.
    pub fn request_key_frame(&self, mid: Arc<str>, rid: Option<Arc<str>>) {
        self.command(Command::RequestKeyFrame { mid, rid });
    }

    /// What all encoders together would like to send, in bits per second. The network is tried up
    /// to that.
    pub fn want_bitrate(&self, bitrate: u64) {
        self.command(Command::WantedBitrate(bitrate));
    }

    /// `send()` of a channel. The caller counts `bufferedAmount` up; [`Event::ChannelSent`] says
    /// by how much it goes down.
    pub fn send(&self, channel: ChannelId, binary: bool, data: Vec<u8>) -> Result<(), Error> {
        let length = data.len();
        if self.waiting.data.fetch_add(length, Ordering::Relaxed) + length > MOST_WAITING {
            self.waiting.data.fetch_sub(length, Ordering::Relaxed);
            return Err(Error::new(
                ErrorKind::Operation,
                "too much is waiting to be sent",
            ));
        }
        self.command(Command::Send {
            channel,
            binary,
            data,
        });
        Ok(())
    }

    /// Closes a channel once all is sent. [`Event::ChannelClosed`] follows.
    pub fn close_channel(&self, channel: ChannelId) {
        self.command(Command::CloseChannel(channel));
    }

    /// Plays one tone of `RTCDTMFSender`: 0 to 9, * is 10, # is 11, and A to D are 12 to 15.
    pub fn send_tone(&self, mid: Arc<str>, event: u8, duration: Duration) {
        self.command(Command::Tone {
            mid,
            event: event.min(15),
            duration,
        });
    }

    /// `reply` is called on the thread of the calls.
    pub fn stats(&self, reply: impl FnOnce(Stats) + Send + 'static) {
        self.command(Command::Stats(Box::new(reply)));
    }
}

/// An `RTCPeerConnection` without its objects. What is asked of it is answered at once; what
/// happens in the network comes as [`Event`]s. All about transceivers is in [`Session`], and all
/// that sends in [`Handle`].
pub struct Peer {
    session: Session,
    handle: Handle,
    found: Arc<Mutex<Found>>,
    certificate: Certificate,
    next_channel: u32,
    negotiated: HashMap<u16, ChannelId>,
}

impl Deref for Peer {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.session
    }
}

impl DerefMut for Peer {
    fn deref_mut(&mut self) -> &mut Session {
        &mut self.session
    }
}

impl Peer {
    pub fn handle(&self) -> &Handle {
        &self.handle
    }

    pub fn certificate(&self) -> &Certificate {
        &self.certificate
    }

    fn pass_on_orders(&mut self) {
        for order in self.session.take_orders() {
            self.handle.command(Command::Order(order));
        }
    }

    /// `setLocalDescription()`. `kind` is missing if it was called without an argument, and the
    /// text can be empty for the description that was made last.
    pub fn set_local(&mut self, kind: Option<SdpType>, text: &str) -> Result<Vec<Change>, Error> {
        let result = self.session.set_local(kind, text);
        self.pass_on_orders();
        result
    }

    /// `setRemoteDescription()`. In the state `HaveLocalOffer` an offer takes our own back first,
    /// as "perfect negotiation" wants it.
    pub fn set_remote(&mut self, kind: SdpType, text: &str) -> Result<Vec<Change>, Error> {
        let result = self.session.set_remote(kind, text);
        self.pass_on_orders();
        result
    }

    /// `addIceCandidate()`. `None` or an empty candidate is the end.
    pub fn add_candidate(&mut self, candidate: Option<&IceCandidate>) -> Result<(), Error> {
        let result = self.session.add_candidate(candidate);
        self.pass_on_orders();
        result
    }

    /// `currentLocalDescription` or `pendingLocalDescription`, with the candidates found so far.
    pub fn local_description(&self, pending: bool) -> Option<Description> {
        let mut description = self.session.description(true, pending)?;
        let found = self.found.lock().expect("nobody panics with it");
        let ufrag = Session::ufrag_of(&description.sdp);
        let round = found
            .0
            .iter()
            .find(|round| Some(round.ufrag.as_str()) == ufrag);
        if let Some(round) = round.filter(|round| !round.lines.is_empty() || round.is_complete) {
            let lines: Vec<_> = round
                .lines
                .iter()
                .map(|line| (Some(round.mid.clone()), line.clone()))
                .collect();
            description.sdp = with_candidates(&description.sdp, &lines, round.is_complete);
        }
        Some(description)
    }

    pub fn remote_description(&self, pending: bool) -> Option<Description> {
        self.session.description(false, pending)
    }

    /// `createDataChannel()`
    pub fn create_channel(&mut self, options: ChannelOptions) -> Result<ChannelId, Error> {
        if self.session.state == SignalingState::Closed {
            return Err(Error::new(
                ErrorKind::InvalidState,
                "the connection is closed",
            ));
        }
        if options.label.len() > 65_535 || options.protocol.len() > 65_535 {
            return Err(Error::new(
                ErrorKind::Type,
                "the label or the protocol is too long",
            ));
        }
        let id = ChannelId(self.next_channel);
        if let Some(number) = options.negotiated {
            if number == 65_535 {
                return Err(Error::new(ErrorKind::Type, "the id is too large"));
            }
            if self.negotiated.contains_key(&number) {
                return Err(Error::new(ErrorKind::Operation, "the id is already in use"));
            }
            self.negotiated.insert(number, id);
        }
        self.next_channel += 2;
        self.session.want_data();
        self.handle.command(Command::OpenChannel {
            channel: id,
            options,
        });
        Ok(id)
    }

    /// To be called for [`Event::ChannelClosed`], so that a negotiated id can be used again.
    pub fn forget_channel(&mut self, channel: ChannelId) {
        self.negotiated.retain(|_, known| *known != channel);
    }

    /// The largest message that `send()` may take, for `sctp.maxMessageSize`.
    pub fn largest_message(&self) -> u32 {
        self.session.largest_message().unwrap_or(LARGEST_MESSAGE)
    }

    /// `setConfiguration()`. It counts from the next time that candidates are looked for.
    pub fn configure(&mut self, servers: &[IceServer], only_relays: bool) -> Result<(), Error> {
        let servers = servers::read(servers)?;
        self.handle.command(Command::Configure {
            servers,
            only_relays,
        });
        Ok(())
    }

    /// `close()`. [`Event::Closed`] is the last event.
    pub fn close(&mut self) {
        if self.session.state != SignalingState::Closed {
            self.session.close();
            self.handle.command(Command::Close);
        }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.close();
    }
}

fn run(inputs: &mpsc::Receiver<Input>, network: Box<dyn Network>, open: &AtomicUsize) {
    let mut net = Net {
        network,
        next: 0,
        owners: HashMap::new(),
        peer: 0,
    };
    let mut peers: HashMap<u32, Box<Engine>> = HashMap::new();
    let mut took = 0;
    loop {
        let next = peers.values().filter_map(|engine| engine.next_time()).min();
        let input = match next {
            Some(next) => inputs.recv_timeout(next.saturating_duration_since(Instant::now())),
            None => inputs
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        let mut input = match input {
            Ok(input) => Some(input),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        // Then what else is there, but the clocks must not wait for ever.
        let mut count = 0;
        while let Some(this) = input.take() {
            let now = Instant::now();
            match this {
                Input::New(id, engine) => _ = peers.insert(id, engine),
                Input::Peer(id, command) => {
                    work(&mut peers, id, &mut net, open, |engine, net| {
                        engine.command(command, now, net)
                    });
                }
                Input::Relay(event) => {
                    let id = match &event {
                        FromRelay::Received { data, socket, .. } => {
                            took += data.len();
                            *socket
                        }
                        FromRelay::Bound { socket, .. }
                        | FromRelay::Connected { socket }
                        | FromRelay::Gone { socket } => *socket,
                        FromRelay::Resolved { query, .. } => *query,
                    };
                    if let Some(id) = net.owners.get(&id).copied() {
                        work(&mut peers, id, &mut net, open, |engine, net| {
                            engine.heard(event, now, net);
                        });
                    }
                }
                Input::Stop => {
                    for id in peers.keys().copied().collect::<Vec<_>>() {
                        work(&mut peers, id, &mut net, open, |engine, net| {
                            engine.close(now, net)
                        });
                    }
                    return;
                }
            }
            count += 1;
            if count < 256 {
                input = inputs.try_recv().ok();
            }
        }
        if took > 0 {
            net.send(ToRelay::Took {
                bytes: std::mem::take(&mut took),
            });
        }
        let now = Instant::now();
        let due = |engine: &Engine| engine.next_time().is_some_and(|next| next <= now);
        for id in peers
            .iter()
            .filter(|(_, e)| due(e))
            .map(|(id, _)| *id)
            .collect::<Vec<_>>()
        {
            work(&mut peers, id, &mut net, open, |engine, net| {
                engine.advance(now, net)
            });
        }
    }
}

/// Lets a connection do something. `str0m` has assertions that the other side might find a way to
/// break; then only this connection has failed.
fn work(
    peers: &mut HashMap<u32, Box<Engine>>,
    id: u32,
    net: &mut Net,
    open: &AtomicUsize,
    what: impl FnOnce(&mut Engine, &mut Net),
) {
    let Some(engine) = peers.get_mut(&id) else {
        return;
    };
    net.peer = id;
    if catch_unwind(AssertUnwindSafe(|| what(engine, net))).is_err() {
        log::error!("A call has failed in a way that it should not");
        if catch_unwind(AssertUnwindSafe(|| engine.fail())).is_err() {
            engine.is_closed = true;
        }
    }
    if engine.is_closed {
        peers.remove(&id);
        net.owners.retain(|_, owner| *owner != id);
        open.fetch_sub(1, Ordering::Relaxed);
    }
}
