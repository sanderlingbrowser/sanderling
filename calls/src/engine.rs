//! One connection as the calls thread runs it: `str0m` with the addresses, channels, states and
//! numbers around it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpOffer;
use str0m::channel::{ChannelConfig, ChannelId as TheirChannel, Reliability as TheirReliability};
use str0m::config::{DtlsCert, DtlsVersion};
use str0m::media::{
    Frequency, KeyframeRequestKind, MediaData, MediaTime, Mid, Pt, Rid, TelephoneEvent,
};
use str0m::net::{Protocol, Receive};
use str0m::rtp::{Extension, ExtensionMap, VideoOrientation};
use str0m::stats::{MediaEgressStats, MediaIngressStats, PeerStats};
use str0m::{Candidate, IceConnectionState, IceCreds, Input, Output, Rtc, RtcConfig};

use crate::candidate::{Candidate as Read, CandidateKind, Place};
use crate::certificate::Certificate;
use crate::codec;
use crate::gather::{Outcome, Round};
use crate::relay::{FromRelay, SocketId, ToRelay};
use crate::servers::Server;
use crate::session::{Agreed, LARGEST_MESSAGE, Order, Session, mid_for_packets};
use crate::types::*;

/// Both sides send something every few seconds, or the connection is gone.
const SILENCE: Duration = Duration::from_secs(6);
const LONG_SILENCE: Duration = Duration::from_secs(25);
/// For the first connection.
const PATIENCE: Duration = Duration::from_secs(20);
const MOST_REMOTE_CANDIDATES: usize = 128;
const MOST_CHANNELS: usize = 1024;
/// `str0m` has to take a whole message at once.
const SEND_BUFFER: usize = 1 << 20;
const FIRST_BITRATE: u64 = 300_000;
const USUAL_BITRATE: u64 = 2_500_000;

/// How orders get to the browser process.
pub trait Network: Send {
    /// Must not block for long. An order that cannot be passed on is lost.
    fn send(&self, order: ToRelay);
}

impl<F: Fn(ToRelay) + Send> Network for F {
    fn send(&self, order: ToRelay) {
        self(order);
    }
}

impl Network for crate::relay::Page {
    fn send(&self, order: ToRelay) {
        crate::relay::Page::send(self, order);
    }
}

/// What all connections of a page share.
pub struct Net {
    pub network: Box<dyn Network>,
    pub next: u32,
    /// Which connection a socket or a question belongs to.
    pub owners: HashMap<u32, u32>,
    pub peer: u32,
}

impl Net {
    pub fn new_id(&mut self) -> u32 {
        self.next = self.next.wrapping_add(1);
        self.owners.insert(self.next, self.peer);
        self.next
    }

    pub fn send(&mut self, order: ToRelay) {
        self.network.send(order);
    }

    pub fn close(&mut self, socket: SocketId) {
        if self.owners.remove(&socket).is_some() {
            self.network.send(ToRelay::Close { socket });
        }
    }
}

/// The candidates that were found, for the descriptions that the page reads.
#[derive(Default)]
pub struct Found(pub VecDeque<FoundRound>);

pub struct FoundRound {
    pub ufrag: String,
    pub mid: String,
    pub lines: Vec<String>,
    pub is_complete: bool,
}

/// Bytes on their way from the page to the network.
#[derive(Default)]
pub struct Waiting {
    pub media: AtomicUsize,
    pub data: AtomicUsize,
}

pub enum Command {
    Order(Order),
    Configure {
        servers: Vec<Server>,
        only_relays: bool,
    },
    Write(Encoded),
    RequestKeyFrame {
        mid: Arc<str>,
        rid: Option<Arc<str>>,
    },
    WantedBitrate(u64),
    Tone {
        mid: Arc<str>,
        event: u8,
        duration: Duration,
    },
    OpenChannel {
        channel: ChannelId,
        options: ChannelOptions,
    },
    Send {
        channel: ChannelId,
        binary: bool,
        data: Vec<u8>,
    },
    CloseChannel(ChannelId),
    Stats(Box<dyn FnOnce(Stats) + Send>),
    Close,
}

struct Channel {
    id: ChannelId,
    theirs: Option<TheirChannel>,
    options: ChannelOptions,
    stream: Option<u16>,
    queue: VecDeque<(bool, Vec<u8>)>,
    queued: usize,
    /// Bytes of the page that it still counts as waiting, here or in `str0m`.
    unsent: usize,
    is_open: bool,
    is_closing: bool,
    stats: ChannelStats,
}

struct Section {
    theirs: Mid,
    mid: Arc<str>,
    kind: Kind,
    sends: bool,
    /// The codec that sound is sent with, and the time of the last packet, for tones.
    last: Option<(u8, u64, Instant)>,
}

#[derive(Default)]
struct Counted {
    packets: u64,
    bytes: u64,
    frames: u64,
    key_frames: u64,
    payload: Option<u8>,
    asked_for_key: Option<Instant>,
    last_packet: Option<u64>,
}

pub struct Engine {
    events: Box<dyn Fn(Event) + Send>,
    found: Arc<Mutex<Found>>,
    waiting: Arc<Waiting>,
    certificate: Certificate,
    servers: Vec<Server>,
    only_relays: bool,

    rtc: Option<Rtc>,
    rtc_time: Option<Instant>,
    agreed_at: Option<Instant>,
    sections: Vec<Section>,
    has_data: bool,
    wanted_bitrate: Option<u64>,
    told_bitrate: u64,

    /// The one whose names are in the agreed descriptions.
    current: Option<Round>,
    /// The one that a description which is not agreed yet has asked for.
    next: Option<Round>,
    old: Vec<Round>,
    /// From, to and what. Packets that came too early, and those to be sent.
    early: Vec<(SocketAddr, SocketAddr, Vec<u8>)>,
    outbox: Vec<(SocketAddr, SocketAddr, Vec<u8>)>,

    remote_ufrag: Option<String>,
    remote_count: usize,
    /// Those that came before their description.
    remote_waiting: Vec<(Option<String>, Read)>,
    remote_names: HashMap<u32, (Option<String>, Read)>,
    remote_shown: Vec<CandidateStats>,
    remote_addresses: Vec<SocketAddr>,

    raw_ice: IceConnectionState,
    was_connected: bool,
    last_heard: Instant,
    ice: IceState,
    dtls: DtlsState,
    connection: ConnectionState,
    gathering: GatheringState,

