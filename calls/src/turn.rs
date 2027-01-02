//! Our side of TURN (RFC 8656): a server that passes packets on, for networks that let nothing else
//! through. It does no input or output; [`Allocation::poll`] says what to send to the server.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use crate::crypto::turn_key;
use crate::stun::*;

const LIFE: u32 = 600;
const KEEP_ALIVE: Duration = Duration::from_secs(25);
/// Permissions last five minutes, and a binding renews its own.
const RENEW_CHANNEL: Duration = Duration::from_secs(240);
const FIRST_WAIT: Duration = Duration::from_millis(500);
const MOST_TRIES: u32 = 5;
const STREAM_WAIT: Duration = Duration::from_secs(9);
const MOST_PEERS: usize = 256;
const MOST_WAITING: usize = 16;

#[derive(Debug, PartialEq, Eq)]
pub enum TurnEvent {
    Allocated {
        relayed: SocketAddr,
        mapped: Option<SocketAddr>,
    },
    /// Nothing works any more, or never did.
    Failed {
        code: u16,
        text: String,
    },
    Data {
        from: SocketAddr,
        data: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    Allocate,
    Refresh,
    Bind(SocketAddr),
    Permit(SocketAddr),
    KeepAlive,
}

struct Request {
    purpose: Purpose,
    id: Id,
    bytes: Vec<u8>,
    signed: bool,
    tries: u32,
    next: Instant,
    /// How often the server gave us another nonce for it.
    stale: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    Asking,
    Channel,
    /// The server knows no channels, so each packet carries the address.
    Permitted,
    Refused,
}

struct Peer {
    address: SocketAddr,
    channel: u16,
    way: Way,
    renew: Instant,
    used: bool,
    waiting: VecDeque<Vec<u8>>,
}

pub struct Allocation {
    username: String,
    password: String,
    is_stream: bool,
    realm: String,
    nonce: Vec<u8>,
    key: Option<[u8; 16]>,
    requests: Vec<Request>,
    peers: Vec<Peer>,
    out: VecDeque<Vec<u8>>,
    events: VecDeque<TurnEvent>,
    is_ready: bool,
    is_over: bool,
    refresh: Instant,
    keep_alive: Instant,
}

impl Allocation {
    /// `is_stream`: over TCP or TLS nothing gets lost, so nothing is sent twice.
    pub fn new(username: &str, password: &str, is_stream: bool, now: Instant) -> Allocation {
        let mut allocation = Allocation {
            username: username.to_owned(),
            password: password.to_owned(),
            is_stream,
            realm: String::new(),
            nonce: Vec::new(),
            key: None,
            requests: Vec::new(),
            peers: Vec::new(),
            out: VecDeque::new(),
            events: VecDeque::new(),
            is_ready: false,
            is_over: false,
            refresh: now,
            keep_alive: now + KEEP_ALIVE,
        };
        allocation.ask(Purpose::Allocate, 0, now);
        allocation
    }

    pub fn poll(&mut self) -> Option<Vec<u8>> {
        self.out.pop_front()
    }

    pub fn event(&mut self) -> Option<TurnEvent> {
        self.events.pop_front()
    }

    pub fn next_time(&self) -> Option<Instant> {
        if self.is_over {
            return None;
        }
        let requests = self.requests.iter().map(|request| request.next);
        let peers = self
            .peers
            .iter()
            .filter(|peer| peer.way != Way::Refused)
            .map(|peer| peer.renew);
        let ready = self.is_ready.then(|| self.refresh.min(self.keep_alive));
        requests.chain(peers).chain(ready).min()
    }

    fn ask(&mut self, purpose: Purpose, stale: u32, now: Instant) {
        self.requests.retain(|request| request.purpose != purpose);
        let method = match purpose {
            Purpose::Allocate => ALLOCATE,
            Purpose::Refresh => REFRESH,
            Purpose::Bind(_) => CHANNEL_BIND,
            Purpose::Permit(_) => CREATE_PERMISSION,
            Purpose::KeepAlive => BINDING,
        };
        let mut writer = Writer::new(Class::Request, method);
        match purpose {
            Purpose::Allocate => {
                // UDP between the server and the other side, whatever is between it and us.
                writer = writer
                    .attribute(REQUESTED_TRANSPORT, &[17, 0, 0, 0])
                    .attribute(LIFETIME, &LIFE.to_be_bytes());
            }
            Purpose::Refresh => writer = writer.attribute(LIFETIME, &LIFE.to_be_bytes()),
            Purpose::Bind(peer) => {
                let channel = self.peers.iter().find(|known| known.address == peer);
                let [high, low] = channel.map_or(0, |known| known.channel).to_be_bytes();
                writer = writer
                    .attribute(CHANNEL_NUMBER, &[high, low, 0, 0])
                    .address(XOR_PEER_ADDRESS, peer);
            }
            Purpose::Permit(peer) => writer = writer.address(XOR_PEER_ADDRESS, peer),
            Purpose::KeepAlive => {}
        }
        let signed = self.key.is_some() && purpose != Purpose::KeepAlive;
        let id = writer.id;
        let bytes = self.sign(writer);
        self.out.push_back(bytes.clone());
        self.requests.push(Request {
            purpose,
            id,
            bytes,
            signed,
            tries: 1,
            next: now
                + if self.is_stream {
                    STREAM_WAIT
                } else {
                    FIRST_WAIT
                },
            stale,
        });
    }

