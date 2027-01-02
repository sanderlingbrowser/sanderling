//! Which packets a page may send and get. A page is not trusted: without these rules, any page
//! could talk to every program in the user's network that listens for UDP.
//!
//! As in Chrome, an address first has to show that it wants to talk to us, by answering a STUN
//! request that was sent there. Until then nothing else goes out, and only a few of those. It has
//! to go on answering, as RFC 7675 asks for, or it is a stranger again.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use crate::stun::{ALLOCATE, BINDING, Class, Id, Message};

/// How long an answer counts. ICE asks every few seconds, and we ask TURN servers twice a minute.
const TRUST: Duration = Duration::from_secs(90);
/// The longest names and passwords fit into this.
const LONGEST_QUESTION: usize = 800;
pub const LONGEST_PACKET: usize = 2048;
/// How often an address is asked that does not answer.
const MOST_UNANSWERED: u32 = 60;
const MOST_ADDRESSES: usize = 256;
const MOST_IDS: usize = 32;

/// How much a page can send to addresses that have not answered.
pub struct Budget {
    left: f64,
    at: Instant,
}

impl Budget {
    const MOST: f64 = 100.0;
    const PER_SECOND: f64 = 50.0;

    pub fn new(now: Instant) -> Budget {
        Budget {
            left: Budget::MOST,
            at: now,
        }
    }

    fn take(&mut self, now: Instant) -> bool {
        let passed = now.saturating_duration_since(self.at).as_secs_f64();
        self.at = now;
        self.left = (self.left + passed * Budget::PER_SECOND).min(Budget::MOST);
        let enough = self.left >= 1.0;
        if enough {
            self.left -= 1.0;
        }
        enough
    }
}

struct Peer {
    trusted_until: Option<Instant>,
    /// Requests that we sent, and that wait for an answer.
    ours: VecDeque<Id>,
    /// Requests that came, which can be answered once.
    theirs: VecDeque<Id>,
    unanswered: u32,
    last: Instant,
}

impl Peer {
    fn is_trusted(&self, now: Instant) -> bool {
        self.trusted_until.is_some_and(|until| now < until)
    }
}

/// For one socket.
#[derive(Default)]
pub struct Filter {
    peers: HashMap<SocketAddr, Peer>,
}

impl Filter {
    pub fn may_send(
        &mut self,
        to: SocketAddr,
        data: &[u8],
        budget: &mut Budget,
        now: Instant,
    ) -> bool {
        if data.is_empty() || data.len() > LONGEST_PACKET {
            return false;
        }
        let message = Message::parse(data);
        let is_request = message.filter(|message| message.class == Class::Request);
        if let Some(peer) = self.peers.get_mut(&to).filter(|peer| peer.is_trusted(now)) {
            if let Some(request) = is_request {
                remember(&mut peer.ours, request.id);
            }
            return true;
        }
        let Some(message) = message.filter(|_| data.len() <= LONGEST_QUESTION) else {
            return false;
        };
        match (message.class, message.method) {
            (Class::Request, BINDING | ALLOCATE) => {
                let Some(peer) = self.peer(to, now) else {
                    return false;
                };
                if peer.unanswered >= MOST_UNANSWERED || !budget.take(now) {
                    return false;
                }
                peer.unanswered += 1;
                remember(&mut peer.ours, message.id);
                true
            }
            // Only to those who asked. They have shown nothing yet, since anybody can write any
            // sender on a packet.
            (Class::Success | Class::Error, BINDING) => {
                let Some(peer) = self.peers.get_mut(&to) else {
                    return false;
                };
                let asked = peer.theirs.iter().position(|id| *id == message.id);
                asked.is_some_and(|place| {
                    peer.theirs.remove(place);
                    budget.take(now)
                })
            }
            _ => false,
        }
    }