    channels: Vec<Channel>,
    next_remote_channel: u32,
    channels_opened: u32,
    channels_closed: u32,

    peer_stats: Option<PeerStats>,
    incoming: HashMap<(Mid, Option<Rid>), MediaIngressStats>,
    outgoing: HashMap<(Mid, Option<Rid>), MediaEgressStats>,
    counted_in: HashMap<(Mid, Option<Rid>), Counted>,
    counted_out: HashMap<(Mid, Option<Rid>), Counted>,
    is_client: Option<bool>,
    packets: (u64, u64),
    pub is_closed: bool,
}

fn their_mid(mid: &str) -> Mid {
    Mid::from(mid_for_packets(mid).as_str())
}

impl Engine {
    pub fn new(
        events: Box<dyn Fn(Event) + Send>,
        found: Arc<Mutex<Found>>,
        waiting: Arc<Waiting>,
        certificate: Certificate,
        servers: Vec<Server>,
        only_relays: bool,
    ) -> Engine {
        Engine {
            events,
            found,
            waiting,
            certificate,
            servers,
            only_relays,
            rtc: None,
            rtc_time: None,
            agreed_at: None,
            sections: Vec::new(),
            has_data: false,
            wanted_bitrate: None,
            told_bitrate: 0,
            current: None,
            next: None,
            old: Vec::new(),
            early: Vec::new(),
            outbox: Vec::new(),
            remote_ufrag: None,
            remote_count: 0,
            remote_waiting: Vec::new(),
            remote_names: HashMap::new(),
            remote_shown: Vec::new(),
            remote_addresses: Vec::new(),
            raw_ice: IceConnectionState::New,
            was_connected: false,
            last_heard: Instant::now(),
            ice: IceState::New,
            dtls: DtlsState::New,
            connection: ConnectionState::New,
            gathering: GatheringState::New,
            channels: Vec::new(),
            next_remote_channel: 1,
            channels_opened: 0,
            channels_closed: 0,
            peer_stats: None,
            incoming: HashMap::new(),
            outgoing: HashMap::new(),
            counted_in: HashMap::new(),
            counted_out: HashMap::new(),
            is_client: None,
            packets: (0, 0),
            is_closed: false,
        }
    }

    fn tell(&self, event: Event) {
        (self.events)(event);
    }

    pub fn command(&mut self, command: Command, now: Instant, net: &mut Net) {
        match command {
            Command::Order(order) => self.order(order, now, net),
            Command::Configure {
                servers,
                only_relays,
            } => {
                self.servers = servers;
                self.only_relays = only_relays;
            }
            Command::Write(encoded) => {
                self.waiting
                    .media
                    .fetch_sub(encoded.data.len(), Ordering::Relaxed);
                self.write(&encoded, now);
            }
            Command::RequestKeyFrame { mid, rid } => {
                self.ask_for_key(their_mid(&mid), rid.as_deref().map(Rid::from), now, true);
            }
            Command::WantedBitrate(bitrate) => {
                self.wanted_bitrate = Some(bitrate);
                self.set_bitrate();
            }
            Command::Tone {
                mid,
                event,
                duration,
            } => self.tone(mid, event, duration, now),
            Command::OpenChannel { channel, options } => {
                let stats = ChannelStats {
                    channel,
                    id: None,
                    messages_sent: 0,
                    messages_received: 0,
                    bytes_sent: 0,
                    bytes_received: 0,
                };
                self.channels.push(Channel {
                    id: channel,
                    theirs: None,
                    stream: options.negotiated,
                    options,
                    queue: VecDeque::new(),
                    queued: 0,
                    unsent: 0,
                    is_open: false,
                    is_closing: false,
                    stats,
                });
                self.open_channels();
            }
            Command::Send {
                channel,
                binary,
                data,
            } => {
                match self
                    .channels
                    .iter_mut()
                    .find(|known| known.id == channel && !known.is_closing)
                {
                    Some(channel) => {
                        channel.queued += data.len();
                        channel.unsent += data.len();
                        channel.queue.push_back((binary, data));
                    }
                    None => _ = self.waiting.data.fetch_sub(data.len(), Ordering::Relaxed),
                }
            }
            Command::CloseChannel(id) => {
                if let Some(channel) = self.channels.iter_mut().find(|known| known.id == id) {
                    channel.is_closing = true;
                    // `str0m` has not heard of it, or the other side not yet.
                    if channel.theirs.is_none() {
                        self.end_channel(|channel| channel.id == id, None);
                    }
                }
            }
            Command::Stats(reply) => reply(self.stats()),
            Command::Close => return self.close(now, net),
        }
        self.advance(now, net);
    }

    fn order(&mut self, order: Order, now: Instant, net: &mut Net) {
        match order {
            Order::Gather {
                credentials,
                mid,
                line,
            } => {
                if let Some(mut unused) = self.next.take() {
                    unused.close(net);
                }
                let mut found = self.found.lock().expect("nobody panics with it");
                if found.0.len() >= 4 {
                    found.0.pop_front();
                }
                found.0.push_back(FoundRound {
                    ufrag: credentials.ufrag.clone(),
                    mid: mid.clone(),
                    lines: Vec::new(),
                    is_complete: false,
                });
                drop(found);
                let round =
                    Round::start(credentials, mid, line, &self.servers, self.only_relays, net);
                self.next = Some(round);
                self.set_gathering(GatheringState::Gathering);
            }
            Order::ForgetGathering => {
                if let Some(mut unused) = self.next.take() {
                    unused.close(net);
                    let state = match &self.current {
                        Some(round) if !round.is_complete => GatheringState::Gathering,
                        Some(_) => GatheringState::Complete,
                        None => GatheringState::New,
                    };
                    self.set_gathering(state);
                }
            }
            Order::Agree(agreed) => {
                if let Err(error) = self.agree(&agreed, now, net) {
                    log::warn!("What was agreed on for a call does not work: {error}");
                    self.fail();
                }
            }
            Order::RemoteCandidates { ufrag, lines } => {
                for candidate in lines.iter().filter_map(|line| Read::parse(line)) {
                    let ufrag = candidate.ufrag.clone().or_else(|| ufrag.clone());
                    self.remote_candidate(ufrag, candidate, net);
                }
            }
        }
    }

    fn set_gathering(&mut self, state: GatheringState) {
        if self.gathering != state {
            self.gathering = state;
            self.tell(Event::Gathering(state));
        }
    }

    // Descriptions.