    fn sign(&self, writer: Writer) -> Vec<u8> {
        match &self.key {
            Some(key) => writer
                .attribute(USERNAME, self.username.as_bytes())
                .attribute(REALM, self.realm.as_bytes())
                .attribute(NONCE, &self.nonce)
                .signed(key)
                .finish(),
            None => writer.finish(),
        }
    }

    fn fail(&mut self, code: u16, text: &str) {
        if !self.is_over {
            self.is_over = true;
            self.requests.clear();
            self.peers.clear();
            self.events.push_back(TurnEvent::Failed {
                code,
                text: text.to_owned(),
            });
        }
    }

    pub fn handle_time(&mut self, now: Instant) {
        if self.is_over {
            return;
        }
        let mut lost = Vec::new();
        let (is_stream, out) = (self.is_stream, &mut self.out);
        self.requests.retain_mut(|request| {
            if now < request.next {
                return true;
            }
            if is_stream || request.tries >= MOST_TRIES {
                lost.push(request.purpose);
                return false;
            }
            request.next = now + FIRST_WAIT * 2u32.pow(request.tries.min(3));
            request.tries += 1;
            out.push_back(request.bytes.clone());
            true
        });
        for purpose in lost {
            match purpose {
                Purpose::Allocate | Purpose::Refresh => {
                    self.fail(701, "the server does not answer")
                }
                Purpose::Bind(peer) | Purpose::Permit(peer) => self.refused(peer),
                Purpose::KeepAlive => {}
            }
        }
        if self.is_over || !self.is_ready {
            return;
        }
        if now >= self.refresh {
            self.refresh = now + Duration::from_secs(60);
            self.ask(Purpose::Refresh, 0, now);
        }
        if now >= self.keep_alive {
            self.keep_alive = now + KEEP_ALIVE;
            self.ask(Purpose::KeepAlive, 0, now);
        }
        // Whom we said nothing to for that long can go.
        self.peers.retain(|peer| now < peer.renew || peer.used);
        let mut renew = Vec::new();
        for peer in &mut self.peers {
            if now >= peer.renew {
                peer.renew = now + RENEW_CHANNEL;
                peer.used = false;
                match peer.way {
                    Way::Channel | Way::Asking => renew.push(Purpose::Bind(peer.address)),
                    Way::Permitted => renew.push(Purpose::Permit(peer.address)),
                    // It may have changed its mind.
                    Way::Refused => {
                        peer.way = Way::Asking;
                        renew.push(Purpose::Bind(peer.address));
                    }
                }
            }
        }
        for purpose in renew {
            self.ask(purpose, 0, now);
        }
    }

