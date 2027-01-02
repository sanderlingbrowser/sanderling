//! The part of calls that runs in the BROWSER process. Page processes have no sockets. They ask
//! here for each packet to be sent, and get those that arrive. A page process may have been taken
//! over, so nothing that it says is believed:
//!
//! - What it may send is decided by `filter.rs`, address by address.
//! - Everything it can make here is counted: sockets, addresses, names, questions, bytes.
//! - It is not told an address of this computer unless [`Page::show_addresses`] was called, by the
//!   browser, for a page that may use the camera or the microphone. As in Chrome, this keeps it
//!   from scripts, but not from a process that was taken over: that can ask who a name belongs to,
//!   which two pages of the same computer have to do to find each other.
//!
//! One thread does it all, for all pages.

mod filter;
mod mdns;

use std::collections::HashMap;
use std::io::{self, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use mio::net::{TcpStream, UdpSocket};
use mio::{Events, Interest, Poll, Token, Waker};
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};

use filter::{Budget, Filter, LONGEST_PACKET, is_possible};

/// A connection needs about three.
const MOST_SOCKETS: usize = 256;
const MOST_SOCKETS_OF_ALL: usize = 2048;
const MOST_STREAMS: usize = 32;
/// Bytes that a page wants to send and that we have not got to yet. More is lost, as it would be
/// in the network.
const MOST_WAITING: usize = 4 << 20;
/// What every order counts besides its data.
const WEIGHT: usize = 256;
/// Bytes that a page has got but not yet looked at.
const MOST_UNREAD: usize = 8 << 20;
const MOST_STREAM_BYTES: usize = 1 << 20;
const MOST_LOOKUPS: usize = 16;
const MOST_LOOKUPS_OF_ALL: usize = 32;
const CONNECT_TIME: Duration = Duration::from_secs(15);
const ASK_AGAIN: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// Chosen by the page.
pub type SocketId = u32;

/// What a page process asks for.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum ToRelay {
    /// Open a UDP socket. `Bound` or `Gone` answers.
    Bind {
        socket: SocketId,
        v6: bool,
    },
    /// Connect to a TURN server, with TLS if the name for its certificate is given. `Connected`
    /// or `Gone` answers.
    Connect {
        socket: SocketId,
        to: SocketAddr,
        tls: Option<String>,
    },
    /// One packet. On a connection `to` does not matter, and it must be one message of TURN.
    Send {
        socket: SocketId,
        to: SocketAddr,
        data: Vec<u8>,
    },
    Close {
        socket: SocketId,
    },
    /// Find the addresses of a server, or of a name that another browser made.
    Resolve {
        query: u32,
        name: String,
    },
    /// The page has dealt with this many bytes of `Received`.
    Took {
        bytes: usize,
    },
}

/// What a page process gets.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum FromRelay {
    /// `ip` is only there if the page may know it. Otherwise there is a name for it.
    Bound {
        socket: SocketId,
        port: u16,
        ip: Option<IpAddr>,
        name: Option<String>,
    },
    Connected {
        socket: SocketId,
    },
    /// It did not work, or it has ended.
    Gone {
        socket: SocketId,
    },
    Received {
        socket: SocketId,
        from: SocketAddr,
        data: Vec<u8>,
    },
    /// Empty if there are none.
    Resolved {
        query: u32,
        ips: Vec<IpAddr>,
    },
}

type Resolver = dyn Fn(&str) -> Vec<IpAddr> + Send + Sync;
type Allows = dyn Fn(SocketAddr) -> bool + Send + Sync;

#[derive(Clone, Default)]
pub struct Options {
    /// For `turns:` servers. Without it they cannot be used.
    pub tls: Option<Arc<rustls::ClientConfig>>,
    /// Finds addresses of servers, instead of the system. It may block.
    pub resolver: Option<Arc<Resolver>>,
    /// Whether pages may connect to this address by TCP. Other rules hold besides.
    pub may_connect: Option<Arc<Allows>>,
    /// Lets pages reach programs on this computer, and takes 127.0.0.1 if there is no network.
    pub loopback_for_tests: bool,
}

/// Runs until the last clone and the last [`Page`] are gone.
#[derive(Clone)]
pub struct Relay(Arc<Shared>);

struct Shared {
    orders: mpsc::Sender<Order>,
    waker: Arc<Waker>,
    next_page: AtomicUsize,
}

