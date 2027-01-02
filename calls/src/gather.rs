//! Finding the addresses at which this computer can be reached: its own, the one that a STUN
//! server sees, and those that TURN servers lend.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use str0m::Candidate;

use crate::candidate::{CandidateKind, Place};
use crate::engine::Net;
use crate::relay::{SocketId, ToRelay};
use crate::servers::{Server, Way};
use crate::session::Credentials;
use crate::stun::{self, BINDING, Class, Message, Writer};
use crate::turn::{Allocation, TurnEvent};
use crate::types::CandidateStats;

/// How long to wait for a STUN server after each question.
const WAITS: [Duration; 5] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(2),
];

/// What came out of a step.
pub enum Outcome {
    /// The line for the other side is in `lines`, and the candidate in `candidates`.
    Found { ufrag: String, index: usize },
    Error {
        url: String,
        code: u16,
        text: String,
    },
    /// A packet from the other side: from where, to which of our addresses.
    Packet {
        from: SocketAddr,
        to: SocketAddr,
        data: Vec<u8>,
    },
}

enum Port {
    Asked,
    /// Our name for it towards `str0m`.
    Open(SocketAddr),
    Gone,
}

struct Socket {
    id: SocketId,
    v6: bool,
    port: Port,
    is_visible: bool,
}

struct Target {
    server: Server,
    query: Option<u32>,
    ips: Option<Vec<IpAddr>>,
    /// For IPv4 and IPv6.
    started: [bool; 2],
}

struct Probe {
    socket: SocketId,
    target: usize,
    to: SocketAddr,
    id: stun::Id,
    bytes: Vec<u8>,
    tries: usize,
    next: Instant,
}

struct Lent {
    target: usize,
    socket: SocketId,
    to: SocketAddr,
    /// Not before the connection to the server stands.
    allocation: Option<Allocation>,
    address: Option<SocketAddr>,
    is_over: bool,
}

pub struct Round {
    pub credentials: Credentials,
    pub mid: String,
    pub line: u16,
    pub is_complete: bool,
    pub lines: Vec<String>,
    pub candidates: Vec<Candidate>,
    pub shown: Vec<CandidateStats>,
    /// When all of it is to be closed.
    pub until: Option<Instant>,
    only_relays: bool,
    sockets: Vec<Socket>,
    targets: Vec<Target>,
    probes: Vec<Probe>,
    lent: Vec<Lent>,
}

impl Round {
    pub fn start(
        credentials: Credentials,
        mid: String,
        line: u16,
        servers: &[Server],
        only_relays: bool,
        net: &mut Net,
    ) -> Round {
        let sockets = [false, true].map(|v6| {
            let id = net.new_id();
            net.send(ToRelay::Bind { socket: id, v6 });
            Socket {
                id,
                v6,
                port: Port::Asked,
                is_visible: false,
            }
        });
        let targets = servers
            .iter()
            .filter(|server| server.login.is_some() || !only_relays)
            .map(|server| {
                let ips = server.host.parse().ok().map(|ip| vec![ip]);
                let query = ips.is_none().then(|| {
                    let query = net.new_id();
                    net.send(ToRelay::Resolve {
                        query,
                        name: server.host.clone(),
                    });
                    query
                });
                Target {
                    server: server.clone(),
                    query,
                    ips,
                    started: [false; 2],
                }
            })
            .collect();
        Round {
            credentials,
            mid,
            line,
            is_complete: false,
            lines: Vec::new(),
            candidates: Vec::new(),
            shown: Vec::new(),
            until: None,
            only_relays,
            sockets: sockets.into(),
            targets,
            probes: Vec::new(),
            lent: Vec::new(),
        }
    }

    pub fn has_socket(&self, id: SocketId) -> bool {
        self.sockets.iter().any(|socket| socket.id == id)
            || self.lent.iter().any(|lent| lent.socket == id)
    }