    fn agree(
        &mut self,
        agreed: &Agreed,
        now: Instant,
        net: &mut Net,
    ) -> Result<(), str0m::RtcError> {
        let rtc = self
            .rtc
            .get_or_insert_with(|| build(agreed, &self.certificate, now));
        self.rtc_time = Some(now);
        self.is_client = Some(agreed.offer.contains("a=setup:passive"));
        let offer = SdpOffer::from_sdp_string(&agreed.offer)
            .map_err(|error| str0m::RtcError::RemoteSdp(error.to_string()))?;
        rtc.sdp_api().accept_offer(offer)?;

        let mut api = rtc.direct_api();
        api.set_local_ice_credentials(IceCreds {
            ufrag: agreed.local.ufrag.clone(),
            pass: agreed.local.password.clone(),
        });
        api.set_ice_controlling(agreed.controlling);
        for section in &agreed.sections {
            let mid = their_mid(&section.mid);
            // `str0m` makes up its own sources, but ours are in the description already.
            let sources: Vec<_> = match section.rids.is_empty() {
                true => vec![(None, section.ssrc, section.again)],
                false => section
                    .rids
                    .iter()
                    .map(|(rid, ssrc, again)| (Some(Rid::from(&**rid)), *ssrc, *again))
                    .collect(),
            };
            for (rid, ssrc, again) in sources {
                let made = api.stream_tx_by_mid(mid, rid).map(|stream| stream.ssrc());
                // `reset_stream_tx` would leave what the other side reports about it without
                // effect.
                if let Some(made) = made.filter(|made| *made != ssrc.into()) {
                    api.remove_stream_tx(made);
                    api.declare_stream_tx(ssrc.into(), again.map(Into::into), mid, rid);
                }
            }
        }

        let ufrag = Session::ufrag_of(&agreed.offer).map(str::to_owned);
        if ufrag != self.remote_ufrag {
            self.remote_ufrag = ufrag;
            self.remote_count = 0;
            self.remote_addresses.clear();
            self.remote_shown.clear();
        }
        if self
            .next
            .as_ref()
            .is_some_and(|next| next.credentials == agreed.local)
        {
            if let Some(mut old) = std::mem::replace(&mut self.current, self.next.take()) {
                for candidate in &old.candidates {
                    rtc.direct_api().invalidate_candidate(candidate);
                }
                // `str0m` goes on using it until there is something new.
                old.until = Some(now + Duration::from_secs(60));
                self.old.push(old);
            }
            for candidate in self.current.iter().flat_map(|round| &round.candidates) {
                rtc.add_local_candidate(candidate.clone());
            }
            self.agreed_at = Some(now);
            self.last_heard = now;
        }

        let before = std::mem::take(&mut self.sections);
        self.sections = agreed
            .sections
            .iter()
            .map(|section| Section {
                theirs: their_mid(&section.mid),
                mid: section.mid.clone(),
                kind: section.kind,
                sends: section.direction.sends(),
                last: before
                    .iter()
                    .find(|old| old.mid == section.mid)
                    .and_then(|old| old.last),
            })
            .collect();
        self.has_data |= agreed.data;
        self.set_bitrate();
        self.open_channels();
        for (ufrag, candidate) in std::mem::take(&mut self.remote_waiting) {
            self.remote_candidate(ufrag, candidate, net);
        }
        for (from, to, data) in std::mem::take(&mut self.early) {
            self.packet(from, to, &data, now);
        }
        Ok(())
    }

    fn set_bitrate(&mut self) {
        let video = self
            .sections
            .iter()
            .any(|section| section.sends && section.kind == Kind::Video);
        let usual = if video { USUAL_BITRATE } else { 100_000 };
        if let Some(rtc) = &mut self.rtc {
            let wanted = self.wanted_bitrate.unwrap_or(usual);
            rtc.bwe().set_bitrate(Bitrate::ZERO, Bitrate::bps(wanted));
        }
    }

    fn remote_candidate(&mut self, ufrag: Option<String>, candidate: Read, net: &mut Net) {
        // TCP is not for us, and with rtcp-mux there is no second component.
        if !candidate.is_udp || candidate.component != 1 {
            return;
        }
        let is_current = self.rtc.is_some() && (ufrag.is_none() || ufrag == self.remote_ufrag);
        if !is_current {
            if self.remote_waiting.len() < MOST_REMOTE_CANDIDATES {
                self.remote_waiting.push((ufrag, candidate));
            }
            return;
        }
        if self.remote_count >= MOST_REMOTE_CANDIDATES {
            return;
        }
        self.remote_count += 1;
        match &candidate.place {
            Place::Ip(ip) => {
                let address = SocketAddr::new(*ip, candidate.port);
                self.add_remote(address, &candidate, Some(ip.to_string()));
            }
            Place::Name(name) if name.ends_with(".local") => {
                let query = net.new_id();
                net.send(ToRelay::Resolve {
                    query,
                    name: name.clone(),
                });
                self.remote_names.insert(query, (ufrag, candidate));
            }
            Place::Name(_) => {}
        }
    }

    fn add_remote(&mut self, address: SocketAddr, candidate: &Read, shown: Option<String>) {
        let ip = address.ip();
        let any = if ip.is_ipv4() { "0.0.0.0" } else { "::" };
        let related = format!(" raddr {any} rport 0");
        let (kind, related) = match candidate.kind {
            CandidateKind::Host => ("host", ""),
            CandidateKind::Relayed => ("relay", related.as_str()),
            _ => ("srflx", related.as_str()),
        };
        let line = format!(
            "candidate:1 1 udp {} {ip} {} typ {kind}{related}",
            candidate.priority,
            address.port()
        );
        match (Candidate::from_sdp_string(&line), &mut self.rtc) {
            (Ok(theirs), Some(rtc)) => rtc.add_remote_candidate(theirs),
            (Err(error), _) => return log::debug!("A candidate is not usable: {error}"),
            _ => return,
        }
        self.remote_addresses.push(address);
        self.remote_shown.push(CandidateStats {
            kind: candidate.kind.as_str(),
            address: shown,
            port: address.port(),
            relay_protocol: None,
            url: None,
            priority: candidate.priority,
        });
    }

    /// The packets of the other side come from an address that it did not name.
    fn add_unknown_remote(&mut self, address: SocketAddr) {
        if self.remote_addresses.contains(&address)
            || self.remote_addresses.len() > MOST_REMOTE_CANDIDATES
        {
            return;
        }
        self.remote_addresses.push(address);
        self.remote_shown.push(CandidateStats {
            kind: "prflx",
            address: None,
            port: address.port(),
            relay_protocol: None,
            url: None,
            priority: 0,
        });
    }

