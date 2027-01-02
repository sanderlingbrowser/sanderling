//! Two pages in one process, with a network between them that loses, delays and mixes up packets.
#![allow(dead_code)]

use std::collections::{BinaryHeap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use sanderling_calls::relay::{FromRelay, ToRelay};
use sanderling_calls::*;

#[derive(Clone, Copy)]
pub struct Quality {
    pub loss: f64,
    pub delay: Duration,
    /// Added to the delay at random, so that packets overtake each other.
    pub jitter: Duration,
}

pub const PERFECT: Quality = Quality {
    loss: 0.0,
    delay: Duration::ZERO,
    jitter: Duration::ZERO,
};
pub const BAD: Quality = Quality {
    loss: 0.03,
    delay: Duration::from_millis(10),
    jitter: Duration::from_millis(15),
};

enum ToHub {
    Computer(IpAddr, Inbox),
    Order(IpAddr, ToRelay),
    Quality(Quality),
    Cut(SocketAddr),
}

#[derive(Clone)]
pub struct FakeNetwork(Sender<ToHub>);

struct Late(Instant, u64, SocketAddr, SocketAddr, Vec<u8>);

impl PartialEq for Late {
    fn eq(&self, other: &Late) -> bool {
        self.1 == other.1
    }
}
impl Eq for Late {}
impl PartialOrd for Late {
    fn partial_cmp(&self, other: &Late) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Late {
    fn cmp(&self, other: &Late) -> std::cmp::Ordering {
        (other.0, other.1).cmp(&(self.0, self.1))
    }
}

/// Always the same numbers, so that a failure can be repeated.
pub struct Dice(pub u64);

impl Dice {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn chance(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn below(&mut self, end: usize) -> usize {
        (self.next() % end as u64) as usize
    }
}

impl FakeNetwork {
    pub fn new(quality: Quality) -> FakeNetwork {
        let (sender, orders) = channel();
        std::thread::spawn(move || hub(&orders, quality));
        FakeNetwork(sender)
    }

    pub fn set_quality(&self, quality: Quality) {
        self.0.send(ToHub::Quality(quality)).unwrap();
    }

    pub fn calls(&self, ip: &str) -> Calls {
        let ip = ip.parse().unwrap();
        let hub = self.0.clone();
        Calls::start(move |inbox| {
            hub.send(ToHub::Computer(ip, inbox)).unwrap();
            move |order| _ = hub.send(ToHub::Order(ip, order))
        })
        .unwrap()
    }
}

fn hub(orders: &Receiver<ToHub>, mut quality: Quality) {
    let mut computers: HashMap<IpAddr, Inbox> = HashMap::new();
    let mut sockets: HashMap<(IpAddr, u32), SocketAddr> = HashMap::new();
    let mut late: BinaryHeap<Late> = BinaryHeap::new();
    let (mut port, mut count, mut dice) = (40_000, 0, Dice(0x1234_5678_9abc_def1));
    loop {
        let wait = late.peek().map_or(Duration::from_secs(60), |late| {
            late.0.saturating_duration_since(Instant::now())
        });
        match orders.recv_timeout(wait) {
            Ok(ToHub::Computer(ip, inbox)) => _ = computers.insert(ip, inbox),
            Ok(ToHub::Quality(new)) => quality = new,
            Ok(ToHub::Cut(address)) => sockets.retain(|_, known| *known != address),
            Ok(ToHub::Order(ip, order)) => match order {
                ToRelay::Bind { socket, v6: true } => {
                    computers[&ip].received(FromRelay::Gone { socket });
                }
                ToRelay::Bind { socket, .. } => {
                    port += 1;
                    sockets.insert((ip, socket), SocketAddr::new(ip, port));
                    let bound = FromRelay::Bound {
                        socket,
                        port,
                        ip: Some(ip),
                        name: None,
                    };
                    computers[&ip].received(bound);
                }
                ToRelay::Send { socket, to, data } => {
                    assert!(data.len() <= 1400, "a packet has {} bytes", data.len());
                    if let Some(from) = sockets.get(&(ip, socket))
                        && dice.chance() >= quality.loss
                    {
                        count += 1;
                        let wait = quality.delay + quality.jitter.mul_f64(dice.chance());
                        late.push(Late(Instant::now() + wait, count, *from, to, data));
                    }
                }
                ToRelay::Close { socket } => _ = sockets.remove(&(ip, socket)),
                ToRelay::Resolve { query, .. } => {
                    computers[&ip].received(FromRelay::Resolved {
                        query,
                        ips: Vec::new(),
                    });
                }
                ToRelay::Connect { socket, .. } => {
                    computers[&ip].received(FromRelay::Gone { socket })
                }
                ToRelay::Took { .. } => {}
            },
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while late.peek().is_some_and(|late| late.0 <= Instant::now()) {
            let Late(_, _, from, to, data) = late.pop().unwrap();
            if let Some(((ip, socket), _)) = sockets.iter().find(|(_, address)| **address == to) {
                computers[ip].received(FromRelay::Received {
                    socket: *socket,
                    from,
                    data,
                });
            }
        }
    }
}

pub struct Side {
    pub peer: Peer,
    pub early: Vec<Option<IceCandidate>>,
    pub changes: Vec<Change>,
    pub media: Vec<Encoded>,
    pub messages: Vec<(ChannelId, bool, Vec<u8>)>,
    pub opened: Vec<(ChannelId, u16, Option<ChannelOptions>)>,
    pub closed: Vec<ChannelId>,
    pub sent: usize,
    pub received: usize,
    pub connection: ConnectionState,
    pub ice: Vec<IceState>,
    pub gathering: GatheringState,
    pub key_frames_wanted: Vec<(Arc<str>, Option<Arc<str>>)>,
    pub bitrate: u64,
    pub candidates: Vec<IceCandidate>,
    pub errors: Vec<(String, u16)>,
    pub tones: usize,
    pub is_closed: bool,
    /// Counts messages instead of keeping them.
    pub only_counts: bool,
}

impl Side {
    pub fn take_early(&mut self) {
        for candidate in std::mem::take(&mut self.early) {
            self.peer.add_candidate(candidate.as_ref()).unwrap();
        }
    }
}

pub struct Pair {
    pub sides: [Side; 2],
    pub events: Receiver<(usize, Event)>,
    pub calls: [Calls; 2],
}

pub fn config() -> Config {
    Config {
        codecs: usual_codecs(true, true, true),
        ..Config::default()
    }
}

impl Pair {
    pub fn new(quality: Quality) -> Pair {
        let network = FakeNetwork::new(quality);
        Pair::with(
            [network.calls("10.0.0.1"), network.calls("10.0.0.2")],
            &config(),
        )
    }

    pub fn with(mut calls: [Calls; 2], config: &Config) -> Pair {
        let (sender, events) = channel();
        let sides = [0, 1].map(|index| {
            let sender = sender.clone();
            let peer = calls[index].peer(config, move |event| _ = sender.send((index, event)));
            Side {
                peer: peer.unwrap(),
                early: Vec::new(),
                changes: Vec::new(),
                media: Vec::new(),
                messages: Vec::new(),
                opened: Vec::new(),
                closed: Vec::new(),
                sent: 0,
                received: 0,
                connection: ConnectionState::New,
                ice: Vec::new(),
                gathering: GatheringState::New,
                key_frames_wanted: Vec::new(),
                bitrate: 0,
                candidates: Vec::new(),
                errors: Vec::new(),
                tones: 0,
                is_closed: false,
                only_counts: false,
            }
        });
        Pair {
            sides,
            events,
            calls,
        }
    }

    /// The whole exchange, with the offer from `from`.
    pub fn negotiate(&mut self, from: usize) {
        let offer = self.sides[from]
            .peer
            .create_offer(OfferOptions::default())
            .unwrap();
        self.offer(from, &offer);
    }

    pub fn offer(&mut self, from: usize, offer: &str) {
        let to = 1 - from;
        let mut changes = self.sides[from]
            .peer
            .set_local(Some(SdpType::Offer), offer)
            .unwrap();
        self.sides[from].changes.append(&mut changes);
        let mut changes = self.sides[to]
            .peer
            .set_remote(SdpType::Offer, offer)
            .unwrap();
        self.sides[to].changes.append(&mut changes);
        self.answer(to);
    }

    pub fn answer(&mut self, from: usize) {
        let answer = self.sides[from].peer.create_answer().unwrap();
        let mut changes = self.sides[from]
            .peer
            .set_local(Some(SdpType::Answer), &answer)
            .unwrap();
        self.sides[from].changes.append(&mut changes);
        let to = 1 - from;
        let mut changes = self.sides[to]
            .peer
            .set_remote(SdpType::Answer, &answer)
            .unwrap();
        self.sides[to].changes.append(&mut changes);
        for side in &mut self.sides {
            side.take_early();
        }
    }

    fn take(&mut self, index: usize, event: Event) {
        let side = &mut self.sides[index];
        match event {
            Event::IceCandidate(candidate) => {
                side.candidates.extend(candidate.clone());
                let other = &mut self.sides[1 - index];
                let peer = &mut other.peer;
                match peer
                    .remote_description(true)
                    .or(peer.remote_description(false))
                {
                    None => other.early.push(candidate),
                    // Those of an offer that was ignored are ignored too.
                    Some(description) => {
                        let ufrag = candidate
                            .as_ref()
                            .and_then(|c| c.username_fragment.as_ref());
                        if ufrag.is_none_or(|ufrag| description.sdp.contains(&**ufrag)) {
                            peer.add_candidate(candidate.as_ref()).unwrap();
                        }
                    }
                }
            }
            Event::IceCandidateError { url, code, .. } => side.errors.push((url, code)),
            Event::Gathering(state) => side.gathering = state,
            Event::Ice(state) => side.ice.push(state),
            Event::Dtls(_) | Event::Pair => {}
            Event::Connection(state) => side.connection = state,
            Event::Media(encoded) => side.media.push(encoded),
            Event::KeyFrameWanted { mid, rid } => side.key_frames_wanted.push((mid, rid)),
            Event::Bitrate(bitrate) => side.bitrate = bitrate,
            Event::ChannelOpen {
                channel,
                id,
                options,
            } => side.opened.push((channel, id, options)),
            Event::ChannelMessage {
                channel,
                binary,
                data,
            } => {
                side.received += data.len();
                if !side.only_counts {
                    side.messages.push((channel, binary, data));
                }
            }
            Event::ChannelSent { bytes, .. } => side.sent += bytes,
            Event::ChannelClosed { channel, .. } => {
                side.peer.forget_channel(channel);
                side.closed.push(channel);
            }
            Event::ToneSent { .. } => side.tones += 1,
            Event::Closed => side.is_closed = true,
        }
    }

    pub fn wait(
        &mut self,
        what: &str,
        seconds: u64,
        mut is_done: impl FnMut(&mut [Side; 2]) -> bool,
    ) {
        let end = Instant::now() + Duration::from_secs(seconds);
        while !is_done(&mut self.sides) {
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "waited too long: {what}");
            let mut next = self
                .events
                .recv_timeout(left.min(Duration::from_millis(5)))
                .ok();
            while let Some((index, event)) = next {
                self.take(index, event);
                next = self.events.try_recv().ok();
            }
        }
    }

    pub fn wait_connected(&mut self) {
        self.wait("connected", 20, |sides| {
            sides
                .iter()
                .all(|side| side.connection == ConnectionState::Connected)
        });
    }
}

/// Something that `str0m` takes for VP8.
pub fn vp8(mid: &Arc<str>, payload: u8, number: u64, length: usize) -> Encoded {
    let key_frame = number.is_multiple_of(30);
    let mut data = vec![number as u8; length.max(12)];
    data[0] = if key_frame { 0x10 } else { 0x11 };
    data[3..6].copy_from_slice(&[0x9d, 0x01, 0x2a]);
    Encoded {
        mid: mid.clone(),
        rid: None,
        codec: CodecName::Vp8,
        payload,
        time: number * 3000,
        key_frame,
        contiguous: true,
        captured: None,
        audio_level: None,
        rotation: 90,
        data: data.into(),
    }
}

pub fn opus(mid: &Arc<str>, payload: u8, number: u64) -> Encoded {
    Encoded {
        mid: mid.clone(),
        rid: None,
        codec: CodecName::Opus,
        payload,
        time: number * 960,
        key_frame: false,
        contiguous: true,
        captured: None,
        audio_level: Some(-30),
        rotation: 0,
        data: (0..80)
            .map(|at| (at as u64 * 7 + number) as u8)
            .collect::<Vec<_>>()
            .into(),
    }
}