enum Order {
    Open {
        page: usize,
        events: Box<dyn FnMut(FromRelay) + Send>,
        visible: Arc<AtomicBool>,
        waiting: Arc<AtomicUsize>,
        unread: Arc<AtomicUsize>,
    },
    Page {
        page: usize,
        order: ToRelay,
    },
    Resolved {
        page: usize,
        query: u32,
        ips: Vec<IpAddr>,
    },
    End {
        page: usize,
    },
    Stop,
}

impl Drop for Shared {
    fn drop(&mut self) {
        _ = self.orders.send(Order::Stop);
        _ = self.waker.wake();
    }
}

/// The sockets of one page process. They close with it.
pub struct Page {
    relay: Relay,
    page: usize,
    visible: Arc<AtomicBool>,
    waiting: Arc<AtomicUsize>,
    unread: Arc<AtomicUsize>,
}

impl Relay {
    pub fn start(options: Options) -> io::Result<Relay> {
        let poll = Poll::new()?;
        let waker = Arc::new(Waker::new(poll.registry(), WAKER)?);
        let (orders, receiver) = mpsc::channel();
        // Lookups send their results. It must not keep the thread alive.
        let results = (orders.clone(), waker.clone());
        thread::Builder::new()
            .name("CallRelay".to_owned())
            .spawn(move || {
                State {
                    poll,
                    options,
                    results,
                    pages: HashMap::new(),
                    sockets: HashMap::new(),
                    next_token: FIRST_SOCKET,
                    names: Names::default(),
                    lookups: 0,
                    buffer: vec![0; 65536],
                }
                .run(&receiver)
            })?;
        let next_page = AtomicUsize::new(0);
        Ok(Relay(Arc::new(Shared {
            orders,
            waker,
            next_page,
        })))
    }

    /// `events` gets what the page is to be told. It is called on the thread of the relay, which
    /// serves all pages, so it MUST NOT BLOCK: if the channel to the page can fill up, it needs a
    /// thread of its own in between.
    pub fn page(&self, events: impl FnMut(FromRelay) + Send + 'static) -> Page {
        let page = self.0.next_page.fetch_add(1, Ordering::Relaxed);
        let visible = Arc::new(AtomicBool::new(false));
        let waiting = Arc::new(AtomicUsize::new(0));
        let unread = Arc::new(AtomicUsize::new(0));
        self.order(Order::Open {
            page,
            events: Box::new(events),
            visible: visible.clone(),
            waiting: waiting.clone(),
            unread: unread.clone(),
        });
        Page {
            relay: self.clone(),
            page,
            visible,
            waiting,
            unread,
        }
    }

    fn order(&self, order: Order) {
        _ = self.0.orders.send(order);
        _ = self.0.waker.wake();
    }
}

impl Page {
    /// Whether sockets opened from now on tell the page the address of this computer. Only the
    /// browser itself may decide that, by what the user has allowed the page.
    pub fn show_addresses(&self, visible: bool) {
        self.visible.store(visible, Ordering::Relaxed);
    }

    /// Does not wait.
    pub fn send(&self, order: ToRelay) {
        // This has to get through also when there is too much of everything else.
        if let ToRelay::Took { bytes } = order {
            let less = |unread: usize| Some(unread.saturating_sub(bytes));
            _ = self
                .unread
                .try_update(Ordering::Relaxed, Ordering::Relaxed, less);
            return;
        }
        let weight = weight(&order);
        // Without what was sent one can go on, but not without the rest.
        let most = match order {
            ToRelay::Send { .. } => MOST_WAITING,
            _ => 2 * MOST_WAITING,
        };
        if self.waiting.fetch_add(weight, Ordering::Relaxed) + weight > most {
            self.waiting.fetch_sub(weight, Ordering::Relaxed);
            return;
        }
        self.relay.order(Order::Page {
            page: self.page,
            order,
        });
    }
}

fn weight(order: &ToRelay) -> usize {
    WEIGHT
        + match order {
            ToRelay::Send { data, .. } => data.capacity(),
            ToRelay::Resolve { name, .. } => name.capacity(),
            ToRelay::Connect { tls, .. } => tls.as_ref().map_or(0, String::capacity),
            _ => 0,
        }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.relay.order(Order::End { page: self.page });
    }
}

const WAKER: Token = Token(0);
const NAMES: Token = Token(1);
const FIRST_SOCKET: usize = 2;