    // The network.

    pub fn heard(&mut self, event: FromRelay, now: Instant, net: &mut Net) {
        let mut outcomes = Vec::new();
        let place = match &event {
            FromRelay::Resolved { query, ips } => {
                net.owners.remove(query);
                if let Some((ufrag, candidate)) = self.remote_names.remove(query) {
                    if ufrag.is_none() || ufrag == self.remote_ufrag {
                        for ip in ips.iter().take(2) {
                            let address = SocketAddr::new(ip.to_canonical(), candidate.port);
                            self.add_remote(address, &candidate, None);
                        }
                    }
                } else {
                    for round in self.current.iter_mut().chain(&mut self.next) {
                        round.resolved(*query, ips, &mut outcomes);
                    }
                }
                self.outcomes(outcomes, now);
                return self.advance(now, net);
            }
            FromRelay::Bound { socket, .. }
            | FromRelay::Connected { socket }
            | FromRelay::Gone { socket }
            | FromRelay::Received { socket, .. } => *socket,
        };
        let mut rounds = self
            .current
            .iter_mut()
            .chain(&mut self.next)
            .chain(&mut self.old);
        let Some(round) = rounds.find(|round| round.has_socket(place)) else {
            return;
        };
        match event {
            FromRelay::Bound {
                socket,
                port,
                ip,
                name,
            } => {
                round.bound(socket, port, ip, name, &mut outcomes);
            }
            FromRelay::Connected { socket } => round.connected(socket, now),
            FromRelay::Gone { socket } => {
                net.owners.remove(&socket);
                round.gone(socket, &mut outcomes);
            }
            FromRelay::Received { socket, from, data } => {
                round.received(socket, from, data, now, net, &mut outcomes);
            }
            FromRelay::Resolved { .. } => {}
        }
        self.outcomes(outcomes, now);
        self.advance(now, net);
    }

    fn outcomes(&mut self, outcomes: Vec<Outcome>, now: Instant) {
        for outcome in outcomes {
            match outcome {
                Outcome::Found { ufrag, index } => self.found_one(&ufrag, index),
                Outcome::Error { url, code, text } => {
                    self.tell(Event::IceCandidateError { url, code, text });
                }
                Outcome::Packet { from, to, data } => self.packet(from, to, &data, now),
            }
        }
    }

    fn found_one(&mut self, ufrag: &str, index: usize) {
        let mut rounds = self.current.iter().chain(&self.next);
        let Some(round) = rounds.find(|round| round.credentials.ufrag == ufrag) else {
            return;
        };
        let (line, candidate) = (round.lines[index].clone(), round.candidates[index].clone());
        let is_current = self
            .current
            .as_ref()
            .is_some_and(|current| std::ptr::eq(current, round));
        let event = Event::IceCandidate(Some(IceCandidate {
            candidate: line.clone(),
            mid: Some(round.mid.clone()),
            line: Some(round.line),
            username_fragment: Some(ufrag.to_owned()),
        }));
        let mut found = self.found.lock().expect("nobody panics with it");
        if let Some(known) = found.0.iter_mut().find(|known| known.ufrag == ufrag) {
            known.lines.push(line);
        }
        drop(found);
        self.tell(event);
        if let Some(rtc) = self.rtc.as_mut().filter(|_| is_current) {
            rtc.add_local_candidate(candidate);
            self.rtc_time = None;
        }
    }

    fn packet(&mut self, from: SocketAddr, to: SocketAddr, data: &[u8], now: Instant) {
        self.packets.1 += 1;
        let Some(rtc) = &mut self.rtc else {
            // The other side may have our answer before we have made use of it.
            if self.early.len() < 32 {
                self.early.push((from, to, data.to_vec()));
            }
            return;
        };
        let Ok(received) = Receive::new(Protocol::Udp, from, to, data) else {
            return;
        };
        let input = Input::Receive(now, received);
        if !rtc.accepts(&input) {
            return;
        }
        self.last_heard = now;
        if let Err(error) = rtc.handle_input(input) {
            log::debug!("A packet of a call was not understood: {error}");
        }
        self.poll(now);
    }

    // The clock.

    /// Does all that is due, and all that has become possible.
    pub fn advance(&mut self, now: Instant, net: &mut Net) {
        if self.is_closed {
            return;
        }
        for index in 0.. {
            let mut outcomes = Vec::new();
            let mut rounds = self
                .current
                .iter_mut()
                .chain(&mut self.next)
                .chain(&mut self.old);
            let Some(round) = rounds.nth(index) else {
                break;
            };
            round.advance(now, net, &mut outcomes);
            self.outcomes(outcomes, now);
        }
        self.finish_gathering();
        if self.rtc_time.is_none_or(|time| time <= now)
            && let Some(rtc) = &mut self.rtc
            && let Err(error) = rtc.handle_input(Input::Timeout(now))
        {
            log::warn!("A call has failed: {error}");
            return self.fail();
        }
        self.poll(now);
        self.pump(now);
        self.flush(now, net);
        self.watch(now);
        self.old.retain_mut(|round| {
            let is_over = round.until.is_some_and(|until| now >= until);
            if is_over {
                round.close(net);
            }
            !is_over
        });
    }

    fn finish_gathering(&mut self) {
        let Some(round) = self.next.as_ref().or(self.current.as_ref()) else {
            return;
        };
        if !round.is_complete || self.gathering != GatheringState::Gathering {
            return;
        }
        let mut found = self.found.lock().expect("nobody panics with it");
        for known in found
            .0
            .iter_mut()
            .filter(|known| known.ufrag == round.credentials.ufrag)
        {
            known.is_complete = true;
        }
        drop(found);
        self.tell(Event::IceCandidate(None));
        self.set_gathering(GatheringState::Complete);
    }

    pub fn next_time(&self) -> Option<Instant> {
        let rounds = self.current.iter().chain(&self.next).chain(&self.old);
        let mut next = rounds
            .filter_map(Round::next_time)
            .chain(self.rtc_time)
            .min();
        // For the states that come from silence.
        if self.agreed_at.is_some() && self.ice != IceState::Failed {
            let look = Instant::now() + Duration::from_secs(1);
            next = Some(next.map_or(look, |next| next.min(look)));
        }
        next
    }