    pub fn bound(
        &mut self,
        id: SocketId,
        port: u16,
        ip: Option<IpAddr>,
        name: Option<String>,
        outcomes: &mut Vec<Outcome>,
    ) {
        let Some(socket) = self.sockets.iter_mut().find(|socket| socket.id == id) else {
            return;
        };
        // `str0m` wants an address, but where it matters it is only told apart by its port. These
        // are for tests of networks, and will not be met.
        let hidden: IpAddr = match socket.v6 {
            true => Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 1).into(),
            false => Ipv4Addr::new(198, 18, 0, 1).into(),
        };
        let base = SocketAddr::new(ip.unwrap_or(hidden), port);
        let v6 = socket.v6;
        socket.port = Port::Open(base);
        socket.is_visible = ip.is_some();
        let place = ip.map(Place::Ip).or(name.map(Place::Name));
        if let (Some(place), false, Ok(candidate)) =
            (place, self.only_relays, Candidate::host(base, "udp"))
        {
            let number = usize::from(v6);
            self.found(
                CandidateKind::Host,
                126,
                number,
                place,
                port,
                None,
                candidate,
                None,
                outcomes,
            );
        }
    }

    pub fn gone(&mut self, id: SocketId, outcomes: &mut Vec<Outcome>) {
        if let Some(socket) = self.sockets.iter_mut().find(|socket| socket.id == id) {
            socket.port = Port::Gone;
            self.probes.retain(|probe| probe.socket != id);
        }
        for lent in self
            .lent
            .iter_mut()
            .filter(|lent| lent.socket == id && !lent.is_over)
        {
            lent.is_over = true;
            if lent.address.is_none() {
                let url = self.targets[lent.target].server.url.clone();
                let text = "the server cannot be reached".to_owned();
                outcomes.push(Outcome::Error {
                    url,
                    code: 701,
                    text,
                });
            }
        }
    }

    pub fn connected(&mut self, id: SocketId, now: Instant) {
        if let Some(lent) = self.lent.iter_mut().find(|lent| lent.socket == id) {
            let login = self.targets[lent.target].server.login.as_ref();
            let (name, password) = login.expect("only TURN servers are connected to");
            lent.allocation
                .get_or_insert_with(|| Allocation::new(name, password, true, now));
        }
    }

    pub fn resolved(&mut self, query: u32, ips: &[IpAddr], outcomes: &mut Vec<Outcome>) {
        for target in self
            .targets
            .iter_mut()
            .filter(|target| target.query == Some(query))
        {
            if ips.is_empty() {
                let url = target.server.url.clone();
                let text = "the name of the server is unknown".to_owned();
                outcomes.push(Outcome::Error {
                    url,
                    code: 701,
                    text,
                });
            }
            target.ips = Some(ips.iter().map(IpAddr::to_canonical).collect());
        }
    }

    /// Does what has become possible or due. Sets `is_complete` at the end.
    pub fn advance(&mut self, now: Instant, net: &mut Net, outcomes: &mut Vec<Outcome>) {
        for index in 0..self.targets.len() {
            self.start_target(index, now, net);
        }
        let mut late = Vec::new();
        self.probes.retain_mut(|probe| {
            if now < probe.next {
                return true;
            }
            let Some(wait) = WAITS.get(probe.tries) else {
                late.push(probe.target);
                return false;
            };
            probe.tries += 1;
            probe.next = now + *wait;
            net.send(ToRelay::Send {
                socket: probe.socket,
                to: probe.to,
                data: probe.bytes.clone(),
            });
            true
        });
        for target in late {
            let url = self.targets[target].server.url.clone();
            let text = "the server does not answer".to_owned();
            outcomes.push(Outcome::Error {
                url,
                code: 701,
                text,
            });
        }
        for index in 0..self.lent.len() {
            if let Some(allocation) = &mut self.lent[index].allocation {
                allocation.handle_time(now);
            }
            self.serve_lent(index, net, outcomes);
        }
        let is_done = |target: &Target| target.ips.is_some();
        self.is_complete = self.is_complete
            || (!self
                .sockets
                .iter()
                .any(|socket| matches!(socket.port, Port::Asked))
                && self.targets.iter().all(is_done)
                && self.probes.is_empty()
                && self
                    .lent
                    .iter()
                    .all(|lent| lent.is_over || lent.address.is_some()));
    }

    fn start_target(&mut self, index: usize, now: Instant, net: &mut Net) {
        let target = &mut self.targets[index];
        let Some(ips) = &target.ips else {
            return;
        };
        let find = |v6: bool| ips.iter().find(|ip| ip.is_ipv6() == v6).copied();
        let port = target.server.port;
        if target.server.login.is_none() {
            for socket in &self.sockets {
                if let (Port::Open(_), Some(ip)) = (&socket.port, find(socket.v6))
                    && !std::mem::replace(&mut target.started[usize::from(socket.v6)], true)
                {
                    let writer = Writer::new(Class::Request, BINDING);
                    self.probes.push(Probe {
                        socket: socket.id,
                        target: index,
                        to: SocketAddr::new(ip, port),
                        id: writer.id,
                        bytes: writer.finish(),
                        tries: 0,
                        next: now,
                    });
                }
            }
            return;
        }
        // One address of the server is enough.
        let Some(ip) = find(false).or(find(true)).filter(|_| !target.started[0]) else {
            return;
        };
        let to = SocketAddr::new(ip, port);
        let (socket, allocation) = if target.server.way == Way::Udp {
            let socket = self.sockets.iter().find(|socket| socket.v6 == ip.is_ipv6());
            let Some(Socket {
                id,
                port: Port::Open(_),
                ..
            }) = socket
            else {
                return;
            };
            let (name, password) = target.server.login.as_ref().expect("looked at above");
            (*id, Some(Allocation::new(name, password, false, now)))
        } else {
            let id = net.new_id();
            let tls = (target.server.way == Way::Tls).then(|| target.server.host.clone());
            net.send(ToRelay::Connect {
                socket: id,
                to,
                tls,
            });
            (id, None)
        };
        target.started[0] = true;
        // The same server can be there twice.
        if !self
            .lent
            .iter()
            .any(|lent| lent.socket == socket && lent.to == to)
        {
            let lent = Lent {
                target: index,
                socket,
                to,
                allocation,
                address: None,
                is_over: false,
            };
            self.lent.push(lent);
        }
    }

    /// Passes on what an allocation wants to say.
    fn serve_lent(&mut self, index: usize, net: &mut Net, outcomes: &mut Vec<Outcome>) {
        let lent = &mut self.lent[index];
        let Some(allocation) = &mut lent.allocation else {
            return;
        };
        while let Some(data) = allocation.poll() {
            net.send(ToRelay::Send {
                socket: lent.socket,
                to: lent.to,
                data,
            });
        }
        while let Some(event) = self.lent[index]
            .allocation
            .as_mut()
            .and_then(Allocation::event)
        {
            let lent = &mut self.lent[index];
            match event {
                TurnEvent::Allocated { relayed, mapped } => {
                    lent.address = Some(relayed);
                    let (target, socket) = (lent.target, lent.socket);
                    let way = self.targets[target].server.way;
                    if let Some(mapped) = mapped.filter(|_| way == Way::Udp) {
                        self.found_mapped(socket, target, mapped, outcomes);
                    }
                    let Ok(candidate) = Candidate::relayed(relayed, relayed, "udp") else {
                        continue;
                    };
                    let level = match way {
                        Way::Udp => 2,
                        Way::Tcp => 1,
                        Way::Tls => 0,
                    };
                    let is_visible = self
                        .sockets
                        .iter()
                        .any(|known| known.id == socket && known.is_visible);
                    self.found(
                        CandidateKind::Relayed,
                        level,
                        target,
                        Place::Ip(relayed.ip()),
                        relayed.port(),
                        mapped.filter(|_| is_visible),
                        candidate,
                        Some(target),
                        outcomes,
                    );
                }
                TurnEvent::Failed { code, text } => {
                    lent.is_over = true;
                    if lent.address.is_none() {
                        let url = self.targets[lent.target].server.url.clone();
                        outcomes.push(Outcome::Error { url, code, text });
                    }
                }
                TurnEvent::Data { from, data } => {
                    if let Some(to) = lent.address {
                        outcomes.push(Outcome::Packet { from, to, data });
                    }
                }
            }
        }
    }

    fn found_mapped(
        &mut self,
        socket: SocketId,
        target: usize,
        mapped: SocketAddr,
        outcomes: &mut Vec<Outcome>,
    ) {
        if self.only_relays {
            return;
        }
        let Some(socket) = self.sockets.iter().find(|known| known.id == socket) else {
            return;
        };
        let Port::Open(base) = socket.port else {
            return;
        };
        let near = if socket.is_visible { Some(base) } else { None };
        // Another server has seen the same, or there is nothing in between.
        let is_known = |known: &Candidate| known.addr() == mapped;
        if self.candidates.iter().any(is_known) {
            return;
        }
        if let Ok(candidate) = Candidate::server_reflexive(mapped, base, "udp") {
            let place = Place::Ip(mapped.ip());
            let kind = CandidateKind::ServerReflexive;
            self.found(
                kind,
                100,
                target,
                place,
                mapped.port(),
                near,
                candidate,
                Some(target),
                outcomes,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn found(
        &mut self,
        kind: CandidateKind,
        level: u32,
        number: usize,
        place: Place,
        port: u16,
        near: Option<SocketAddr>,
        candidate: Candidate,
        target: Option<usize>,
        outcomes: &mut Vec<Outcome>,
    ) {
        let v6 = candidate.addr().is_ipv6();
        // RFC 8445, section 5.1.2. IPv6 first, and what was found first first.
        let local = if v6 { 0xffff } else { 0x7fff } - self.candidates.len() as u32;
        let priority = level << 24 | local << 8 | 255;
        let group = match kind {
            CandidateKind::Host => 0,
            CandidateKind::ServerReflexive => 1,
            _ => 2,
        };
        let foundation = 1 + group + 3 * (2 * number + usize::from(v6));
        let related = match (kind, near) {
            (CandidateKind::Host, _) => String::new(),
            (_, Some(near)) => format!(" raddr {} rport {}", near.ip(), near.port()),
            (_, None) => format!(" raddr {} rport 0", if v6 { "::" } else { "0.0.0.0" }),
        };
        self.lines.push(format!(
            "candidate:{foundation} 1 udp {priority} {place} {port} typ {}{related} generation 0 ufrag {}",
            kind.as_str(),
            self.credentials.ufrag
        ));
        let server = target.map(|target| &self.targets[target].server);
        self.shown.push(CandidateStats {
            kind: kind.as_str(),
            address: Some(place.to_string()),
            port,
            relay_protocol: server
                .filter(|_| kind == CandidateKind::Relayed)
                .map(|server| server.way.as_str()),
            url: server.map(|server| server.url.clone()),
            priority,
        });
        self.candidates.push(candidate);
        let ufrag = self.credentials.ufrag.clone();
        outcomes.push(Outcome::Found {
            ufrag,
            index: self.lines.len() - 1,
        });
    }

    /// Something arrived at one of the sockets.
    pub fn received(
        &mut self,
        id: SocketId,
        from: SocketAddr,
        data: Vec<u8>,
        now: Instant,
        net: &mut Net,
        outcomes: &mut Vec<Outcome>,
    ) {
        let lent = |lent: &Lent| lent.socket == id && lent.to == from && !lent.is_over;
        if let Some(index) = self.lent.iter().position(lent) {
            if let Some(allocation) = &mut self.lent[index].allocation {
                allocation.handle(&data, now);
            }
            return self.serve_lent(index, net, outcomes);
        }
        if !self.probes.is_empty()
            && let Some(message) = Message::parse(&data)
            && let Some(place) = self
                .probes
                .iter()
                .position(|probe| probe.id == message.id && probe.to == from && probe.socket == id)
        {
            let probe = self.probes.swap_remove(place);
            match message
                .mapped_address()
                .filter(|_| message.class == Class::Success)
            {
                Some(mapped) => self.found_mapped(id, probe.target, mapped, outcomes),
                None => {
                    let (code, text) = message.error().unwrap_or((701, String::new()));
                    let url = self.targets[probe.target].server.url.clone();
                    outcomes.push(Outcome::Error { url, code, text });
                }
            }
            return;
        }
        let socket = self.sockets.iter().find(|socket| socket.id == id);
        if let Some(Socket {
            port: Port::Open(to),
            ..
        }) = socket
            && !self.only_relays
        {
            outcomes.push(Outcome::Packet {
                from,
                to: *to,
                data,
            });
        }
    }

    /// Sends a packet from one of our addresses, if it is one of this round.
    pub fn transmit(
        &mut self,
        source: SocketAddr,
        to: SocketAddr,
        data: &[u8],
        now: Instant,
        net: &mut Net,
    ) -> bool {
        for lent in &mut self.lent {
            if lent.address == Some(source)
                && let Some(allocation) = &mut lent.allocation
            {
                allocation.send(to, data, now);
                while let Some(data) = allocation.poll() {
                    net.send(ToRelay::Send {
                        socket: lent.socket,
                        to: lent.to,
                        data,
                    });
                }
                return true;
            }
        }
        for socket in &self.sockets {
            if matches!(socket.port, Port::Open(base) if base == source) {
                net.send(ToRelay::Send {
                    socket: socket.id,
                    to,
                    data: data.to_vec(),
                });
                return true;
            }
        }
        false
    }

    pub fn next_time(&self) -> Option<Instant> {
        let probes = self.probes.iter().map(|probe| probe.next);
        let lent = self.lent.iter().filter(|lent| !lent.is_over);
        let lent = lent.filter_map(|lent| lent.allocation.as_ref()?.next_time());
        probes.chain(lent).chain(self.until).min()
    }

    pub fn close(&mut self, net: &mut Net) {
        for lent in &mut self.lent {
            if let Some(allocation) = &mut lent.allocation {
                allocation.close();
                while let Some(data) = allocation.poll() {
                    net.send(ToRelay::Send {
                        socket: lent.socket,
                        to: lent.to,
                        data,
                    });
                }
            }
        }
        let lent = self.lent.iter().map(|lent| lent.socket);
        for id in self.sockets.iter().map(|socket| socket.id).chain(lent) {
            net.close(id);
        }
    }
}