struct OpenPage {
    events: Box<dyn FnMut(FromRelay) + Send>,
    visible: Arc<AtomicBool>,
    waiting: Arc<AtomicUsize>,
    sockets: HashMap<SocketId, Token>,
    streams: usize,
    budget: Budget,
    unread: Arc<AtomicUsize>,
    lookups: usize,
    /// The names it was given, and for which addresses.
    names: Vec<(IpAddr, String)>,
}

struct Socket {
    page: usize,
    id: SocketId,
    filter: Filter,
    kind: SocketKind,
}

enum SocketKind {
    Datagrams {
        socket: UdpSocket,
        port: u16,
        v6: bool,
    },
    Stream(Box<Stream>),
}

struct Stream {
    stream: TcpStream,
    to: SocketAddr,
    tls: Option<rustls::ClientConnection>,
    since: Instant,
    connected: bool,
    incoming: Vec<u8>,
    outgoing: Vec<u8>,
}

struct State {
    poll: Poll,
    options: Options,
    results: (mpsc::Sender<Order>, Arc<Waker>),
    pages: HashMap<usize, OpenPage>,
    sockets: HashMap<Token, Socket>,
    next_token: usize,
    names: Names,
    lookups: usize,
    buffer: Vec<u8>,
}

/// Multicast DNS.
#[derive(Default)]
struct Names {
    socket: Option<UdpSocket>,
    tried: bool,
    ours: HashMap<String, IpAddr>,
    asked: Vec<Asked>,
    /// Since when, and how many answers we gave since then.
    answered: Option<(Instant, u32)>,
}

struct Asked {
    page: usize,
    query: u32,
    name: String,
    times: usize,
    next: Instant,
}

impl State {
    fn run(mut self, orders: &mpsc::Receiver<Order>) {
        let mut events = Events::with_capacity(256);
        // Those that may have more to read. The system only says so once.
        let mut unfinished: Vec<Token> = Vec::new();
        // Whether orders are left. Their wake-up call is used up.
        let mut more_orders = false;
        loop {
            let is_idle = unfinished.is_empty() && !more_orders;
            let wait = if is_idle {
                self.next_time()
            } else {
                Some(Duration::ZERO)
            };
            if let Err(error) = self.poll.poll(&mut events, wait)
                && error.kind() != io::ErrorKind::Interrupted
            {
                log::error!("Waiting for packets of calls failed: {error}");
                return;
            }
            for event in &events {
                if event.token() != WAKER && !unfinished.contains(&event.token()) {
                    unfinished.push(event.token());
                }
            }
            // Not for ever, so that incoming packets get their turn.
            more_orders = true;
            for _ in 0..1024 {
                match orders.try_recv() {
                    Ok(Order::Stop) => return,
                    Ok(order) => self.obey(order),
                    Err(_) => {
                        more_orders = false;
                        break;
                    }
                }
            }
            if !unfinished.is_empty() {
                let now = Instant::now();
                unfinished.retain(|token| match *token {
                    NAMES => {
                        self.read_names(now);
                        false
                    }
                    token => self.serve(token, now),
                });
            }
            self.keep_time();
        }
    }

    fn next_time(&self) -> Option<Duration> {
        let asked = self.names.asked.iter().map(|asked| asked.next);
        let streams = self
            .sockets
            .values()
            .filter_map(|socket| match &socket.kind {
                SocketKind::Stream(stream) if !stream.is_ready() => {
                    Some(stream.since + CONNECT_TIME)
                }
                _ => None,
            });
        let next = asked.chain(streams).min()?;
        Some(next.saturating_duration_since(Instant::now()) + Duration::from_millis(1))
    }

    fn keep_time(&mut self) {
        let now = Instant::now();
        let late = |socket: &Socket| match &socket.kind {
            SocketKind::Stream(stream) => !stream.is_ready() && now >= stream.since + CONNECT_TIME,
            _ => false,
        };
        let late: Vec<_> = self
            .sockets
            .iter()
            .filter(|(_, socket)| late(socket))
            .map(|(token, _)| *token)
            .collect();
        for token in late {
            self.lose(token);
        }
        self.ask_names(now);
    }

    fn tell(&mut self, page: usize, event: FromRelay) {
        if let Some(page) = self.pages.get_mut(&page) {
            (page.events)(event);
        }
    }