    fn poll(&mut self, now: Instant) {
        while let Some(rtc) = &mut self.rtc {
            match rtc.poll_output() {
                Ok(Output::Timeout(time)) => {
                    self.rtc_time = Some(time);
                    return;
                }
                Ok(Output::Transmit(packet)) => {
                    let (source, to) = (packet.source, packet.destination);
                    self.outbox.push((source, to, packet.contents.to_vec()));
                }
                Ok(Output::Event(event)) => self.event(event, now),
                Err(error) => {
                    log::warn!("A call has failed: {error}");
                    return self.fail();
                }
            }
        }
    }

    fn flush(&mut self, now: Instant, net: &mut Net) {
        for (source, to, data) in std::mem::take(&mut self.outbox) {
            self.packets.0 += 1;
            for round in self
                .current
                .iter_mut()
                .chain(&mut self.next)
                .chain(&mut self.old)
            {
                if round.transmit(source, to, &data, now, net) {
                    break;
                }
            }
        }
    }

    // States.

    /// Works out the states of ICE and of the connection as the specification has them.
    fn watch(&mut self, now: Instant) {
        let silence = now.saturating_duration_since(self.last_heard);
        let is_complete = self.current.as_ref().is_some_and(|round| round.is_complete);
        let since = self.agreed_at.map(|at| now.saturating_duration_since(at));
        let ice = match self.raw_ice {
            _ if self.rtc.is_none() => IceState::New,
            IceConnectionState::Connected | IceConnectionState::Completed if silence < SILENCE => {
                match self.raw_ice {
                    IceConnectionState::Completed => IceState::Completed,
                    _ => IceState::Connected,
                }
            }
            IceConnectionState::New if !self.was_connected && self.remote_addresses.is_empty() => {
                IceState::New
            }
            _ if self.was_connected && silence >= LONG_SILENCE => IceState::Failed,
            IceConnectionState::New | IceConnectionState::Checking => {
                match since.is_some_and(|since| since > PATIENCE) && is_complete {
                    true => IceState::Failed,
                    false => IceState::Checking,
                }
            }
            _ if self.was_connected => IceState::Disconnected,
            _ => match since.is_some_and(|since| since > PATIENCE) && is_complete {
                true => IceState::Failed,
                false => IceState::Checking,
            },
        };
        if matches!(ice, IceState::Connected | IceState::Completed) {
            self.was_connected = true;
            if self.dtls == DtlsState::New {
                self.set_dtls(DtlsState::Connecting);
            }
            // Those that still wait for it.
            for old in &mut self.old {
                let soon = now + Duration::from_secs(5);
                old.until = Some(old.until.map_or(soon, |until| until.min(soon)));
            }
        }
        if self.ice != ice {
            // Pages wait for the one that comes first.
            if ice == IceState::Completed && self.ice != IceState::Connected {
                self.ice = IceState::Connected;
                self.tell(Event::Ice(IceState::Connected));
            }
            self.ice = ice;
            self.tell(Event::Ice(ice));
        }
        self.watch_connection();
    }

    fn set_dtls(&mut self, state: DtlsState) {
        if self.dtls != state && !matches!(self.dtls, DtlsState::Failed | DtlsState::Closed) {
            self.dtls = state;
            self.tell(Event::Dtls(state));
        }
    }

    fn watch_connection(&mut self) {
        let state = match (self.ice, self.dtls) {
            _ if self.is_closed => ConnectionState::Closed,
            (IceState::Failed, _) | (_, DtlsState::Failed) => ConnectionState::Failed,
            (IceState::Disconnected, _) => ConnectionState::Disconnected,
            (IceState::New, DtlsState::New | DtlsState::Closed) => ConnectionState::New,
            (IceState::New | IceState::Checking, _)
            | (_, DtlsState::New | DtlsState::Connecting) => ConnectionState::Connecting,
            _ => ConnectionState::Connected,
        };
        if self.connection != state {
            self.connection = state;
            self.tell(Event::Connection(state));
        }
    }

    /// Nothing can be done with it any more, but the page has to close it.
    pub fn fail(&mut self) {
        self.rtc = None;
        self.rtc_time = None;
        self.agreed_at = None;
        self.set_dtls(DtlsState::Failed);
        self.watch_connection();
        self.end_channel(|_| true, Some("the connection has failed"));
    }

    pub fn close(&mut self, now: Instant, net: &mut Net) {
        if self.is_closed {
            return;
        }
        // Whatever the channels still have goes out as far as there is room.
        self.pump(now);
        if let Some(rtc) = &mut self.rtc
            && rtc.close().is_ok()
        {
            _ = rtc.handle_input(Input::Timeout(now));
            self.poll(now);
        }
        self.flush(now, net);
        for round in self
            .current
            .iter_mut()
            .chain(&mut self.next)
            .chain(&mut self.old)
        {
            round.close(net);
        }
        self.is_closed = true;
        self.rtc = None;
        for channel in &self.channels {
            self.waiting
                .data
                .fetch_sub(channel.unsent, Ordering::Relaxed);
        }
        self.tell(Event::Closed);
    }

    fn event(&mut self, event: str0m::Event, now: Instant) {
        use str0m::Event as Theirs;
        match event {
            Theirs::IceConnectionStateChange(state) => self.raw_ice = state,
            Theirs::Connected => {
                self.set_dtls(DtlsState::Connecting);
                self.set_dtls(DtlsState::Connected);
            }
            Theirs::MediaData(data) => self.media(data, now),
            Theirs::KeyframeRequest(request) => {
                if let Some(mid) = self.mid(request.mid) {
                    let rid = request.rid.map(|rid| rid.to_string().into());
                    self.tell(Event::KeyFrameWanted { mid, rid });
                }
            }
            Theirs::EgressBitrateEstimate(
                BweKind::Twcc { estimate, .. } | BweKind::Remb { estimate, .. },
            ) => {
                // The encoder should not be bothered with every little change.
                let bitrate = estimate.as_u64();
                if bitrate.abs_diff(self.told_bitrate) * 25 > self.told_bitrate {
                    self.told_bitrate = bitrate;
                    self.tell(Event::Bitrate(bitrate));
                }
            }
            Theirs::ChannelOpen(id, _) => self.channel_open(id),
            Theirs::ChannelData(data) => {
                if let Some(channel) = self
                    .channels
                    .iter_mut()
                    .find(|known| known.theirs == Some(data.id))
                {
                    channel.stats.messages_received += 1;
                    channel.stats.bytes_received += data.data.len() as u64;
                    let event = Event::ChannelMessage {
                        channel: channel.id,
                        binary: data.binary,
                        data: data.data,
                    };
                    self.tell(event);
                }
            }
            Theirs::ChannelClose(id) => {
                self.end_channel(|channel| channel.theirs == Some(id), None);
            }
            Theirs::PeerStats(stats) => {
                let of = |stats: &PeerStats| {
                    let pair = stats.selected_candidate_pair.as_ref()?;
                    Some((pair.local.addr, pair.remote.addr))
                };
                let pair = of(&stats);
                let is_new = pair != self.peer_stats.as_ref().and_then(of);
                self.peer_stats = Some(stats);
                if let Some((_, remote)) = pair {
                    self.add_unknown_remote(remote);
                    if is_new {
                        self.tell(Event::Pair);
                    }
                }
            }
            Theirs::MediaIngressStats(stats) => {
                self.incoming.insert((stats.mid, stats.rid), stats);
            }
            Theirs::MediaEgressStats(stats) => {
                self.outgoing.insert((stats.mid, stats.rid), stats);
            }
            Theirs::Closed => {
                self.set_dtls(DtlsState::Closed);
                self.end_channel(|_| true, None);
            }
            _ => {}
        }
    }