    fn refused(&mut self, address: SocketAddr) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.address == address) {
            peer.way = Way::Refused;
            peer.waiting.clear();
        }
    }

    /// Sends something to the other side by way of the server.
    pub fn send(&mut self, to: SocketAddr, data: &[u8], now: Instant) {
        if !self.is_ready || self.is_over {
            return;
        }
        let place = self.peers.iter().position(|peer| peer.address == to);
        let place = match place {
            Some(place) => place,
            None if self.peers.len() >= MOST_PEERS => return,
            None => {
                let used = |channel: &u16| self.peers.iter().any(|peer| peer.channel == *channel);
                let Some(channel) = (0x4000..0x5000).find(|channel| !used(channel)) else {
                    return;
                };
                self.peers.push(Peer {
                    address: to,
                    channel,
                    way: Way::Asking,
                    renew: now + RENEW_CHANNEL,
                    used: true,
                    waiting: VecDeque::new(),
                });
                self.ask(Purpose::Bind(to), 0, now);
                self.peers.len() - 1
            }
        };
        let peer = &mut self.peers[place];
        peer.used = true;
        match peer.way {
            Way::Asking => {
                if peer.waiting.len() == MOST_WAITING {
                    peer.waiting.pop_front();
                }
                peer.waiting.push_back(data.to_vec());
            }
            Way::Channel => self.out.push_back(on_channel(peer.channel, data)),
            Way::Permitted => self.out.push_back(indication(to, data)),
            Way::Refused => {}
        }
    }

    /// Something from the server.
    pub fn handle(&mut self, bytes: &[u8], now: Instant) {
        if let Some(([a, b, c, d], data)) = bytes.split_first_chunk::<4>()
            && (0x40..0x50).contains(a)
        {
            let (channel, length) = (u16::from_be_bytes([*a, *b]), u16::from_be_bytes([*c, *d]));
            let peer = self.peers.iter().find(|peer| peer.channel == channel);
            if let (Some(peer), Some(data)) = (peer, data.get(..length.into())) {
                self.events.push_back(TurnEvent::Data {
                    from: peer.address,
                    data: data.to_vec(),
                });
            }
            return;
        }
        let Some(message) = Message::parse(bytes) else {
            return;
        };
        if (message.class, message.method) == (Class::Indication, DATA) {
            if let (Some(from), Some(data)) = (
                message.address(XOR_PEER_ADDRESS),
                message.attribute(DATA_ATTRIBUTE),
            ) && self.is_ready
            {
                self.events.push_back(TurnEvent::Data {
                    from,
                    data: data.to_vec(),
                });
            }
            return;
        }
        let Some(place) = self
            .requests
            .iter()
            .position(|request| request.id == message.id)
        else {
            return;
        };
        let signed = self
            .key
            .as_ref()
            .is_some_and(|key| message.is_signed_with(key));
        match message.class {
            Class::Success => {
                // Only the real server can sign. Errors about our name cannot be signed.
                if self.requests[place].signed && !signed {
                    return;
                }
                let request = self.requests.remove(place);
                self.succeeded(request.purpose, &message, now);
            }
            Class::Error => {
                let request = self.requests.remove(place);
                let (code, text) = message.error().unwrap_or_default();
                self.failed(&request, &message, code, &text, now);
            }
            _ => {}
        }
    }

    fn succeeded(&mut self, purpose: Purpose, message: &Message, now: Instant) {
        match purpose {
            Purpose::Allocate | Purpose::Refresh => {
                let life = message.number(LIFETIME).unwrap_or(LIFE).clamp(60, 3600);
                self.refresh = now + Duration::from_secs(u64::from(life) / 2);
                if purpose == Purpose::Allocate {
                    let Some(relayed) = message.address(XOR_RELAYED_ADDRESS) else {
                        return self.fail(701, "the server gave no address");
                    };
                    self.is_ready = true;
                    let mapped = message.mapped_address();
                    self.events
                        .push_back(TurnEvent::Allocated { relayed, mapped });
                }
            }
            Purpose::Bind(address) | Purpose::Permit(address) => {
                let is_channel = matches!(purpose, Purpose::Bind(_));
                if let Some(peer) = self.peers.iter_mut().find(|peer| peer.address == address) {
                    peer.way = if is_channel {
                        Way::Channel
                    } else {
                        Way::Permitted
                    };
                    for data in peer.waiting.drain(..) {
                        self.out.push_back(match is_channel {
                            true => on_channel(peer.channel, &data),
                            false => indication(address, &data),
                        });
                    }
                }
            }
            Purpose::KeepAlive => {}
        }
    }

    fn failed(
        &mut self,
        request: &Request,
        message: &Message,
        code: u16,
        text: &str,
        now: Instant,
    ) {
        // 401 is how it asks for our name, but not after we have given it. 438 is a nonce that has
        // got too old.
        if ((code == 401 && !request.signed) || code == 438)
            && request.stale < 3
            && let Some(nonce) = message.attribute(NONCE).filter(|nonce| nonce.len() <= 763)
        {
            self.nonce = nonce.to_vec();
            if let Some(realm) = message.text(REALM).filter(|realm| realm.len() <= 763) {
                self.realm = realm.to_owned();
            }
            self.key = Some(turn_key(&self.username, &self.realm, &self.password));
            return self.ask(request.purpose, request.stale + 1, now);
        }
        match request.purpose {
            Purpose::Allocate | Purpose::Refresh => self.fail(code, text),
            Purpose::Bind(peer) if code != 403 => self.ask(Purpose::Permit(peer), 0, now),
            Purpose::Bind(peer) | Purpose::Permit(peer) => self.refused(peer),
            Purpose::KeepAlive => {}
        }
    }

    /// Gives the address back.
    pub fn close(&mut self) {
        if self.is_ready && !self.is_over {
            let writer = Writer::new(Class::Request, REFRESH).attribute(LIFETIME, &[0; 4]);
            let bytes = self.sign(writer);
            self.out.push_back(bytes);
        }
        self.is_over = true;
    }
}