    fn obey(&mut self, order: Order) {
        match order {
            Order::Open {
                page,
                events,
                visible,
                waiting,
                unread,
            } => {
                let page_state = OpenPage {
                    events,
                    visible,
                    waiting,
                    sockets: HashMap::new(),
                    streams: 0,
                    budget: Budget::new(Instant::now()),
                    unread,
                    lookups: 0,
                    names: Vec::new(),
                };
                self.pages.insert(page, page_state);
            }
            Order::End { page } => {
                if let Some(page) = self.pages.remove(&page) {
                    for token in page.sockets.into_values() {
                        self.drop_socket(token);
                    }
                    for (_, name) in page.names {
                        self.names.ours.remove(&name);
                    }
                }
                self.names.asked.retain(|asked| asked.page != page);
            }
            Order::Resolved { page, query, ips } => {
                self.lookups -= 1;
                if let Some(page) = self.pages.get_mut(&page) {
                    page.lookups -= 1;
                }
                self.tell(page, FromRelay::Resolved { query, ips });
            }
            Order::Page { page, order } => {
                if let Some(state) = self.pages.get(&page) {
                    state.waiting.fetch_sub(weight(&order), Ordering::Relaxed);
                    self.obey_page(page, order);
                }
            }
            Order::Stop => {}
        }
    }

    fn obey_page(&mut self, page: usize, order: ToRelay) {
        match order {
            ToRelay::Send { socket, to, data } => self.send(page, socket, to, &data),
            // `Page::send` has dealt with it.
            ToRelay::Took { .. } => {}
            ToRelay::Bind { socket, v6 } => {
                let opened = self
                    .has_room(page, socket)
                    .then(|| open_datagrams(v6, &self.options));
                let Some(Ok((opened, port, ip))) = opened else {
                    return self.refuse(page, socket);
                };
                let kind = SocketKind::Datagrams {
                    socket: opened,
                    port,
                    v6,
                };
                if self.add(page, socket, kind).is_err() {
                    return self.refuse(page, socket);
                }
                let state = &self.pages[&page];
                let visible = state.visible.load(Ordering::Relaxed);
                let name = if visible {
                    None
                } else {
                    self.name_for(page, ip)
                };
                let ip = visible.then_some(ip);
                self.tell(
                    page,
                    FromRelay::Bound {
                        socket,
                        port,
                        ip,
                        name,
                    },
                );
            }
            ToRelay::Connect { socket, to, tls } => {
                if self.connect(page, socket, to, tls).is_none() {
                    self.refuse(page, socket);
                }
            }
            ToRelay::Close { socket } => {
                if let Some(state) = self.pages.get_mut(&page)
                    && let Some(token) = state.sockets.remove(&socket)
                {
                    self.drop_socket(token);
                }
            }
            ToRelay::Resolve { query, name } => self.resolve(page, query, name),
        }
    }

    fn refuse(&mut self, page: usize, socket: SocketId) {
        // One that is there already is not harmed by asking for it again.
        if self
            .pages
            .get(&page)
            .is_some_and(|page| !page.sockets.contains_key(&socket))
        {
            self.tell(page, FromRelay::Gone { socket });
        }
    }

    fn has_room(&self, page: usize, socket: SocketId) -> bool {
        let state = &self.pages[&page];
        !state.sockets.contains_key(&socket)
            && state.sockets.len() < MOST_SOCKETS
            && self.sockets.len() < MOST_SOCKETS_OF_ALL
    }

    fn add(&mut self, page: usize, id: SocketId, mut kind: SocketKind) -> io::Result<()> {
        let token = Token(self.next_token);
        self.next_token += 1;
        let registry = self.poll.registry();
        match &mut kind {
            SocketKind::Datagrams { socket, .. } => {
                registry.register(socket, token, Interest::READABLE)?
            }
            SocketKind::Stream(stream) => registry.register(
                &mut stream.stream,
                token,
                Interest::READABLE | Interest::WRITABLE,
            )?,
        }
        self.sockets.insert(
            token,
            Socket {
                page,
                id,
                filter: Filter::default(),
                kind,
            },
        );
        if let Some(page) = self.pages.get_mut(&page) {
            page.sockets.insert(id, token);
        }
        Ok(())
    }

    fn drop_socket(&mut self, token: Token) {
        let Some(mut socket) = self.sockets.remove(&token) else {
            return;
        };
        _ = match &mut socket.kind {
            SocketKind::Datagrams { socket, .. } => self.poll.registry().deregister(socket),
            SocketKind::Stream(stream) => {
                if let Some(page) = self.pages.get_mut(&socket.page) {
                    page.streams -= 1;
                }
                self.poll.registry().deregister(&mut stream.stream)
            }
        };
    }