    // Sound and pictures.

    fn mid(&self, theirs: Mid) -> Option<Arc<str>> {
        Some(
            self.sections
                .iter()
                .find(|section| section.theirs == theirs)?
                .mid
                .clone(),
        )
    }

    fn media(&mut self, data: MediaData, now: Instant) {
        let Some(mid) = self.mid(data.mid) else {
            return;
        };
        let Some(codec) = CodecName::from_theirs(data.params.spec().codec) else {
            return;
        };
        let key_frame = data.is_keyframe();
        let counted = self.counted_in.entry((data.mid, data.rid)).or_default();
        // `str0m` misses gaps when it has started anew in between. With a source of its own for
        // what is sent again, all padding is there and the numbers of this one have no holes.
        let (first, last) = (**data.seq_range.start(), **data.seq_range.end());
        let has_gap = data.params.resend().is_some()
            && counted
                .last_packet
                .replace(last)
                .is_some_and(|before| first != before + 1);
        let contiguous = data.contiguous && !has_gap;
        let is_first_key = counted.key_frames == 0 && !key_frame;
        counted.frames += 1;
        counted.packets += last.saturating_sub(first) + 1;
        counted.bytes += data.data.len() as u64;
        counted.key_frames += u64::from(key_frame);
        counted.payload = Some(*data.pt);
        if codec.kind() == Kind::Video && !key_frame && (is_first_key || !contiguous) {
            self.ask_for_key(data.mid, data.rid, now, false);
        }
        let rotation = match data.ext_vals.video_orientation {
            Some(VideoOrientation::Deg90) => 90,
            Some(VideoOrientation::Deg180) => 180,
            Some(VideoOrientation::Deg270) => 270,
            _ => 0,
        };
        // The last report says which time a number stood for.
        let captured = data.last_sender_info.and_then(|report| {
            let clock = f64::from(data.time.denom() as u32);
            let since = (data.time.numer() as u32).wrapping_sub(report.rtp_time.numer() as u32);
            let at = report.ntp_time.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs_f64();
            Duration::try_from_secs_f64(at + f64::from(since as i32) / clock).ok()
        });
        self.tell(Event::Media(Encoded {
            mid,
            rid: data.rid.map(|rid| rid.to_string().into()),
            codec,
            payload: *data.pt,
            time: data.time.numer(),
            key_frame,
            contiguous,
            captured,
            audio_level: data.ext_vals.audio_level,
            rotation,
            data: data.data,
        }));
    }

    fn ask_for_key(&mut self, mid: Mid, rid: Option<Rid>, now: Instant, by_page: bool) {
        // A whole new picture is large, so asking often makes a bad network worse.
        let pause = Duration::from_millis(if by_page { 100 } else { 500 });
        let counted = self.counted_in.entry((mid, rid)).or_default();
        if counted.asked_for_key.is_some_and(|at| now < at + pause) {
            return;
        }
        if let Some(mut writer) = self.rtc.as_mut().and_then(|rtc| rtc.writer(mid))
            && writer
                .request_keyframe(rid, KeyframeRequestKind::Pli)
                .is_ok()
        {
            counted.asked_for_key = Some(now);
            self.rtc_time = None;
        }
    }

    fn write(&mut self, encoded: &Encoded, now: Instant) {
        let theirs = their_mid(&encoded.mid);
        let Some(rtc) = &mut self.rtc else {
            return;
        };
        let Some(section) = self
            .sections
            .iter_mut()
            .find(|s| s.mid == encoded.mid && s.sends)
        else {
            return;
        };
        let clock = match encoded.codec {
            CodecName::Opus | CodecName::TelephoneEvent => Frequency::FORTY_EIGHT_KHZ,
            CodecName::Pcmu | CodecName::Pcma => Frequency::EIGHT_KHZ,
            _ => Frequency::NINETY_KHZ,
        };
        let Some(mut writer) = rtc.writer(theirs) else {
            return;
        };
        let rid = encoded.rid.as_deref().map(Rid::from);
        if let Some(rid) = rid {
            writer = writer.rid(rid);
        }
        if let Some(level) = encoded.audio_level {
            writer = writer.audio_level(level.min(0), level > -50);
        }
        if encoded.codec.kind() == Kind::Video {
            writer = writer.video_orientation(match encoded.rotation % 360 {
                90 => VideoOrientation::Deg90,
                180 => VideoOrientation::Deg180,
                270 => VideoOrientation::Deg270,
                _ => VideoOrientation::Deg0,
            });
        }
        section.last = Some((encoded.payload, encoded.time, now));
        let time = MediaTime::new(encoded.time, clock);
        match writer.write(
            Pt::new_with_value(encoded.payload),
            now,
            time,
            encoded.data.clone(),
        ) {
            Ok(()) => {
                let counted = self.counted_out.entry((theirs, rid)).or_default();
                counted.frames += 1;
                counted.key_frames += u64::from(encoded.key_frame);
                counted.payload = Some(encoded.payload);
                self.rtc_time = None;
            }
            Err(error) => log::debug!("Something could not be sent in a call: {error}"),
        }
    }