    pub fn may_receive(&mut self, from: SocketAddr, data: &[u8], now: Instant) -> bool {
        let known = self.peers.get_mut(&from);
        let is_trusted = known.as_ref().is_some_and(|peer| peer.is_trusted(now));
        // Most packets are not STUN, which the first byte shows.
        let message = data
            .first()
            .filter(|first| **first < 0x40)
            .and_then(|_| Message::parse(data));
        let Some(message) = message else {
            return is_trusted;
        };
        match (message.class, known) {
            (Class::Success | Class::Error, Some(peer)) => {
                let Some(place) = peer.ours.iter().position(|id| *id == message.id) else {
                    return is_trusted;
                };
                peer.ours.remove(place);
                peer.trusted_until = Some(now + TRUST);
                peer.unanswered = 0;
                peer.last = now;
                true
            }
            (Class::Request, _) if message.method == BINDING => {
                let Some(peer) = self.peer(from, now) else {
                    return false;
                };
                remember(&mut peer.theirs, message.id);
                true
            }
            _ => is_trusted,
        }
    }

    /// Finds or makes a place. If all are taken, the stranger that was quiet for longest goes.
    fn peer(&mut self, address: SocketAddr, now: Instant) -> Option<&mut Peer> {
        if !self.peers.contains_key(&address) && self.peers.len() >= MOST_ADDRESSES {
            let strangers = self.peers.iter().filter(|(_, peer)| !peer.is_trusted(now));
            let (oldest, _) = strangers.min_by_key(|(_, peer)| peer.last)?;
            let oldest = *oldest;
            self.peers.remove(&oldest);
        }
        let peer = self.peers.entry(address).or_insert_with(|| Peer {
            trusted_until: None,
            ours: VecDeque::new(),
            theirs: VecDeque::new(),
            unanswered: 0,
            last: now,
        });
        peer.last = now;
        Some(peer)
    }
}

fn remember(ids: &mut VecDeque<Id>, id: Id) {
    if !ids.contains(&id) {
        if ids.len() == MOST_IDS {
            ids.pop_front();
        }
        ids.push_back(id);
    }
}

/// Whether there can be a single other computer behind an address. Loopback is another matter.
pub fn is_possible(to: SocketAddr) -> bool {
    !BLOCKED_PORTS.contains(&to.port())
        && match to.ip() {
            IpAddr::V4(ip) => {
                !ip.is_unspecified()
                    && !ip.is_broadcast()
                    && !ip.is_multicast()
                    // "This network" and what is reserved.
                    && ip.octets()[0] != 0
                    && ip.octets()[0] < 240
            }
            // Those that stand for an IPv4 address would go around the rules above.
            IpAddr::V6(ip) => {
                ip.is_loopback() || (!ip.is_multicast() && ip.segments()[..5] != [0; 5])
            }
        }
}