    /// Closes it and tells the page.
    fn lose(&mut self, token: Token) {
        let Some(&Socket { page, id, .. }) = self.sockets.get(&token) else {
            return;
        };
        self.drop_socket(token);
        if let Some(state) = self.pages.get_mut(&page) {
            state.sockets.remove(&id);
        }
        self.tell(page, FromRelay::Gone { socket: id });
    }

    /// Whether anything at all may go there.
    fn can_reach(&self, to: SocketAddr, by_stream: bool) -> bool {
        if !is_possible(to) {
            return false;
        }
        if !to.ip().is_loopback() || self.options.loopback_for_tests {
            return true;
        }
        // Other programs on this computer trust what comes from it.
        !by_stream
            && self.sockets.values().any(|socket| match socket.kind {
                SocketKind::Datagrams { port, v6, .. } => port == to.port() && v6 == to.is_ipv6(),
                SocketKind::Stream(_) => false,
            })
    }

    fn send(&mut self, page: usize, id: SocketId, to: SocketAddr, data: &[u8]) {
        let now = Instant::now();
        let Some(&token) = self.pages.get(&page).and_then(|page| page.sockets.get(&id)) else {
            return;
        };
        let is_stream = match &self.sockets[&token].kind {
            SocketKind::Datagrams { v6, .. } if *v6 != to.is_ipv6() => return,
            SocketKind::Datagrams { .. } => false,
            SocketKind::Stream(_) => true,
        };
        // Where a stream goes was looked at when it was opened.
        if !is_stream && !self.can_reach(to, false) {
            return;
        }
        let (Some(state), Some(socket)) = (self.pages.get_mut(&page), self.sockets.get_mut(&token))
        else {
            return;
        };
        match &mut socket.kind {
            SocketKind::Datagrams { socket: sender, .. } => {
                if socket.filter.may_send(to, data, &mut state.budget, now) {
                    // If it does not work, the packet is lost, as any can be.
                    _ = sender.send_to(data, to);
                }
            }
            SocketKind::Stream(stream) => {
                if unit(data) != Some(Some(data.len()))
                    || stream.outgoing.len() + data.len() > MOST_STREAM_BYTES
                    || !socket
                        .filter
                        .may_send(stream.to, data, &mut state.budget, now)
                {
                    return;
                }
                stream.push(data);
                if stream.flush().is_err() {
                    self.lose(token);
                }
            }
        }
    }

    fn connect(
        &mut self,
        page: usize,
        id: SocketId,
        to: SocketAddr,
        tls: Option<String>,
    ) -> Option<()> {
        if !self.has_room(page, id)
            || self.pages[&page].streams >= MOST_STREAMS
            || !self.can_reach(to, true)
            || self.options.may_connect.as_ref().is_some_and(|may| !may(to))
        {
            return None;
        }
        let tls = match tls {
            None => None,
            Some(name) => {
                let name = ServerName::try_from(name).ok()?;
                Some(rustls::ClientConnection::new(self.options.tls.clone()?, name).ok()?)
            }
        };
        let stream = Stream {
            stream: TcpStream::connect(to).ok()?,
            to,
            tls,
            since: Instant::now(),
            connected: false,
            incoming: Vec::new(),
            outgoing: Vec::new(),
        };
        self.add(page, id, SocketKind::Stream(Box::new(stream)))
            .ok()?;
        self.pages.get_mut(&page)?.streams += 1;
        Some(())
    }

    /// Reads what has come. True if there may be more.
    fn serve(&mut self, token: Token, now: Instant) -> bool {
        let Some(socket) = self.sockets.get_mut(&token) else {
            return false;
        };
        let Some(page) = self.pages.get_mut(&socket.page) else {
            return false;
        };
        let give = |page: &mut OpenPage, filter: &mut Filter, from: SocketAddr, data: &[u8]| {
            if filter.may_receive(from, data, now)
                && page.unread.load(Ordering::Relaxed) + data.len() <= MOST_UNREAD
            {
                page.unread.fetch_add(data.len(), Ordering::Relaxed);
                (page.events)(FromRelay::Received {
                    socket: socket.id,
                    from,
                    data: data.to_vec(),
                });
            }
        };
        match &mut socket.kind {
            SocketKind::Datagrams {
                socket: receiver, ..
            } => {
                for _ in 0..64 {
                    match receiver.recv_from(&mut self.buffer) {
                        Ok((length, from)) if length <= LONGEST_PACKET => {
                            give(page, &mut socket.filter, from, &self.buffer[..length]);
                        }
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return false,
                        // Such as that an earlier packet did not arrive, on Windows.
                        Err(_) => {}
                    }
                }
                true
            }
            SocketKind::Stream(stream) => {
                let was_ready = stream.is_ready();
                let result = stream.serve(&mut self.buffer);
                if !was_ready && stream.is_ready() {
                    (page.events)(FromRelay::Connected { socket: socket.id });
                    // What may have waited for the handshake.
                    _ = stream.flush();
                }
                let mut used = 0;
                let broken = loop {
                    let rest = &stream.incoming[used..];
                    match unit(rest) {
                        None => break true,
                        Some(Some(length)) if rest.len() >= padded(rest, length) => {
                            let from = stream.to;
                            give(page, &mut socket.filter, from, &rest[..length]);
                            used += padded(rest, length);
                        }
                        _ => break false,
                    }
                };
                stream.incoming.drain(..used);
                match result {
                    Ok(more) if !broken => more,
                    _ => {
                        self.lose(token);
                        false
                    }
                }
            }
        }
    }