    fn tone(&mut self, mid: Arc<str>, event: u8, duration: Duration, now: Instant) {
        let theirs = their_mid(&mid);
        let section = self
            .sections
            .iter()
            .find(|section| section.mid == mid && section.sends);
        if let Some((payload, time, at)) = section.and_then(|section| section.last)
            && let Some(writer) = self.rtc.as_mut().and_then(|rtc| rtc.writer(theirs))
        {
            let event = TelephoneEvent {
                event,
                end: true,
                volume: 10,
                duration: duration.clamp(Duration::from_millis(40), Duration::from_secs(6)),
            };
            let passed = now.saturating_duration_since(at).as_millis() as u64 * 48;
            let time = MediaTime::new(time + passed, Frequency::FORTY_EIGHT_KHZ);
            let payload = Pt::new_with_value(payload);
            match writer
                .telephone_event(event)
                .write(payload, now, time, Vec::new())
            {
                Ok(()) => self.rtc_time = None,
                Err(error) => log::debug!("A tone could not be sent in a call: {error}"),
            }
        }
        self.tell(Event::ToneSent { mid });
    }

    // Channels.

    /// Hands those to `str0m` that it does not know yet.
    fn open_channels(&mut self) {
        let Some(rtc) = self.rtc.as_mut().filter(|_| self.has_data) else {
            return;
        };
        let mut taken = Vec::new();
        for channel in self
            .channels
            .iter_mut()
            .filter(|channel| channel.theirs.is_none())
        {
            let mut api = rtc.direct_api();
            if let Some(id) = channel.options.negotiated
                && api.channel_id_by_sctp_stream_id(id).is_some()
            {
                taken.push(channel.id);
                continue;
            }
            let options = &channel.options;
            channel.theirs = Some(api.create_data_channel(ChannelConfig {
                label: options.label.clone(),
                ordered: options.ordered,
                reliability: match options.reliability {
                    Reliability::Reliable => TheirReliability::Reliable,
                    Reliability::MaxRetransmits(retransmits) => {
                        TheirReliability::MaxRetransmits { retransmits }
                    }
                    Reliability::MaxPacketLifeTime(lifetime) => {
                        TheirReliability::MaxPacketLifetime { lifetime }
                    }
                },
                negotiated: options.negotiated,
                protocol: options.protocol.clone(),
            }));
        }
        self.rtc_time = None;
        let error = "the id is already in use";
        self.end_channel(|channel| taken.contains(&channel.id), Some(error));
    }

    fn channel_open(&mut self, theirs: TheirChannel) {
        let Some(rtc) = &mut self.rtc else {
            return;
        };
        let id = rtc
            .direct_api()
            .sctp_stream_id_by_channel_id(theirs)
            .unwrap_or_default();
        if let Some(channel) = self
            .channels
            .iter_mut()
            .find(|known| known.theirs == Some(theirs))
        {
            channel.is_open = true;
            channel.stream = Some(id);
            channel.stats.id = Some(id);
            self.channels_opened += 1;
            let channel = channel.id;
            return self.tell(Event::ChannelOpen {
                channel,
                id,
                options: None,
            });
        }
        if self.channels.len() >= MOST_CHANNELS {
            return rtc.direct_api().close_data_channel(theirs);
        }
        let config = rtc
            .channel(theirs)
            .and_then(|channel| channel.config().cloned());
        let config = config.unwrap_or_default();
        let options = ChannelOptions {
            label: config.label,
            protocol: config.protocol,
            ordered: config.ordered,
            reliability: match config.reliability {
                TheirReliability::Reliable => Reliability::Reliable,
                TheirReliability::MaxRetransmits { retransmits } => {
                    Reliability::MaxRetransmits(retransmits)
                }
                TheirReliability::MaxPacketLifetime { lifetime } => {
                    Reliability::MaxPacketLifeTime(lifetime)
                }
            },
            negotiated: None,
        };
        let channel = ChannelId(self.next_remote_channel);
        self.next_remote_channel += 2;
        self.channels_opened += 1;
        self.channels.push(Channel {
            id: channel,
            theirs: Some(theirs),
            options: options.clone(),
            stream: Some(id),
            queue: VecDeque::new(),
            queued: 0,
            unsent: 0,
            is_open: true,
            is_closing: false,
            stats: ChannelStats {
                channel,
                id: Some(id),
                messages_sent: 0,
                messages_received: 0,
                bytes_sent: 0,
                bytes_received: 0,
            },
        });
        self.tell(Event::ChannelOpen {
            channel,
            id,
            options: Some(options),
        });
    }

    /// Hands to `str0m` what it has room for, and finds out what went away.
    fn pump(&mut self, now: Instant) {
        let mut wrote = false;
        let mut sent = Vec::new();
        for channel in &mut self.channels {
            let (Some(rtc), Some(theirs), true) = (&mut self.rtc, channel.theirs, channel.is_open)
            else {
                continue;
            };
            let Some(mut open) = rtc.channel(theirs) else {
                continue;
            };
            while let Some((binary, data)) = channel.queue.front() {
                match open.write(*binary, data) {
                    Ok(true) => {
                        channel.stats.messages_sent += 1;
                        channel.stats.bytes_sent += data.len() as u64;
                        channel.queued -= data.len();
                        wrote = true;
                        channel.queue.pop_front();
                    }
                    Ok(false) => break,
                    Err(error) => {
                        log::debug!("A message could not be sent: {error}");
                        channel.queued -= data.len();
                        channel.queue.pop_front();
                    }
                }
            }
            // `str0m` also counts what it says itself to open a channel.
            let buffered = open.buffered_amount();
            let gone = channel.unsent.saturating_sub(channel.queued + buffered);
            channel.unsent -= gone;
            if gone > 0 {
                self.waiting.data.fetch_sub(gone, Ordering::Relaxed);
                sent.push((channel.id, gone));
            }
            if channel.is_closing && channel.queue.is_empty() && buffered == 0 {
                rtc.direct_api().close_data_channel(theirs);
                // Only once.
                channel.is_open = false;
                wrote = true;
            }
        }
        for (channel, bytes) in sent {
            self.tell(Event::ChannelSent { channel, bytes });
        }
        if wrote && let Some(rtc) = &mut self.rtc {
            _ = rtc.handle_input(Input::Timeout(now));
            self.poll(now);
        }
    }