/// "Port blocking" in the Fetch standard. The list is also in engine/servo-net/fetch/methods.rs.
const BLOCKED_PORTS: [u16; 83] = [
    0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101,
    102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427,
    465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990,
    993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667,
    6668, 6669, 6679, 6697, 10080,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stun::{DATA_ATTRIBUTE, REFRESH, SEND, USERNAME, Writer};

    fn request(method: u16) -> (Id, Vec<u8>) {
        let writer = Writer::new(Class::Request, method);
        (writer.id, writer.finish())
    }

    fn answer(id: Id) -> Vec<u8> {
        Writer::with_id(Class::Success, BINDING, id).finish()
    }

    #[test]
    fn strangers_only_get_questions() {
        let now = Instant::now();
        let (mut filter, mut budget) = (Filter::default(), Budget::new(now));
        let to: SocketAddr = "192.0.2.1:5000".parse().unwrap();
        let other: SocketAddr = "192.0.2.1:5001".parse().unwrap();
        let mut may =
            |filter: &mut Filter, to, data: &[u8], now| filter.may_send(to, data, &mut budget, now);

        assert!(!may(&mut filter, to, b"GET / HTTP/1.1\r\n\r\n", now));
        assert!(!may(&mut filter, to, &[0x80; 100], now));
        assert!(!may(&mut filter, to, &[], now));
        assert!(!may(&mut filter, to, &request(REFRESH).1, now));
        let indication = Writer::new(Class::Indication, SEND).attribute(DATA_ATTRIBUTE, b"x");
        assert!(!may(&mut filter, to, &indication.finish(), now));
        assert!(!may(&mut filter, to, &answer([1; 12]), now));
        let long = Writer::new(Class::Request, BINDING).attribute(USERNAME, &[b'a'; 900]);
        assert!(!may(&mut filter, to, &long.finish(), now));

        let (id, bytes) = request(BINDING);
        assert!(may(&mut filter, to, &bytes, now));
        assert!(!may(&mut filter, to, &[0x80; 100], now));
        // Neither other data, nor an answer to something else, nor one from elsewhere counts.
        assert!(!filter.may_receive(to, &[0x80; 100], now));
        assert!(!filter.may_receive(to, &answer([1; 12]), now));
        assert!(!filter.may_receive(other, &answer(id), now));
        assert!(!may(&mut filter, to, &[0x80; 100], now));
        assert!(filter.may_receive(to, &answer(id), now));
        assert!(may(&mut filter, to, &[0x80; 100], now));
        assert!(filter.may_receive(to, &[0x80; 100], now));
        assert!(!may(&mut filter, other, &[0x80; 100], now));
        assert!(!may(&mut filter, to, &[0x80; LONGEST_PACKET + 1], now));

        // It has to go on answering.
        let later = now + TRUST;
        assert!(!may(&mut filter, to, &[0x80; 100], later));
        assert!(!filter.may_receive(to, &[0x80; 100], later));
        // The same answer does not count twice.
        assert!(!filter.may_receive(to, &answer(id), later));
    }

    #[test]
    fn who_asks_gets_one_answer() {
        let now = Instant::now();
        let (mut filter, mut budget) = (Filter::default(), Budget::new(now));
        let from: SocketAddr = "192.0.2.1:5000".parse().unwrap();
        let (id, bytes) = request(BINDING);
        assert!(filter.may_receive(from, &bytes, now));
        assert!(filter.may_send(from, &answer(id), &mut budget, now));
        assert!(!filter.may_send(from, &answer(id), &mut budget, now));
        assert!(!filter.may_send(from, &[0x80; 100], &mut budget, now));
    }

    #[test]
    fn questions_are_limited() {
        let now = Instant::now();
        let (mut filter, mut budget) = (Filter::default(), Budget::new(now));
        let to: SocketAddr = "192.0.2.1:5000".parse().unwrap();
        let mut count = |filter: &mut Filter, to: &dyn Fn(u16) -> SocketAddr, now| {
            let ports = 1..=1000;
            ports
                .filter(|n| filter.may_send(to(*n), &request(BINDING).1, &mut budget, now))
                .count()
        };
        assert_eq!(count(&mut filter, &|_| to, now), MOST_UNANSWERED as usize);
        // The budget is for all addresses together.
        let elsewhere = |port| SocketAddr::new(to.ip(), 10_000 + port);
        assert_eq!(
            count(&mut filter, &elsewhere, now),
            100 - MOST_UNANSWERED as usize
        );
        assert_eq!(
            count(&mut filter, &elsewhere, now + Duration::from_secs(1)),
            50
        );
        for second in 0..100 {
            count(&mut filter, &elsewhere, now + Duration::from_secs(second));
        }
        assert!(filter.peers.len() <= MOST_ADDRESSES);
    }

    #[test]
    fn only_single_computers_can_be_reached() {
        let may = |address: &str| is_possible(address.parse().unwrap());
        for address in [
            "8.8.8.8:3478",
            "192.168.1.9:50000",
            "[2001:db8::1]:443",
            "1.1.1.1:443",
        ] {
            assert!(may(address), "{address}");
        }
        for address in [
            "0.0.0.0:5000",
            "0.1.2.3:5000",
            "255.255.255.255:5000",
            "224.0.0.251:5353",
            "240.0.0.1:5000",
            "[::]:5000",
            "[ff02::fb]:5353",
            "[::ffff:127.0.0.1]:5000",
            "[::127.0.0.1]:5000",
            "8.8.8.8:53",
            "8.8.8.8:0",
            "8.8.8.8:5060",
        ] {
            assert!(!may(address), "{address}");
        }
    }
}