    fn resolve(&mut self, page: usize, query: u32, name: String) {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".local") || lower.ends_with(".local.") {
            if let Some(ip) = self.names.ours.get(&lower) {
                let ips = vec![*ip];
                return self.tell(page, FromRelay::Resolved { query, ips });
            }
            let of_page = self
                .names
                .asked
                .iter()
                .filter(|asked| asked.page == page)
                .count();
            if mdns::is_name(&lower) && of_page < MOST_LOOKUPS * 4 && self.open_names() {
                let now = Instant::now();
                self.names.asked.push(Asked {
                    page,
                    query,
                    name: lower,
                    times: 0,
                    next: now,
                });
                return self.ask_names(now);
            }
            return self.tell(
                page,
                FromRelay::Resolved {
                    query,
                    ips: Vec::new(),
                },
            );
        }
        let state = self.pages.get_mut(&page).expect("it has just asked");
        let is_fine = !name.is_empty()
            && name.len() <= 253
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte));
        if !is_fine || state.lookups >= MOST_LOOKUPS || self.lookups >= MOST_LOOKUPS_OF_ALL {
            return self.tell(
                page,
                FromRelay::Resolved {
                    query,
                    ips: Vec::new(),
                },
            );
        }
        let (results, waker) = self.results.clone();
        let resolver = self.options.resolver.clone();
        // The system can take long to answer.
        let looked_up = thread::Builder::new()
            .name("CallLookup".to_owned())
            .spawn(move || {
                let mut ips = match resolver {
                    Some(resolver) => resolver(&name),
                    None => (name.as_str(), 1)
                        .to_socket_addrs()
                        .map(|found| found.map(|address| address.ip()).collect())
                        .unwrap_or_default(),
                };
                ips.dedup();
                ips.truncate(16);
                _ = results.send(Order::Resolved { page, query, ips });
                _ = waker.wake();
            });
        match looked_up {
            Ok(_) => {
                state.lookups += 1;
                self.lookups += 1;
            }
            Err(_) => self.tell(
                page,
                FromRelay::Resolved {
                    query,
                    ips: Vec::new(),
                },
            ),
        }
    }

    // Names.

    fn name_for(&mut self, page: usize, ip: IpAddr) -> Option<String> {
        // Without it nobody could find us by the name. It is still better than the address.
        self.open_names();
        let state = self.pages.get_mut(&page)?;
        if let Some((_, name)) = state.names.iter().find(|(known, _)| *known == ip) {
            return Some(name.clone());
        }
        // A computer that moves from network to network for a long time.
        if state.names.len() >= 16 {
            let (_, oldest) = state.names.remove(0);
            self.names.ours.remove(&oldest);
        }
        let name = mdns::new_name();
        state.names.push((ip, name.clone()));
        self.names.ours.insert(name.clone(), ip);
        Some(name)
    }

    fn open_names(&mut self) -> bool {
        if self.names.socket.is_none() && !self.names.tried {
            self.names.tried = true;
            match open_multicast() {
                Ok(mut socket) => {
                    if self
                        .poll
                        .registry()
                        .register(&mut socket, NAMES, Interest::READABLE)
                        .is_ok()
                    {
                        self.names.socket = Some(socket);
                    }
                }
                Err(error) => {
                    log::warn!("Names for calls in the local network do not work: {error}")
                }
            }
        }
        self.names.socket.is_some()
    }

    fn ask_names(&mut self, now: Instant) {
        let mut failed = Vec::new();
        let Names { socket, asked, .. } = &mut self.names;
        asked.retain_mut(|asked| {
            if now < asked.next {
                return true;
            }
            let Some(wait) = ASK_AGAIN.get(asked.times) else {
                failed.push((asked.page, asked.query));
                return false;
            };
            asked.times += 1;
            asked.next = now + *wait;
            if let Some(socket) = socket {
                _ = socket.send_to(&mdns::question(&asked.name), mdns::GROUP);
            }
            true
        });
        for (page, query) in failed {
            self.tell(
                page,
                FromRelay::Resolved {
                    query,
                    ips: Vec::new(),
                },
            );
        }
    }

    fn read_names(&mut self, now: Instant) {
        // Our network may be full of them. What is beyond this waits for the next one to arrive.
        for _ in 0..256 {
            let Some(socket) = &self.names.socket else {
                return;
            };
            let (length, from) = match socket.recv_from(&mut self.buffer) {
                Ok(received) => received,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return,
                Err(_) => continue,
            };
            match mdns::read(&self.buffer[..length]) {
                Some(mdns::Read::Questions { id, asked }) => {
                    for question in asked {
                        let Some(ip) = self.names.ours.get(&question.name) else {
                            continue;
                        };
                        let (since, count) = self.names.answered.unwrap_or((now, 0));
                        let is_new = now.saturating_duration_since(since) > Duration::from_secs(1);
                        let (since, count) = if is_new { (now, 0) } else { (since, count) };
                        if count >= 50 {
                            continue;
                        }
                        let is_old = from.port() != mdns::PORT;
                        let Some(answer) = question.answer(&[*ip], is_old.then_some(id)) else {
                            continue;
                        };
                        self.names.answered = Some((since, count + 1));
                        let to = if is_old || question.only_me {
                            from
                        } else {
                            mdns::GROUP
                        };
                        _ = socket.send_to(&answer, to);
                    }
                }
                Some(mdns::Read::Answers(answers)) => {
                    let mut found = Vec::new();
                    self.names.asked.retain(|asked| {
                        let ips: Vec<_> = answers
                            .iter()
                            .filter(|(name, _)| *name == asked.name)
                            .map(|(_, ip)| *ip)
                            .take(4)
                            .collect();
                        let is_found = !ips.is_empty();
                        if is_found {
                            found.push((asked.page, asked.query, ips));
                        }
                        !is_found
                    });
                    for (page, query, ips) in found {
                        self.tell(page, FromRelay::Resolved { query, ips });
                    }
                }
                None => {}
            }
        }
    }
}