pub fn on_channel(channel: u16, data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(data.len() + 4);
    bytes.extend(channel.to_be_bytes());
    bytes.extend((data.len() as u16).to_be_bytes());
    bytes.extend(data);
    bytes
}

fn indication(to: SocketAddr, data: &[u8]) -> Vec<u8> {
    let writer = Writer::new(Class::Indication, SEND).address(XOR_PEER_ADDRESS, to);
    writer.attribute(DATA_ATTRIBUTE, data).finish()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const RELAYED: &str = "203.0.113.5:49152";

    /// A server that is just good enough, and that can refuse to know channels.
    pub struct Server {
        pub key: [u8; 16],
        pub nonce: &'static [u8],
        pub relayed: SocketAddr,
        pub knows_channels: bool,
        pub got: Vec<(SocketAddr, Vec<u8>)>,
        pub channels: Vec<(u16, SocketAddr)>,
        pub permitted: Vec<SocketAddr>,
        pub ended: bool,
    }

    impl Server {
        pub fn new() -> Server {
            Server {
                relayed: RELAYED.parse().unwrap(),
                key: turn_key("user", "realm", "pass"),
                nonce: b"one",
                knows_channels: true,
                got: Vec::new(),
                channels: Vec::new(),
                permitted: Vec::new(),
                ended: false,
            }
        }

        pub fn handle(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
            if bytes[0] >= 0x40 {
                let channel = u16::from_be_bytes([bytes[0], bytes[1]]);
                let to = self
                    .channels
                    .iter()
                    .find(|(known, _)| *known == channel)
                    .unwrap()
                    .1;
                assert_eq!(
                    usize::from(u16::from_be_bytes([bytes[2], bytes[3]])),
                    bytes.len() - 4
                );
                self.got.push((to, bytes[4..].to_vec()));
                return None;
            }
            let message = Message::parse(bytes).unwrap();
            if message.class == Class::Indication {
                let to = message.address(XOR_PEER_ADDRESS).unwrap();
                assert!(self.permitted.contains(&to));
                self.got
                    .push((to, message.attribute(DATA_ATTRIBUTE).unwrap().to_vec()));
                return None;
            }
            let reply = |class| Writer::with_id(class, message.method, message.id);
            let error = |code: u16| {
                reply(Class::Error)
                    .attribute(ERROR_CODE, &[0, 0, (code / 100) as u8, (code % 100) as u8])
            };
            if message.method == BINDING {
                let mapped = "198.51.100.7:4000".parse().unwrap();
                return Some(
                    reply(Class::Success)
                        .address(XOR_MAPPED_ADDRESS, mapped)
                        .finish(),
                );
            }
            if message.attribute(NONCE) != Some(self.nonce) {
                let code = if message.attribute(NONCE).is_some() {
                    438
                } else {
                    401
                };
                return Some(
                    error(code)
                        .attribute(REALM, b"realm")
                        .attribute(NONCE, self.nonce)
                        .finish(),
                );
            }
            if !message.is_signed_with(&self.key) || message.text(USERNAME) != Some("user") {
                return Some(
                    error(401)
                        .attribute(REALM, b"realm")
                        .attribute(NONCE, self.nonce)
                        .finish(),
                );
            }
            let answer = match message.method {
                ALLOCATE => reply(Class::Success)
                    .address(XOR_RELAYED_ADDRESS, self.relayed)
                    .address(XOR_MAPPED_ADDRESS, "198.51.100.7:4000".parse().unwrap())
                    .attribute(LIFETIME, &LIFE.to_be_bytes()),
                REFRESH => {
                    self.ended |= message.number(LIFETIME) == Some(0);
                    reply(Class::Success).attribute(LIFETIME, &LIFE.to_be_bytes())
                }
                CHANNEL_BIND if !self.knows_channels => error(400),
                CHANNEL_BIND => {
                    let channel = message.attribute(CHANNEL_NUMBER).unwrap();
                    let channel = u16::from_be_bytes([channel[0], channel[1]]);
                    let peer = message.address(XOR_PEER_ADDRESS).unwrap();
                    if !self.channels.contains(&(channel, peer)) {
                        self.channels.push((channel, peer));
                    }
                    reply(Class::Success)
                }
                CREATE_PERMISSION => {
                    self.permitted
                        .push(message.address(XOR_PEER_ADDRESS).unwrap());
                    reply(Class::Success)
                }
                method => panic!("{method}"),
            };
            Some(answer.signed(&self.key).finish())
        }
    }

    fn talk(allocation: &mut Allocation, server: &mut Server, now: Instant) {
        while let Some(bytes) = allocation.poll() {
            if let Some(answer) = server.handle(&bytes) {
                allocation.handle(&answer, now);
            }
        }
    }

    #[test]
    fn packets_go_by_way_of_the_server() {
        for knows_channels in [true, false] {
            let now = Instant::now();
            let mut server = Server {
                knows_channels,
                ..Server::new()
            };
            let mut allocation = Allocation::new("user", "pass", false, now);
            // The first one is lost.
            allocation.poll().unwrap();
            assert!(allocation.poll().is_none());
            allocation.handle_time(now + FIRST_WAIT);
            talk(&mut allocation, &mut server, now);
            assert_eq!(
                allocation.event(),
                Some(TurnEvent::Allocated {
                    relayed: RELAYED.parse().unwrap(),
                    mapped: Some("198.51.100.7:4000".parse().unwrap()),
                })
            );
            let peer: SocketAddr = "192.0.2.9:9000".parse().unwrap();
            allocation.send(peer, b"early", now);
            allocation.send(peer, b"later", now);
            talk(&mut allocation, &mut server, now);
            allocation.send(peer, b"last", now);
            talk(&mut allocation, &mut server, now);
            let got: Vec<_> = server
                .got
                .iter()
                .map(|(to, data)| (*to, data.as_slice()))
                .collect();
            assert_eq!(
                got,
                [(peer, &b"early"[..]), (peer, b"later"), (peer, b"last")]
            );

            let answer = match knows_channels {
                true => on_channel(server.channels[0].0, b"back"),
                false => Writer::new(Class::Indication, DATA)
                    .address(XOR_PEER_ADDRESS, peer)
                    .attribute(DATA_ATTRIBUTE, b"back")
                    .finish(),
            };
            allocation.handle(&answer, now);
            assert_eq!(
                allocation.event(),
                Some(TurnEvent::Data {
                    from: peer,
                    data: b"back".to_vec()
                })
            );

            // Half an hour later it still works, with nonces that change.
            let mut time = now;
            for minute in 0..30 {
                server.nonce = if minute % 5 == 0 { b"two" } else { b"one" };
                while let Some(next) = allocation
                    .next_time()
                    .filter(|next| *next < now + Duration::from_secs(60 * minute))
                {
                    time = next;
                    allocation.handle_time(time);
                    talk(&mut allocation, &mut server, time);
                }
                allocation.send(peer, b"x", time);
                talk(&mut allocation, &mut server, time);
            }
            assert_eq!(server.got.len(), 33);
            assert_eq!(allocation.event(), None);
            allocation.close();
            talk(&mut allocation, &mut server, time);
            assert!(server.ended);
        }
    }

    #[test]
    fn a_wrong_password_ends_it() {
        let now = Instant::now();
        let mut allocation = Allocation::new("user", "wrong", true, now);
        talk(&mut allocation, &mut Server::new(), now);
        assert!(matches!(
            allocation.event(),
            Some(TurnEvent::Failed { code: 401, .. })
        ));
        assert_eq!(allocation.next_time(), None);
    }

    #[test]
    fn silence_ends_it() {
        let mut now = Instant::now();
        let mut allocation = Allocation::new("user", "pass", false, now);
        let mut count = 0;
        while let Some(next) = allocation.next_time() {
            now = next;
            allocation.handle_time(now);
            count += 1;
        }
        assert_eq!(count, MOST_TRIES);
        assert!(matches!(
            allocation.event(),
            Some(TurnEvent::Failed { code: 701, .. })
        ));
    }

    #[test]
    fn answers_that_are_not_signed_do_not_count() {
        let now = Instant::now();
        let (mut allocation, mut server) =
            (Allocation::new("user", "pass", false, now), Server::new());
        let first = server.handle(&allocation.poll().unwrap()).unwrap();
        allocation.handle(&first, now);
        let request = allocation.poll().unwrap();
        let id = Message::parse(&request).unwrap().id;
        let forged = Writer::with_id(Class::Success, ALLOCATE, id)
            .address(XOR_RELAYED_ADDRESS, "6.6.6.6:6".parse().unwrap());
        allocation.handle(&forged.finish(), now);
        assert_eq!(allocation.event(), None);
    }
}