    fn end_channel(&mut self, is_it: impl Fn(&Channel) -> bool, error: Option<&str>) {
        let mut ended = Vec::new();
        self.channels.retain(|channel| {
            let ends = is_it(channel);
            if ends {
                self.waiting
                    .data
                    .fetch_sub(channel.unsent, Ordering::Relaxed);
                ended.push(channel.id);
            }
            !ends
        });
        for channel in ended {
            self.channels_closed += 1;
            self.tell(Event::ChannelClosed {
                channel,
                error: error.map(str::to_owned),
            });
        }
    }

    // Numbers.

    fn stats(&mut self) -> Stats {
        let mut stats = Stats {
            packets_sent: self.packets.0,
            packets_received: self.packets.1,
            channels_opened: self.channels_opened,
            channels_closed: self.channels_closed,
            channels: self
                .channels
                .iter()
                .map(|channel| channel.stats.clone())
                .collect(),
            remote_candidates: self.remote_shown.clone(),
            dtls_client: self.is_client,
            available_outgoing_bitrate: Some(self.told_bitrate).filter(|bitrate| *bitrate > 0),
            ..Stats::default()
        };
        let round = self.current.as_ref().or(self.next.as_ref());
        stats.local_candidates = round.map(|round| round.shown.clone()).unwrap_or_default();
        if let Some(rtc) = &mut self.rtc {
            let api = rtc.direct_api();
            stats.remote_fingerprint = api.remote_dtls_fingerprint().map(|print| print.to_string());
        }
        if let Some(peer) = &self.peer_stats {
            stats.bytes_sent = peer.peer_bytes_tx;
            stats.bytes_received = peer.peer_bytes_rx;
            stats.pair = peer.selected_candidate_pair.as_ref().map(|pair| PairStats {
                local: round.and_then(|round| {
                    round
                        .candidates
                        .iter()
                        .position(|known| known.local() == pair.local.addr)
                }),
                remote: self
                    .remote_addresses
                    .iter()
                    .position(|known| *known == pair.remote.addr),
                round_trip: pair.current_round_trip_time,
                total_round_trip: pair.total_round_trip_time,
                responses_received: pair.responses_received,
            });
        }
        let nobody = Counted::default();
        let keys: HashSet<_> = self
            .incoming
            .keys()
            .chain(self.counted_in.keys())
            .copied()
            .collect();
        for (theirs, rid) in keys {
            let Some(mid) = self.mid(theirs) else {
                continue;
            };
            let counted = self.counted_in.get(&(theirs, rid)).unwrap_or(&nobody);
            let known = self.incoming.get(&(theirs, rid));
            let ssrc = self
                .rtc
                .as_mut()
                .and_then(|rtc| Some(*rtc.direct_api().stream_rx_by_mid(theirs, rid)?.ssrc()));
            stats.incoming.push(StreamStats {
                mid,
                rid: rid.map(|rid| rid.to_string().into()),
                ssrc,
                // Those of `str0m` are right, but come only from time to time.
                bytes: known.map_or(0, |known| known.bytes).max(counted.bytes),
                packets: known.map_or(0, |known| known.packets).max(counted.packets),
                frames: counted.frames,
                key_frames: counted.key_frames,
                nacks: known.map_or(0, |known| known.nacks),
                plis: known.map_or(0, |known| known.plis),
                firs: known.map_or(0, |known| known.firs),
                loss: known.and_then(|known| known.loss),
                packets_lost: None,
                jitter: known.map(|known| known.jitter),
                round_trip: known.and_then(|known| known.rtt),
                payload: counted.payload,
            });
        }
        let keys: HashSet<_> = self
            .outgoing
            .keys()
            .chain(self.counted_out.keys())
            .copied()
            .collect();
        for (theirs, rid) in keys {
            let Some(mid) = self.mid(theirs) else {
                continue;
            };
            let counted = self.counted_out.get(&(theirs, rid)).unwrap_or(&nobody);
            let known = self.outgoing.get(&(theirs, rid));
            let ssrc = self
                .rtc
                .as_mut()
                .and_then(|rtc| Some(*rtc.direct_api().stream_tx_by_mid(theirs, rid)?.ssrc()));
            let remote = known.and_then(|known| known.remote.as_ref());
            stats.outgoing.push(StreamStats {
                mid,
                rid: rid.map(|rid| rid.to_string().into()),
                ssrc,
                bytes: known.map_or(0, |known| known.bytes),
                packets: known.map_or(0, |known| known.packets),
                frames: counted.frames,
                key_frames: counted.key_frames,
                nacks: known.map_or(0, |known| known.nacks),
                plis: known.map_or(0, |known| known.plis),
                firs: known.map_or(0, |known| known.firs),
                loss: known.and_then(|known| known.loss),
                packets_lost: remote.map(|remote| remote.packets_lost),
                jitter: remote.map(|remote| remote.jitter),
                round_trip: known.and_then(|known| known.rtt),
                payload: counted.payload,
            });
        }
        stats
    }
}

fn build(agreed: &Agreed, certificate: &Certificate, now: Instant) -> Rtc {
    let mut config = RtcConfig::new()
        .set_crypto_provider(crate::crypto::provider())
        .set_dtls_cert(DtlsCert {
            certificate: certificate.certificate.clone(),
            private_key: certificate.key.clone(),
        })
        .set_dtls_version(DtlsVersion::Dtls12)
        .set_extension_map(extensions(&agreed.extensions))
        .enable_bwe(Some(Bitrate::bps(FIRST_BITRATE)))
        // Our own buffer for sound waits for what is late, and knows how long.
        .set_reordering_size_audio(2)
        .set_stats_interval(Some(Duration::from_millis(500)))
        .set_sctp_max_buffered_amount(SEND_BUFFER)
        .set_sctp_max_message_size(LARGEST_MESSAGE);
    codec::configure(config.codec_config(), &agreed.codecs);
    config.build(now)
}

fn extensions(numbers: &[(u8, &str)]) -> ExtensionMap {
    let mut map = ExtensionMap::empty();
    for (id, uri) in numbers {
        let extension = match *uri {
            "urn:ietf:params:rtp-hdrext:ssrc-audio-level" => Extension::AudioLevel,
            "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time" => {
                Extension::AbsoluteSendTime
            }
            codec::MID => Extension::RtpMid,
            codec::RID => Extension::RtpStreamId,
            codec::REPAIRED_RID => Extension::RepairedRtpStreamId,
            "urn:3gpp:video-orientation" => Extension::VideoOrientation,
            "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay" => Extension::PlayoutDelay,
            _ => Extension::TransportSequenceNumber,
        };
        map.set(*id, extension);
    }
    map
}