/// How long the TURN message at the start of `bytes` is, if that can be seen already. `None` if it
/// is not one.
fn unit(bytes: &[u8]) -> Option<Option<usize>> {
    let Some(&[first, _, high, low]) = bytes.first_chunk::<4>() else {
        return Some(None);
    };
    let length = usize::from(u16::from_be_bytes([high, low]));
    let length = match first {
        0..0x40 => length + crate::stun::HEADER,
        0x40..0x50 => length + 4,
        _ => return None,
    };
    // Data that a relay passes on can be as long as a packet.
    (length <= LONGEST_PACKET).then_some(Some(length))
}

/// Data is filled up on streams, so that the next message begins at a multiple of four.
fn padded(bytes: &[u8], length: usize) -> usize {
    if bytes[0] >= 0x40 {
        length.next_multiple_of(4)
    } else {
        length
    }
}

impl Stream {
    fn is_ready(&self) -> bool {
        self.connected && self.tls.as_ref().is_none_or(|tls| !tls.is_handshaking())
    }

    fn push(&mut self, data: &[u8]) {
        self.outgoing.extend(data);
        let length = self.outgoing.len() + padded(data, data.len()) - data.len();
        self.outgoing.resize(length, 0);
    }

    /// Hands to the system what it takes now.
    fn flush(&mut self) -> io::Result<()> {
        if !self.is_ready() && self.tls.is_none() {
            return Ok(());
        }
        let Some(tls) = &mut self.tls else {
            return write_some(&mut self.stream, &mut self.outgoing);
        };
        loop {
            while tls.wants_write() {
                match tls.write_tls(&mut self.stream) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(_) => {}
                    Err(error) if is_later(&error) => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
            if tls.is_handshaking() || self.outgoing.is_empty() {
                return Ok(());
            }
            let taken = tls.writer().write(&self.outgoing)?;
            self.outgoing.drain(..taken);
            if taken == 0 {
                return Ok(());
            }
        }
    }

    /// Reads and writes. True if there may be more to read.
    fn serve(&mut self, buffer: &mut [u8]) -> io::Result<bool> {
        if !self.connected {
            if let Some(error) = self.stream.take_error()? {
                return Err(error);
            }
            match self.stream.peer_addr() {
                Ok(_) => self.connected = true,
                Err(error) if error.kind() == io::ErrorKind::NotConnected => return Ok(false),
                Err(error) => return Err(error),
            }
            _ = self.stream.set_nodelay(true);
        }
        self.flush()?;
        for _ in 0..4 {
            let Some(tls) = &mut self.tls else {
                match self.stream.read(buffer) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(length) => self.incoming.extend(&buffer[..length]),
                    Err(error) if is_later(&error) => return Ok(false),
                    Err(error) => return Err(error),
                }
                continue;
            };
            match tls.read_tls(&mut self.stream) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(_) => {}
                Err(error) if is_later(&error) => return Ok(false),
                Err(error) => return Err(error),
            }
            let state = tls.process_new_packets().map_err(io::Error::other)?;
            // As much as there is, so it does not wait.
            let mut left = state.plaintext_bytes_to_read();
            while left > 0 {
                let most = left.min(buffer.len());
                let length = tls.reader().read(&mut buffer[..most])?;
                self.incoming.extend(&buffer[..length]);
                left -= length;
            }
            self.flush()?;
        }
        Ok(true)
    }
}

fn is_later(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

fn write_some(stream: &mut TcpStream, outgoing: &mut Vec<u8>) -> io::Result<()> {
    while !outgoing.is_empty() {
        match stream.write(outgoing) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(length) => _ = outgoing.drain(..length),
            Err(error) if is_later(&error) => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// A socket for all networks, and the address that the other side would most likely see. It is the
/// one that leads to the internet; other networks of this computer are not told, as Chrome does it
/// for pages without a camera.
fn open_datagrams(v6: bool, options: &Options) -> io::Result<(UdpSocket, u16, IpAddr)> {
    let ip = way_out(v6).or_else(|error| match (options.loopback_for_tests, v6) {
        (true, false) => Ok(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        _ => Err(error),
    })?;
    let domain = if v6 {
        socket2::Domain::IPV6
    } else {
        socket2::Domain::IPV4
    };
    let socket = socket2::Socket::new(domain, socket2::Type::DGRAM, None)?;
    if v6 {
        socket.set_only_v6(true)?;
    }
    // A key frame is a hundred packets at once.
    _ = socket.set_recv_buffer_size(1 << 20);
    _ = socket.set_send_buffer_size(1 << 20);
    let any = if v6 {
        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
    } else {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    };
    socket.bind(&SocketAddr::new(any, 0).into())?;
    socket.set_nonblocking(true)?;
    let socket = UdpSocket::from_std(socket.into());
    let port = socket.local_addr()?.port();
    Ok((socket, port, ip))
}

/// The system knows by which address it would go to the internet. Nothing is sent for this.
fn way_out(v6: bool) -> io::Result<IpAddr> {
    let (from, to) = match v6 {
        true => ("[::]:0", "[2001:4860:4860::8888]:443"),
        false => ("0.0.0.0:0", "8.8.8.8:443"),
    };
    let socket = std::net::UdpSocket::bind(from)?;
    socket.connect(to)?;
    let ip = socket.local_addr()?.ip();
    let is_local = match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_link_local() || ip.is_unspecified(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unspecified(),
    };
    if is_local {
        Err(io::ErrorKind::AddrNotAvailable.into())
    } else {
        Ok(ip)
    }
}

fn open_multicast() -> io::Result<UdpSocket> {
    let interface = match way_out(false) {
        Ok(IpAddr::V4(ip)) => ip,
        _ => Ipv4Addr::UNSPECIFIED,
    };
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)?;
    // The system has a service of its own at this port.
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, mdns::PORT)).into())?;
    let IpAddr::V4(group) = mdns::GROUP.ip() else {
        unreachable!("it is an IPv4 address")
    };
    socket.join_multicast_v4(&group, &interface)?;
    if !interface.is_unspecified() {
        socket.set_multicast_if_v4(&interface)?;
    }
    // Another browser on this computer may ask.
    socket.set_multicast_loop_v4(true)?;
    socket.set_multicast_ttl_v4(255)?;
    socket.set_nonblocking(true)?;
    Ok(UdpSocket::from_std(socket.into()))
}
