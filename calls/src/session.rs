//! What the specification calls the JSEP state: transceivers, the descriptions of both sides and
//! what follows from them. It does no input or output and never waits, so that the DOM can ask it
//! at any time. What the two sides agree on goes to the calls thread as [`Agreed`].
//!
//! W3C steps are from <https://w3c.github.io/webrtc-pc/>, JSEP is RFC 9429.

use std::fmt::Write as _;
use std::sync::Arc;

use crate::codec::{self, EXTENSIONS, Numbers};
use crate::crypto::{random, random_text, random_u32};
use crate::sdp::{LONGEST_MID, LONGEST_RID, Media, OfferedCodec, Sdp, Section, Setup};
use crate::types::*;

/// More than any site needs, and few enough that nobody can fill the memory with them.
const MOST_TRANSCEIVERS: usize = 1024;
const MOST_ENCODINGS: usize = 8;
/// The largest message that we take, as in other browsers.
pub const LARGEST_MESSAGE: u32 = 262_144;

/// What `getTransceivers()` and its senders and receivers show.
#[derive(Clone, Debug, PartialEq)]
pub struct Transceiver {
    pub id: TransceiverId,
    pub kind: Kind,
    pub mid: Option<Arc<str>>,
    /// Without meaning once `stopped`.
    pub direction: Direction,
    pub current_direction: Option<Direction>,
    /// `stop()` was called, or the other side did not want it. `direction` reads "stopped".
    pub stopping: bool,
    /// `currentDirection` reads "stopped".
    pub stopped: bool,
    pub encodings: Vec<Encoding>,
    /// The streams that the sender's track belongs to, for the other side.
    pub streams: Vec<String>,
    /// The streams of the receiver's track, as the other side has said.
    pub remote_streams: Vec<String>,

    track: Option<String>,
    /// What `msid` says as the name of the track. It never changes.
    sender_name: String,
    /// Made by `addTrack()`, so a section that the other side offers can take it.
    by_track: bool,
    by_remote: bool,
    has_sent: bool,
    fired: Direction,
    preferences: Vec<Codec>,
    ssrc: u32,
    again: u32,
    /// The same for the other simulcast encodings, in their order.
    more: Vec<(u32, u32)>,
    /// Stopped, and both sides know it.
    gone: bool,
}

/// What a sender can encode, once both sides have agreed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sending {
    pub mid: Arc<str>,
    /// What the other side likes best comes first. `parameters` are those of the other side, such
    /// as `maxaveragebitrate` or the level of H.264.
    pub codecs: Vec<PayloadCodec>,
    /// The simulcast encodings that the other side takes. Empty if there is only one, without name.
    pub rids: Vec<Arc<str>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credentials {
    pub ufrag: String,
    pub password: String,
}

impl Credentials {
    fn new() -> Credentials {
        Credentials {
            ufrag: random_text(4),
            password: random_text(24),
        }
    }
}

/// What the calls thread needs to know when both sides have agreed.
#[derive(Clone, Debug)]
pub struct Agreed {
    /// The state as if the other side had just offered it, in the words of `str0m`.
    pub offer: String,
    pub local: Credentials,
    pub controlling: bool,
    pub codecs: Vec<(PayloadCodec, Option<u8>)>,
    /// The numbers of the header extensions.
    pub extensions: Vec<(u8, &'static str)>,
    pub sections: Vec<AgreedSection>,
    pub data: bool,
}

#[derive(Clone, Debug)]
pub struct AgreedSection {
    pub mid: Arc<str>,
    pub kind: Kind,
    pub direction: Direction,
    pub ssrc: u32,
    pub again: Option<u32>,
    /// Each with its source and the one that repeats lost packets. Empty without simulcast.
    pub rids: Vec<(Arc<str>, u32, Option<u32>)>,
}

/// Orders to the calls thread.
#[derive(Clone, Debug)]
pub enum Order {
    /// Find candidates, with these names and for these sections. The first section carries them.
    Gather {
        credentials: Credentials,
        mid: String,
        line: u16,
    },
    /// The description that asked for the last `Gather` is void.
    ForgetGathering,
    Agree(Box<Agreed>),
    RemoteCandidates {
        ufrag: Option<String>,
        lines: Vec<String>,
    },
}

#[derive(Clone, Debug)]
struct Applied {
    kind: SdpType,
    text: String,
    sdp: Arc<Sdp>,
}

/// Who a section belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Transceiver(TransceiverId),
    Data,
    Nobody,
}

#[derive(Clone, Debug)]
struct Slot {
    mid: Arc<str>,
    owner: Owner,
}

/// A description that was made but not set yet.
#[derive(Clone, Debug)]
struct Made {
    text: String,
    slots: Vec<Slot>,
}

type SavedTransceiver = (
    TransceiverId,
    Option<Arc<str>>,
    Vec<String>,
    Direction,
    Vec<Encoding>,
);

/// What a rollback brings back.
#[derive(Clone, Debug)]
struct Saved {
    slots: Vec<Slot>,
    transceivers: Vec<SavedTransceiver>,
    restart: bool,
}

struct Numbered {
    codec: Codec,
    payload: u8,
    again: Option<u8>,
    /// Both sides know the number, so it stays.
    fixed: bool,
}

pub struct Session {
    pub state: SignalingState,
    transceivers: Vec<Transceiver>,
    next_id: u32,
    slots: Vec<Slot>,
    current_local: Option<Applied>,
    current_remote: Option<Applied>,
    pending_local: Option<Applied>,
    pending_remote: Option<Applied>,
    last_offer: Option<Made>,
    last_answer: Option<Made>,
    saved: Option<Saved>,
    codecs: Vec<Numbered>,
    extensions: Vec<(u8, &'static str, bool)>,
    credentials: Credentials,
    /// For the next description, after an ICE restart.
    next_credentials: Option<Credentials>,
    has_gathered: bool,
    restart: bool,
    wants_data: bool,
    /// Whether we begin with DTLS.
    client: Option<bool>,
    controlling: Option<bool>,
    fingerprint: String,
    id: u64,
    version: u64,
    orders: Vec<Order>,
}

fn invalid_state(message: &str) -> Error {
    Error::new(ErrorKind::InvalidState, message)
}

fn invalid_access(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidAccess, message)
}

/// The events of a change, in the order of the specification.
#[derive(Default)]
struct Changes {
    made: Vec<Change>,
    removed: Vec<Change>,
    added: Vec<Change>,
}

impl Changes {
    fn in_order(self, state: Option<SignalingState>) -> Vec<Change> {
        let state = state.map(Change::SignalingState);
        self.made
            .into_iter()
            .chain(state)
            .chain(self.removed)
            .chain(self.added)
            .collect()
    }
}

impl Session {
    pub(crate) fn new(codecs: &[Codec], fingerprint: &str) -> Session {
        let mut numbers = Numbers::new([]);
        let mut numbered = Vec::new();
        for codec in codecs.iter().take(32) {
            let Some(payload) = numbers.next(codec::wanted_number(codec.name)) else {
                break;
            };
            let again = match codec.kind() {
                Kind::Video => numbers.next(Some(payload + 1)),
                Kind::Audio => None,
            };
            numbered.push(Numbered {
                codec: codec.clone(),
                payload,
                again,
                fixed: false,
            });
        }
        Session {
            state: SignalingState::Stable,
            transceivers: Vec::new(),
            next_id: 0,
            slots: Vec::new(),
            current_local: None,
            current_remote: None,
            pending_local: None,
            pending_remote: None,
            last_offer: None,
            last_answer: None,
            saved: None,
            codecs: numbered,
            extensions: (1..)
                .zip(EXTENSIONS)
                .map(|(id, (uri, ..))| (id, uri, false))
                .collect(),
            credentials: Credentials::new(),
            next_credentials: None,
            has_gathered: false,
            restart: false,
            wants_data: false,
            client: None,
            controlling: None,
            fingerprint: fingerprint.to_uppercase(),
            // Some read it as a signed number.
            id: u64::from_be_bytes(random()) >> 2,
            version: 1,
            orders: Vec::new(),
        }
    }

    pub(crate) fn take_orders(&mut self) -> Vec<Order> {
        std::mem::take(&mut self.orders)
    }

    pub(crate) fn close(&mut self) {
        self.state = SignalingState::Closed;
        for transceiver in &mut self.transceivers {
            transceiver.stopping = true;
            transceiver.stopped = true;
        }
    }

    // Transceivers.

    pub fn transceivers(&self) -> impl Iterator<Item = &Transceiver> {
        self.transceivers
            .iter()
            .filter(|transceiver| !transceiver.gone)
    }

    pub fn transceiver(&self, id: TransceiverId) -> Option<&Transceiver> {
        self.transceivers
            .iter()
            .find(|transceiver| transceiver.id == id)
    }

    fn get(&mut self, id: TransceiverId) -> Option<&mut Transceiver> {
        self.transceivers
            .iter_mut()
            .find(|transceiver| transceiver.id == id)
    }

    fn open(&mut self, id: TransceiverId) -> Result<&mut Transceiver, Error> {
        if self.state == SignalingState::Closed {
            return Err(invalid_state("the connection is closed"));
        }
        self.get(id)
            .filter(|transceiver| !transceiver.stopping)
            .ok_or_else(|| invalid_state("the transceiver is stopped"))
    }

    fn make(&mut self, kind: Kind, direction: Direction) -> Result<&mut Transceiver, Error> {
        if self.transceivers.len() >= MOST_TRANSCEIVERS {
            return Err(Error::new(
                ErrorKind::Operation,
                "there are too many transceivers",
            ));
        }
        let id = TransceiverId(self.next_id);
        self.next_id += 1;
        let made = Transceiver {
            id,
            kind,
            mid: None,
            direction,
            current_direction: None,
            stopping: false,
            stopped: false,
            encodings: vec![Encoding::default()],
            streams: Vec::new(),
            remote_streams: Vec::new(),
            track: None,
            sender_name: name(),
            by_track: false,
            by_remote: false,
            has_sent: false,
            fired: Direction::Inactive,
            preferences: Vec::new(),
            ssrc: random_u32().max(1),
            again: random_u32().max(1),
            more: (1..MOST_ENCODINGS).map(|_| (random_u32().max(1), random_u32().max(1))).collect(),
            gone: false,
        };
        self.transceivers.push(made);
        Ok(self.transceivers.last_mut().expect("just added"))
    }

    pub fn add_transceiver(
        &mut self,
        kind: Kind,
        direction: Direction,
        track: Option<&str>,
        streams: &[String],
        encodings: &[Encoding],
    ) -> Result<TransceiverId, Error> {
        if self.state == SignalingState::Closed {
            return Err(invalid_state("the connection is closed"));
        }
        let mut encodings: Vec<_> = encodings.iter().take(MOST_ENCODINGS).cloned().collect();
        let rids: Vec<_> = encodings
            .iter()
            .filter_map(|encoding| encoding.rid.as_deref())
            .collect();
        let wrong = |rid: &&str| {
            rid.is_empty()
                || rid.len() > LONGEST_RID
                || !rid.bytes().all(|byte| byte.is_ascii_alphanumeric())
                || rids.iter().filter(|other| other == &rid).count() > 1
        };
        if rids.iter().any(wrong) || (encodings.len() > 1 && rids.len() < encodings.len()) {
            return Err(Error::new(
                ErrorKind::Type,
                "the rids of the encodings are wrong",
            ));
        }
        let wrong = |encoding: &Encoding| {
            encoding
                .scale_down_by
                .is_some_and(|by| by.is_nan() || by < 1.0)
        };
        if encodings.iter().any(wrong) {
            return Err(Error::new(
                ErrorKind::Range,
                "scaleResolutionDownBy is less than 1",
            ));
        }
        if kind == Kind::Audio {
            encodings.truncate(1);
        }
        if encodings.is_empty() {
            encodings.push(Encoding::default());
        }
        let made = self.make(kind, direction)?;
        made.encodings = encodings;
        made.streams = clean(streams);
        made.track = track.map(str::to_owned);
        if let Some(track) = track.filter(|track| is_token(track)) {
            made.sender_name = track.to_owned();
        }
        Ok(made.id)
    }

    /// `addTrack()`: takes a sender that is free, or makes a new transceiver.
    pub fn add_track(
        &mut self,
        kind: Kind,
        track: &str,
        streams: &[String],
    ) -> Result<TransceiverId, Error> {
        if self.state == SignalingState::Closed {
            return Err(invalid_state("the connection is closed"));
        }
        if self
            .transceivers
            .iter()
            .any(|t| !t.stopping && t.track.as_deref() == Some(track))
        {
            return Err(invalid_access("the track is already sent"));
        }
        let free = self.transceivers.iter_mut().find(|transceiver| {
            transceiver.kind == kind
                && transceiver.track.is_none()
                && !transceiver.stopping
                && !transceiver.has_sent
        });
        if let Some(free) = free {
            free.track = Some(track.to_owned());
            free.streams = clean(streams);
            free.direction = Direction::new(true, free.direction.receives());
            free.by_track = true;
            return Ok(free.id);
        }
        let id = self.add_transceiver(kind, Direction::SendRecv, Some(track), streams, &[])?;
        self.open(id)?.by_track = true;
        Ok(id)
    }

    pub fn remove_track(&mut self, id: TransceiverId) -> Result<(), Error> {
        if self.state == SignalingState::Closed {
            return Err(invalid_state("the connection is closed"));
        }
        if let Some(transceiver) = self.get(id).filter(|t| !t.stopping && t.track.is_some()) {
            transceiver.track = None;
            transceiver.direction = Direction::new(false, transceiver.direction.receives());
        }
        Ok(())
    }

    /// `replaceTrack()` never needs another negotiation, since the encoder makes of any track what
    /// was agreed.
    pub fn replace_track(&mut self, id: TransceiverId, track: Option<&str>) -> Result<(), Error> {
        self.open(id)?.track = track.map(str::to_owned);
        Ok(())
    }

    pub fn set_streams(&mut self, id: TransceiverId, streams: &[String]) -> Result<(), Error> {
        self.open(id)?.streams = clean(streams);
        Ok(())
    }

    pub fn set_direction(&mut self, id: TransceiverId, direction: Direction) -> Result<(), Error> {
        self.open(id)?.direction = direction;
        Ok(())
    }

    pub fn stop(&mut self, id: TransceiverId) -> Result<(), Error> {
        if self.state == SignalingState::Closed {
            return Err(invalid_state("the connection is closed"));
        }
        if let Some(transceiver) = self.get(id) {
            transceiver.stopping = true;
            // Nobody else knows about it.
            transceiver.stopped |= transceiver.mid.is_none();
        }
        Ok(())
    }

    /// `setParameters()`: everything but the number and the names of the encodings may change.
    pub fn set_encodings(
        &mut self,
        id: TransceiverId,
        encodings: &[Encoding],
    ) -> Result<(), Error> {
        let transceiver = self.open(id)?;
        let same = |(new, old): (&Encoding, &Encoding)| new.rid == old.rid;
        if encodings.len() != transceiver.encodings.len()
            || !encodings.iter().zip(&transceiver.encodings).all(same)
        {
            return Err(Error::new(
                ErrorKind::InvalidModification,
                "the encodings are not those of getParameters()",
            ));
        }
        transceiver.encodings = encodings.to_vec();
        Ok(())
    }

    pub fn set_codec_preferences(
        &mut self,
        id: TransceiverId,
        codecs: &[Codec],
    ) -> Result<(), Error> {
        let kind = self.open(id)?.kind;
        let mut chosen: Vec<Codec> = Vec::new();
        for codec in codecs {
            let known = self.codecs.iter().map(|known| &known.codec).find(|known| {
                let Codec {
                    name,
                    clock_rate,
                    channels,
                    parameters,
                    ..
                } = codec;
                known.kind() == kind
                    && codec::same(known, *name, *clock_rate, *channels, parameters)
            });
            let Some(known) = known else {
                return Err(Error::new(
                    ErrorKind::InvalidModification,
                    "a codec is not one of getCapabilities()",
                ));
            };
            if !chosen.contains(known) {
                chosen.push(known.clone());
            }
        }
        self.open(id)?.preferences = chosen;
        Ok(())
    }

    /// The first data channel needs a section.
    pub(crate) fn want_data(&mut self) {
        self.wants_data = true;
    }

    /// `restartIce()`
    pub fn restart_ice(&mut self) {
        self.restart = true;
    }

    /// What the other side takes from this sender, if anything now.
    pub fn sending(&self, id: TransceiverId) -> Option<Sending> {
        let transceiver = self.transceiver(id)?;
        if transceiver.stopped || !transceiver.current_direction?.sends() {
            return None;
        }
        let mid = transceiver.mid.clone()?;
        let index = self
            .slots
            .iter()
            .position(|slot| slot.owner == Owner::Transceiver(id))?;
        let local = self.latest(true)?.sdp.sections.get(index)?.clone();
        let remote = self.latest(false)?.sdp.sections.get(index)?.clone();
        let codecs = self.common(&local, &remote);
        let codecs = codecs
            .into_iter()
            .filter(|(known, _)| known.codec.encodes)
            .map(|(known, theirs)| PayloadCodec {
                payload: theirs.payload,
                codec: Codec {
                    parameters: theirs.parameters.clone(),
                    ..known.codec.clone()
                },
            })
            .collect();
        Some(Sending {
            mid,
            codecs,
            rids: agreed_rids(transceiver, &remote),
        })
    }

    /// The codecs that this receiver can get, as they are numbered in packets.
    pub fn receiving(&self, id: TransceiverId) -> Vec<PayloadCodec> {
        let index = self
            .slots
            .iter()
            .position(|slot| slot.owner == Owner::Transceiver(id));
        let section = |local| self.latest(local)?.sdp.sections.get(index?);
        let (Some(local), Some(remote)) = (section(true), section(false)) else {
            return Vec::new();
        };
        let codecs = self.common(local, remote).into_iter();
        codecs
            .map(|(known, _)| PayloadCodec {
                payload: known.payload,
                codec: known.codec.clone(),
            })
            .collect()
    }

    /// The header extensions of sound or of pictures, with their numbers.
    pub fn header_extensions(&self, kind: Kind) -> Vec<(u8, &'static str)> {
        self.extensions_for(kind)
    }

    /// None as long as there is no section for data channels.
    pub fn largest_message(&self) -> Option<u32> {
        let remote = self.current_remote.as_ref()?;
        let data = remote
            .sdp
            .sections
            .iter()
            .find(|s| s.media == Media::Data && !s.rejected)?;
        // RFC 8841: 64 KiB unless it says so, and zero for no limit.
        Some(match data.max_message_size {
            None => 65_536,
            Some(0) => LARGEST_MESSAGE,
            Some(size) => size.min(LARGEST_MESSAGE.into()) as u32,
        })
    }

    // Descriptions.

    /// The four descriptions of the specification.
    pub(crate) fn description(&self, local: bool, pending: bool) -> Option<Description> {
        let applied = match (local, pending) {
            (true, true) => &self.pending_local,
            (true, false) => &self.current_local,
            (false, true) => &self.pending_remote,
            (false, false) => &self.current_remote,
        };
        let applied = applied.as_ref()?;
        Some(Description {
            kind: applied.kind,
            sdp: applied.text.clone(),
        })
    }

    /// The one that counts for the calls thread.
    fn latest(&self, local: bool) -> Option<&Applied> {
        let answered = |applied: &&Applied| {
            applied.kind == SdpType::Pranswer
                || matches!(
                    self.state,
                    SignalingState::HaveLocalPranswer | SignalingState::HaveRemotePranswer
                )
        };
        let (pending, current) = match local {
            true => (&self.pending_local, &self.current_local),
            false => (&self.pending_remote, &self.current_remote),
        };
        pending.as_ref().filter(answered).or(current.as_ref())
    }

    /// Which candidates belong to the description: those that were found under this name.
    pub(crate) fn ufrag_of(text: &str) -> Option<&str> {
        text.lines()
            .find_map(|line| line.strip_prefix("a=ice-ufrag:"))
    }

    pub fn create_offer(&mut self, options: OfferOptions) -> Result<String, Error> {
        match self.state {
            SignalingState::Stable | SignalingState::HaveLocalOffer => {}
            SignalingState::Closed => return Err(invalid_state("the connection is closed")),
            _ => return Err(invalid_state("the other side has offered something")),
        }
        for (kind, receive) in [
            (Kind::Audio, options.receive_audio),
            (Kind::Video, options.receive_video),
        ] {
            let mut of_kind = self
                .transceivers
                .iter_mut()
                .filter(|t| t.kind == kind && !t.stopping);
            match receive {
                Some(false) => {
                    of_kind.for_each(|t| t.direction = Direction::new(t.direction.sends(), false))
                }
                Some(true) if !of_kind.any(|t| t.direction.receives()) => {
                    self.make(kind, Direction::RecvOnly)?;
                }
                _ => {}
            }
        }
        if (options.ice_restart || self.restart) && self.has_gathered {
            self.next_credentials.get_or_insert_with(Credentials::new);
        }
        let credentials = self
            .next_credentials
            .clone()
            .unwrap_or_else(|| self.credentials.clone());

        let is_rejected = |applied: &Option<Applied>, index: usize| {
            let section = applied
                .as_ref()
                .and_then(|applied| applied.sdp.sections.get(index));
            section.is_some_and(|section| section.rejected)
        };
        let is_waiting = |t: &&Transceiver| t.mid.is_none() && !t.stopping;
        let mut waiting: std::collections::VecDeque<_> = self
            .transceivers
            .iter()
            .filter(is_waiting)
            .map(|transceiver| transceiver.id)
            .collect();
        let mut mids: Vec<Arc<str>> = self.slots.iter().map(|slot| slot.mid.clone()).collect();
        let mut new_mid = || {
            let free = (0..).map(|number: u32| number.to_string());
            let mid: Arc<str> = free
                .into_iter()
                .find(|mid| !mids.iter().any(|other| **other == **mid))
                .expect("numbers do not run out")
                .into();
            mids.push(mid.clone());
            mid
        };
        let mut slots = Vec::new();
        for (index, slot) in self.slots.iter().enumerate() {
            let is_dead = match slot.owner {
                Owner::Transceiver(id) => self.transceiver(id).is_none_or(|t| t.stopping),
                Owner::Data => false,
                Owner::Nobody => true,
            };
            let is_free = is_dead
                && is_rejected(&self.current_local, index)
                && is_rejected(&self.current_remote, index)
                && self.state == SignalingState::Stable;
            slots.push(match is_free.then(|| waiting.pop_front()).flatten() {
                Some(id) => Slot {
                    mid: new_mid(),
                    owner: Owner::Transceiver(id),
                },
                None => slot.clone(),
            });
        }
        slots.extend(waiting.into_iter().map(|id| Slot {
            mid: new_mid(),
            owner: Owner::Transceiver(id),
        }));
        if self.wants_data && !slots.iter().any(|slot| slot.owner == Owner::Data) {
            slots.push(Slot {
                mid: new_mid(),
                owner: Owner::Data,
            });
        }

        let mut text = String::new();
        let mut group = Vec::new();
        for (index, slot) in slots.iter().enumerate() {
            let before = self
                .slots
                .get(index)
                .filter(|before| before.mid == slot.mid);
            let transceiver = match slot.owner {
                Owner::Transceiver(id) => self.transceiver(id).filter(|t| !t.stopping),
                _ => None,
            };
            match (slot.owner, transceiver) {
                (Owner::Data, _) => {
                    self.write_data(&mut text, slot, None, "actpass", &credentials);
                    group.push(slot.mid.clone());
                }
                (_, Some(transceiver)) => {
                    let codecs: Vec<_> = self.offered(transceiver, transceiver.direction);
                    let section = Written {
                        slot,
                        transceiver,
                        direction: transceiver.direction,
                        codecs: codecs.iter().map(|codec| (*codec, None)).collect(),
                        extensions: self.extensions_for(transceiver.kind),
                        rids: transceiver.offered_rids(),
                    };
                    self.write_media(&mut text, section, "actpass", &credentials);
                    group.push(slot.mid.clone());
                }
                _ => {
                    let old = self.current_local.as_ref().or(self.pending_local.as_ref());
                    let old = before.and_then(|_| old?.sdp.sections.get(index));
                    write_rejected(&mut text, &slot.mid, old);
                }
            }
        }
        let text = self.head(&group) + &text;
        self.version += 1;
        self.last_offer = Some(Made {
            text: text.clone(),
            slots,
        });
        Ok(text)
    }

    pub fn create_answer(&mut self) -> Result<String, Error> {
        if !matches!(
            self.state,
            SignalingState::HaveRemoteOffer | SignalingState::HaveLocalPranswer
        ) {
            return Err(invalid_state("the other side has offered nothing"));
        }
        let offer = self
            .pending_remote
            .as_ref()
            .expect("an offer in this state")
            .sdp
            .clone();
        let changed = match (&self.current_remote, offer.first()) {
            (Some(before), Some(now)) => {
                before
                    .sdp
                    .first()
                    .and_then(|first| first.transport.ufrag.clone())
                    != now.transport.ufrag
            }
            _ => false,
        };
        if changed && self.has_gathered {
            self.next_credentials.get_or_insert_with(Credentials::new);
        }
        let credentials = self
            .next_credentials
            .clone()
            .unwrap_or_else(|| self.credentials.clone());
        let setup = match (
            offer.first().and_then(|first| first.transport.setup),
            self.client,
        ) {
            (Some(Setup::Active), _) => "passive",
            (Some(Setup::Passive), _) => "active",
            (_, Some(false)) => "passive",
            _ => "active",
        };
        // Everything goes over one connection, which is that of the first section.
        let carried = |section: &Section| match (&offer.bundle, &section.mid) {
            (Some(mids), Some(mid)) => mids.contains(mid),
            _ => offer
                .first()
                .is_some_and(|first| std::ptr::eq(first, section)),
        };

        let mut text = String::new();
        let mut group = Vec::new();
        for (section, slot) in offer.sections.iter().zip(&self.slots) {
            let taken = !section.rejected && carried(section);
            let transceiver = match slot.owner {
                Owner::Transceiver(id) => self.transceiver(id).filter(|t| !t.stopping),
                _ => None,
            };
            match (slot.owner, transceiver) {
                (Owner::Data, _) if taken => {
                    self.write_data(&mut text, slot, Some(section), setup, &credentials);
                    group.push(slot.mid.clone());
                    continue;
                }
                (_, Some(transceiver)) if taken => {
                    let direction = transceiver.direction.and(section.direction.reversed());
                    let ours = self.offered(transceiver, direction);
                    let mut codecs: Vec<_> = section
                        .codecs
                        .iter()
                        .filter_map(|theirs| {
                            let codec = ours.iter().find(|ours| theirs.is(&ours.codec))?;
                            Some((*codec, Some(theirs)))
                        })
                        .collect();
                    if !transceiver.preferences.is_empty() {
                        let place = |known: &Numbered| {
                            ours.iter().position(|ours| std::ptr::eq(*ours, known))
                        };
                        codecs.sort_by_key(|(known, _)| place(known));
                    }
                    if codecs
                        .iter()
                        .any(|(known, _)| known.codec.name != CodecName::TelephoneEvent)
                    {
                        let mut extensions = self.extensions_for(transceiver.kind);
                        extensions.retain(|(id, uri)| {
                            section
                                .extensions
                                .iter()
                                .any(|(theirs, name)| theirs == id && name == uri)
                        });
                        let rids = agreed_rids(transceiver, section);
                        let section = Written {
                            slot,
                            transceiver,
                            direction,
                            codecs,
                            extensions,
                            rids,
                        };
                        self.write_media(&mut text, section, setup, &credentials);
                        group.push(slot.mid.clone());
                        continue;
                    }
                }
                _ => {}
            }
            write_rejected(&mut text, &slot.mid, Some(section));
        }
        // An offer without a group gets an answer without one.
        let group = if offer.bundle.is_some() {
            group
        } else {
            Vec::new()
        };
        let text = self.head(&group) + &text;
        self.version += 1;
        self.last_answer = Some(Made {
            text: text.clone(),
            slots: self.slots.clone(),
        });
        Ok(text)
    }

    /// `kind` is missing for `setLocalDescription()` without an argument, and `text` may be empty.
    pub(crate) fn set_local(
        &mut self,
        kind: Option<SdpType>,
        text: &str,
    ) -> Result<Vec<Change>, Error> {
        use SignalingState::*;
        if self.state == Closed {
            return Err(invalid_state("the connection is closed"));
        }
        let kind = kind.unwrap_or(match self.state {
            Stable | HaveLocalOffer | HaveRemotePranswer => SdpType::Offer,
            _ => SdpType::Answer,
        });
        let allowed = match kind {
            SdpType::Rollback => return self.roll_back(),
            SdpType::Offer => matches!(self.state, Stable | HaveLocalOffer),
            _ => matches!(self.state, HaveRemoteOffer | HaveLocalPranswer),
        };
        if !allowed {
            return Err(invalid_state(
                "this description does not fit the signaling state",
            ));
        }
        let made = match kind {
            SdpType::Offer => &self.last_offer,
            _ => &self.last_answer,
        };
        // Without a text it is the one that was made last. Transceivers may have come since then.
        let made = match made {
            Some(made) if !text.is_empty() => made.clone(),
            _ => {
                match kind {
                    SdpType::Offer => self.create_offer(OfferOptions::default())?,
                    _ => self.create_answer()?,
                };
                let made = if kind == SdpType::Offer {
                    &self.last_offer
                } else {
                    &self.last_answer
                };
                made.clone().expect("just made")
            }
        };
        let text = if text.is_empty() { &made.text } else { text };
        let sdp = Sdp::parse(text)?;
        if *text != made.text {
            self.check_munged(&sdp, &made)?;
        }

        let applied = Applied {
            kind,
            text: text.to_owned(),
            sdp: Arc::new(sdp),
        };
        let mut changes = Changes::default();
        if kind == SdpType::Offer {
            self.save();
            for slot in &made.slots {
                if let Owner::Transceiver(id) = slot.owner
                    && let Some(transceiver) = self.get(id)
                {
                    transceiver.mid = Some(slot.mid.clone());
                }
            }
            self.slots = made.slots;
        }
        self.gather(&applied.sdp);
        let before = self.state;
        match kind {
            SdpType::Offer => {
                self.pending_local = Some(applied);
                self.state = HaveLocalOffer;
            }
            SdpType::Pranswer => {
                self.pending_local = Some(applied);
                self.state = HaveLocalPranswer;
                self.agree(&mut changes, false);
            }
            _ => {
                self.current_remote = self.pending_remote.take();
                self.pending_local = None;
                self.current_local = Some(applied);
                self.become_stable();
                self.agree(&mut changes, true);
            }
        }
        Ok(changes.in_order((self.state != before).then_some(self.state)))
    }

    /// Sites change descriptions before they set them, although they should not. Codecs and their
    /// parameters can change, but not what it is about.
    fn check_munged(&self, sdp: &Sdp, made: &Made) -> Result<(), Error> {
        let original = Sdp::parse(&made.text)?;
        let same = sdp.sections.len() == original.sections.len()
            && sdp
                .sections
                .iter()
                .zip(&original.sections)
                .all(|(new, old)| {
                    new.mid == old.mid
                        && new.media == old.media
                        && (new.rejected || new.transport.ufrag == old.transport.ufrag)
                        && (new.rejected || new.transport.password == old.transport.password)
                        && (new.rejected
                            || new.transport.fingerprints == old.transport.fingerprints)
                });
        if same {
            Ok(())
        } else {
            Err(Error::new(
                ErrorKind::InvalidModification,
                "the description is not the one that was made last",
            ))
        }
    }

    pub(crate) fn set_remote(&mut self, kind: SdpType, text: &str) -> Result<Vec<Change>, Error> {
        use SignalingState::*;
        if self.state == Closed {
            return Err(invalid_state("the connection is closed"));
        }
        let allowed = match kind {
            SdpType::Rollback => return self.roll_back(),
            // From `HaveLocalOffer` it takes our own offer back first.
            SdpType::Offer => matches!(self.state, Stable | HaveRemoteOffer | HaveLocalOffer),
            _ => matches!(self.state, HaveLocalOffer | HaveRemotePranswer),
        };
        if !allowed {
            return Err(invalid_state(
                "this description does not fit the signaling state",
            ));
        }
        let sdp = Sdp::parse(text)?;
        self.check_remote(kind, &sdp)?;

        let mut changes = Changes::default();
        let before = self.state;
        if kind == SdpType::Offer {
            if self.state == HaveLocalOffer {
                self.restore(&mut changes);
            }
            self.save();
            self.take_offer(&sdp, &mut changes)?;
        }
        for (index, section) in sdp.sections.iter().enumerate() {
            let Some(Slot {
                owner: Owner::Transceiver(id),
                ..
            }) = self.slots.get(index).cloned()
            else {
                continue;
            };
            let receives = !section.rejected && section.direction.sends();
            self.set_receiver(id, receives, &section.streams, &mut changes);
        }
        let lines = sdp
            .sections
            .iter()
            .flat_map(|section| section.candidates.iter().cloned())
            .collect();
        let first = sdp.first();
        let remote_candidates = Order::RemoteCandidates {
            ufrag: first.and_then(|first| first.transport.ufrag.clone()),
            lines,
        };
        let applied = Applied {
            kind,
            text: text.to_owned(),
            sdp: Arc::new(sdp),
        };
        match kind {
            SdpType::Offer => {
                self.pending_remote = Some(applied);
                self.state = HaveRemoteOffer;
            }
            SdpType::Pranswer => {
                self.pending_remote = Some(applied);
                self.state = HaveRemotePranswer;
                self.agree(&mut changes, false);
            }
            _ => {
                self.current_local = self.pending_local.take();
                self.pending_remote = None;
                self.current_remote = Some(applied);
                self.become_stable();
                self.agree(&mut changes, true);
            }
        }
        self.orders.push(remote_candidates);
        Ok(changes.in_order((self.state != before).then_some(self.state)))
    }

    fn check_remote(&self, kind: SdpType, sdp: &Sdp) -> Result<(), Error> {
        if let Some(first) = sdp.first().filter(|first| !first.rejected) {
            let transport = &first.transport;
            if transport.ufrag.is_none() || transport.password.is_none() {
                return Err(invalid_access(
                    "the description has no name and password for ICE",
                ));
            }
            let known =
                |(hash, _): &&(String, String)| matches!(hash.as_str(), "sha-256" | "sha-1");
            let Some(fingerprint) = transport.fingerprints.iter().find(known) else {
                return Err(invalid_access(
                    "the description has no fingerprint that is understood",
                ));
            };
            let before = self
                .current_remote
                .as_ref()
                .and_then(|before| before.sdp.first());
            if let Some(before) = before.filter(|before| !before.rejected)
                && !before.transport.fingerprints.contains(fingerprint)
            {
                return Err(invalid_access("the other side is not the same as before"));
            }
            if kind != SdpType::Offer && transport.setup == Some(Setup::ActPass) {
                return Err(invalid_access("an answer has to choose a role for DTLS"));
            }
        }
        for section in &sdp.sections {
            if matches!(section.media, Media::Rtp(_)) && !section.rejected && !section.rtcp_mux {
                return Err(invalid_access("a section is without rtcp-mux"));
            }
        }
        let same = |new: &Section, slot: &Slot| {
            let kind = match slot.owner {
                Owner::Transceiver(id) => self.transceiver(id).map(|t| Media::Rtp(t.kind)),
                Owner::Data => Some(Media::Data),
                Owner::Nobody => None,
            };
            kind.is_none_or(|kind| kind == new.media)
        };
        if kind == SdpType::Offer {
            // Our own offer goes away, so it does not count.
            let slots = self
                .saved
                .as_ref()
                .map_or(&self.slots, |saved| &saved.slots);
            let fits = |(index, slot): (usize, &Slot)| {
                sdp.sections.get(index).is_some_and(|new| {
                    // Another name means that a section of something that ended is used again.
                    same(new, slot) || new.mid.as_deref() != Some(&slot.mid)
                })
            };
            if !slots.iter().enumerate().all(fits) {
                return Err(invalid_access(
                    "sections of the last description are missing or have changed",
                ));
            }
        } else {
            let fits = |(new, slot): (&Section, &Slot)| {
                same(new, slot) && new.mid.as_deref().is_none_or(|mid| *mid == *slot.mid)
            };
            if sdp.sections.len() != self.slots.len()
                || !sdp.sections.iter().zip(&self.slots).all(fits)
            {
                return Err(invalid_access(
                    "the sections of the answer are not those of the offer",
                ));
            }
        }
        Ok(())
    }

    /// Finds or makes a transceiver for each section (JSEP, section 5.10).
    fn take_offer(&mut self, sdp: &Sdp, changes: &mut Changes) -> Result<(), Error> {
        let mut slots = Vec::with_capacity(sdp.sections.len());
        for (index, section) in sdp.sections.iter().enumerate() {
            let mid: Arc<str> = match &section.mid {
                Some(mid) => mid.as_str().into(),
                None => match self.slots.get(index) {
                    Some(slot) => slot.mid.clone(),
                    None => format!("x{index}").into(),
                },
            };
            let owner = match section.media {
                Media::Data => Owner::Data,
                Media::Other => Owner::Nobody,
                Media::Rtp(kind) => {
                    let known = self
                        .transceivers
                        .iter()
                        .find(|t| t.mid.as_ref() == Some(&mid));
                    match known.map(|transceiver| transceiver.id) {
                        Some(id) => Owner::Transceiver(id),
                        None if section.rejected => Owner::Nobody,
                        None => {
                            let id = self.transceiver_for(kind, section.direction, changes)?;
                            self.get(id).expect("just found").mid = Some(mid.clone());
                            Owner::Transceiver(id)
                        }
                    }
                }
            };
            if let Owner::Transceiver(id) = owner {
                if section.rejected {
                    if let Some(transceiver) = self.get(id) {
                        transceiver.stopping = true;
                    }
                } else {
                    self.adopt(section);
                    let transceiver = self.get(id).expect("it is known");
                    // The other side can ask for encodings, as media servers do.
                    if let [Encoding { rid: None, .. }] = transceiver.encodings[..]
                        && transceiver.current_direction.is_none()
                        && !section.receive_rids.is_empty()
                    {
                        let usual = transceiver.encodings[0].clone();
                        let rids = section.receive_rids.iter().take(MOST_ENCODINGS);
                        transceiver.encodings = rids
                            .map(|rid| Encoding {
                                rid: Some(rid.clone()),
                                ..usual.clone()
                            })
                            .collect();
                    }
                }
            }
            slots.push(Slot { mid, owner });
        }
        self.slots = slots;
        Ok(())
    }

    fn transceiver_for(
        &mut self,
        kind: Kind,
        theirs: Direction,
        changes: &mut Changes,
    ) -> Result<TransceiverId, Error> {
        let free = self.transceivers.iter().find(|transceiver| {
            transceiver.kind == kind
                && transceiver.by_track
                && transceiver.mid.is_none()
                && !transceiver.stopping
        });
        if let Some(free) = free.filter(|_| theirs.receives()) {
            return Ok(free.id);
        }
        let made = self.make(kind, Direction::RecvOnly)?;
        made.by_remote = true;
        changes.made.push(Change::TransceiverAdded(made.id));
        Ok(made.id)
    }

    /// Takes over the numbers that the other side has chosen, where ours are not in use yet.
    fn adopt(&mut self, section: &Section) {
        for theirs in &section.codecs {
            let Some(place) = self.codecs.iter().position(|known| theirs.is(&known.codec)) else {
                continue;
            };
            if self.codecs[place].fixed {
                continue;
            }
            let wanted = [Some(theirs.payload), theirs.again];
            let used = |known: &Numbered| {
                wanted.contains(&Some(known.payload))
                    || (known.again.is_some() && wanted.contains(&known.again))
            };
            let others = || {
                self.codecs
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| *index != place)
            };
            if others().any(|(_, known)| known.fixed && used(known)) {
                continue;
            }
            let moved: Vec<_> = others()
                .filter(|(_, known)| used(known))
                .map(|(index, _)| index)
                .collect();
            let known = &mut self.codecs[place];
            known.payload = theirs.payload;
            known.again = theirs.again;
            known.fixed = true;
            for index in moved {
                let all = self
                    .codecs
                    .iter()
                    .flat_map(|known| [Some(known.payload), known.again]);
                let mut numbers = Numbers::new(all.flatten());
                if let Some(payload) = numbers.next(None) {
                    self.codecs[index].payload = payload;
                }
                if self.codecs[index].again.is_some() {
                    self.codecs[index].again = numbers.next(None);
                }
            }
        }
        for (id, uri) in &section.extensions {
            let Some(place) = self
                .extensions
                .iter()
                .position(|(_, known, _)| known == uri)
            else {
                continue;
            };
            let (old, _, fixed) = self.extensions[place];
            let taken = self.extensions.iter().position(|(other, ..)| other == id);
            if fixed || taken.is_some_and(|taken| taken != place && self.extensions[taken].2) {
                continue;
            }
            if let Some(taken) = taken {
                self.extensions[taken].0 = old;
            }
            self.extensions[place].0 = *id;
            self.extensions[place].2 = true;
        }
    }

    /// "Process the addition or removal of a remote track".
    fn set_receiver(
        &mut self,
        id: TransceiverId,
        receives: bool,
        streams: &[String],
        changes: &mut Changes,
    ) {
        let Some(transceiver) = self.get(id) else {
            return;
        };
        let did = transceiver.fired.receives();
        let receives = receives && !transceiver.stopped;
        let streams = if receives {
            streams.to_vec()
        } else {
            Vec::new()
        };
        match (did, receives) {
            (false, true) => {
                changes.added.push(Change::TrackAdded {
                    transceiver: id,
                    streams: streams.clone(),
                });
            }
            (true, false) => changes.removed.push(Change::TrackRemoved(id)),
            (true, true) if streams != transceiver.remote_streams => {
                changes.removed.push(Change::StreamsChanged {
                    transceiver: id,
                    streams: streams.clone(),
                });
            }
            _ => {}
        }
        transceiver.fired = Direction::new(false, receives);
        transceiver.remote_streams = streams;
    }

    fn save(&mut self) {
        if self.saved.is_none() {
            let transceivers = self.transceivers.iter().map(|t| {
                (
                    t.id,
                    t.mid.clone(),
                    t.remote_streams.clone(),
                    t.fired,
                    t.encodings.clone(),
                )
            });
            self.saved = Some(Saved {
                slots: self.slots.clone(),
                transceivers: transceivers.collect(),
                restart: self.restart,
            });
        }
    }

    fn roll_back(&mut self) -> Result<Vec<Change>, Error> {
        if self.state == SignalingState::Stable {
            return Err(invalid_state("there is nothing to take back"));
        }
        let mut changes = Changes::default();
        self.restore(&mut changes);
        self.state = SignalingState::Stable;
        Ok(changes.in_order(Some(SignalingState::Stable)))
    }

    fn restore(&mut self, changes: &mut Changes) {
        let Some(saved) = self.saved.take() else {
            return;
        };
        self.pending_local = None;
        self.pending_remote = None;
        self.last_offer = None;
        self.last_answer = None;
        self.slots = saved.slots;
        self.restart = saved.restart;
        if self.next_credentials.take().is_some() || self.current_local.is_none() {
            // The next description must not have the name of the one that is void.
            self.orders.push(Order::ForgetGathering);
            if self.current_local.is_none() {
                self.credentials = Credentials::new();
                self.has_gathered = false;
            }
        }
        for id in self.transceivers.iter().map(|t| t.id).collect::<Vec<_>>() {
            match saved.transceivers.iter().find(|(old, ..)| *old == id) {
                Some((_, mid, streams, fired, encodings)) => {
                    self.set_receiver(id, fired.receives(), streams, changes);
                    let transceiver = self.get(id).expect("listed above");
                    transceiver.mid.clone_from(mid);
                    transceiver.encodings.clone_from(encodings);
                }
                None => {
                    self.set_receiver(id, false, &[], changes);
                    let transceiver = self.get(id).expect("listed above");
                    transceiver.mid = None;
                    if transceiver.by_remote && !transceiver.by_track {
                        transceiver.stopping = true;
                        transceiver.stopped = true;
                        transceiver.gone = true;
                        changes.removed.push(Change::TransceiverRemoved(id));
                    }
                }
            }
        }
        self.transceivers.retain(|transceiver| !transceiver.gone);
    }

    fn become_stable(&mut self) {
        self.state = SignalingState::Stable;
        self.saved = None;
        self.last_offer = None;
        self.last_answer = None;
        if let Some(credentials) = self.next_credentials.take() {
            self.credentials = credentials;
        }
    }

    fn gather(&mut self, sdp: &Sdp) {
        let is_first = !self.has_gathered;
        let Some((line, first)) = sdp
            .sections
            .iter()
            .enumerate()
            .find(|(_, section)| !section.rejected)
        else {
            return;
        };
        let new = self.next_credentials.as_ref();
        if is_first || new.is_some() {
            self.orders.push(Order::Gather {
                credentials: new.unwrap_or(&self.credentials).clone(),
                mid: first.mid.clone().unwrap_or_default(),
                line: line as u16,
            });
        }
        self.has_gathered = true;
        self.restart = false;
    }

    /// Both sides have described themselves.
    fn agree(&mut self, changes: &mut Changes, is_final: bool) {
        let (Some(local), Some(remote)) = (self.descriptions(true), self.descriptions(false))
        else {
            return;
        };
        let we_answer = local.kind != SdpType::Offer;
        self.controlling
            .get_or_insert(!we_answer || remote.sdp.ice_lite);
        if let Some(first) = remote.sdp.first().filter(|first| !first.rejected)
            && self.client.is_none()
        {
            let ours = local.sdp.first().and_then(|first| first.transport.setup);
            self.client = Some(match first.transport.setup {
                Some(Setup::Active) => false,
                Some(Setup::Passive) => true,
                // An offer lets us choose, and an answer without a role leaves it to us.
                _ => !we_answer || ours == Some(Setup::Active),
            });
        }

        let mut sections = Vec::new();
        let mut data = false;
        let mut text = String::new();
        let mut group = Vec::new();
        let fingerprint = remote.sdp.first().and_then(|first| {
            let known =
                |(hash, _): &&(String, String)| matches!(hash.as_str(), "sha-256" | "sha-1");
            first.transport.fingerprints.iter().find(known).cloned()
        });
        let transport = remote
            .sdp
            .first()
            .map(|first| first.transport.clone())
            .unwrap_or_default();
        let mut transport_text = String::new();
        if let (Some(ufrag), Some(password), Some((hash, bytes))) =
            (&transport.ufrag, &transport.password, &fingerprint)
        {
            let setup = if self.client == Some(true) {
                "passive"
            } else {
                "active"
            };
            _ = write!(
                transport_text,
                "a=ice-ufrag:{ufrag}\r\na=ice-pwd:{password}\r\na=fingerprint:{hash} {bytes}\r\n\
                 a=setup:{setup}\r\n",
            );
        }

        for (index, slot) in self.slots.clone().into_iter().enumerate() {
            let (Some(ours), Some(theirs)) = (
                local.sdp.sections.get(index),
                remote.sdp.sections.get(index),
            ) else {
                continue;
            };
            let same_way =
                theirs.transport.ufrag == transport.ufrag || theirs.transport.ufrag.is_none();
            let rejected = ours.rejected || theirs.rejected || !same_way;
            match slot.owner {
                Owner::Transceiver(id) => {
                    let codecs = if rejected {
                        Vec::new()
                    } else {
                        self.common(ours, theirs)
                    };
                    let dead = rejected || codecs.is_empty();
                    let direction = match we_answer {
                        true => ours.direction,
                        false => theirs.direction.reversed(),
                    };
                    if let Media::Rtp(kind) = theirs.media {
                        let transceiver = self.transceiver(id).expect("slots know their owners");
                        let rids = agreed_rids(transceiver, theirs);
                        write_agreed(
                            &mut text,
                            &slot.mid,
                            kind,
                            (!dead).then_some(direction),
                            &codecs,
                            theirs,
                            &rids,
                            &transport_text,
                        );
                        if !dead {
                            group.push(mid_for_packets(&slot.mid));
                            let has_again = codecs.iter().any(|(_, theirs)| theirs.again.is_some());
                            sections.push(AgreedSection {
                                mid: slot.mid.clone(),
                                kind,
                                direction,
                                ssrc: transceiver.ssrc,
                                again: has_again.then_some(transceiver.again),
                                rids: rids
                                    .into_iter()
                                    .map(|rid| {
                                        let (ssrc, again) = transceiver.sources_of(&rid);
                                        (rid, ssrc, has_again.then_some(again))
                                    })
                                    .collect(),
                            });
                        }
                    }
                    let numbers: Vec<_> = codecs.iter().map(|(known, _)| known.payload).collect();
                    for known in &mut self.codecs {
                        known.fixed |= numbers.contains(&known.payload);
                    }
                    for (_, uri) in &theirs.extensions {
                        let ours = ours.extensions.iter().any(|(_, ours)| ours == uri);
                        let known = self
                            .extensions
                            .iter_mut()
                            .find(|(_, known, _)| known == uri);
                        if let Some((_, _, fixed)) = known.filter(|_| ours && !dead) {
                            *fixed = true;
                        }
                    }
                    if is_final {
                        self.settle(id, dead, direction, ours, theirs, we_answer, changes);
                    }
                }
                Owner::Data if !rejected => {
                    data = true;
                    group.push(mid_for_packets(&slot.mid));
                    let size = theirs.max_message_size.unwrap_or(65_536);
                    _ = write!(
                        text,
                        "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\n\
                         a=mid:{}\r\n{transport_text}a=sctp-port:5000\r\na=max-message-size:{size}\r\n",
                        mid_for_packets(&slot.mid),
                    );
                }
                _ => write_unused(&mut text, &slot.mid, &transport_text),
            }
        }
        if transport_text.is_empty() || group.is_empty() {
            return;
        }
        let lite = if remote.sdp.ice_lite {
            "a=ice-lite\r\n"
        } else {
            ""
        };
        let offer = format!(
            "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE {}\r\n{lite}{text}",
            group.join(" ")
        );
        let credentials = local.sdp.first().map(|first| &first.transport);
        let credentials = match credentials.map(|t| (t.ufrag.clone(), t.password.clone())) {
            Some((Some(ufrag), Some(password))) => Credentials { ufrag, password },
            _ => self.credentials.clone(),
        };
        self.orders.push(Order::Agree(Box::new(Agreed {
            offer,
            local: credentials,
            controlling: self.controlling.unwrap_or(true),
            codecs: self
                .codecs
                .iter()
                .map(|known| {
                    (
                        PayloadCodec {
                            payload: known.payload,
                            codec: known.codec.clone(),
                        },
                        known.again,
                    )
                })
                .collect(),
            extensions: self
                .extensions
                .iter()
                .map(|(id, uri, _)| (*id, *uri))
                .collect(),
            sections,
            data,
        })));
    }

    /// The descriptions that were just set.
    fn descriptions(&self, local: bool) -> Option<Applied> {
        let (pending, current) = match local {
            true => (&self.pending_local, &self.current_local),
            false => (&self.pending_remote, &self.current_remote),
        };
        pending.as_ref().or(current.as_ref()).cloned()
    }

    #[allow(clippy::too_many_arguments)]
    fn settle(
        &mut self,
        id: TransceiverId,
        dead: bool,
        direction: Direction,
        ours: &Section,
        theirs: &Section,
        we_answer: bool,
        changes: &mut Changes,
    ) {
        if dead {
            self.set_receiver(id, false, &[], changes);
            let both = ours.rejected && (theirs.rejected || we_answer);
            let transceiver = self.get(id).expect("slots know their owners");
            transceiver.stopping = true;
            if !transceiver.stopped {
                transceiver.stopped = true;
                changes.removed.push(Change::TransceiverStopped(id));
            }
            transceiver.current_direction = None;
            transceiver.gone |= both || theirs.rejected;
            return;
        }
        if !direction.receives() && we_answer {
            self.set_receiver(id, false, &[], changes);
        }
        let transceiver = self.get(id).expect("slots know their owners");
        transceiver.current_direction = Some(direction);
        transceiver.has_sent |= direction.sends();
        if direction.sends() && transceiver.encodings.len() > 1 {
            if theirs.receive_rids.is_empty() {
                transceiver.encodings.truncate(1);
            } else {
                let wanted = |encoding: &Encoding| {
                    encoding
                        .rid
                        .as_ref()
                        .is_some_and(|rid| theirs.receive_rids.contains(rid))
                };
                transceiver.encodings.retain(wanted);
                if transceiver.encodings.is_empty() {
                    transceiver.encodings.push(Encoding::default());
                }
            }
        }
    }

    /// Whether another negotiation is due ("check if negotiation is needed").
    pub fn needs_negotiation(&self) -> bool {
        if self.state == SignalingState::Closed {
            return false;
        }
        if self.restart && self.has_gathered {
            return true;
        }
        let local = self.current_local.as_ref();
        let remote = self.current_remote.as_ref();
        if self.wants_data && !self.slots.iter().any(|slot| slot.owner == Owner::Data) {
            return true;
        }
        self.transceivers.iter().any(|transceiver| {
            if transceiver.stopping {
                // Both sides still have to hear of it.
                return !transceiver.stopped && transceiver.mid.is_some();
            }
            let index = self
                .slots
                .iter()
                .position(|s| s.owner == Owner::Transceiver(transceiver.id));
            let section = |of: Option<&Applied>| {
                let mid = transceiver.mid.as_deref()?;
                let section = of?.sdp.sections.get(index?)?;
                (section.mid.as_deref() == Some(mid)).then(|| section.clone())
            };
            let (Some(ours), Some(theirs)) = (section(local), section(remote)) else {
                return true;
            };
            if transceiver.direction.sends() {
                let mut before = ours.streams.clone();
                let mut now = transceiver.streams.clone();
                before.sort();
                now.sort();
                if before != now {
                    return true;
                }
            }
            if local.is_some_and(|local| local.kind == SdpType::Offer) {
                transceiver.direction != ours.direction
                    && transceiver.direction != theirs.direction.reversed()
            } else {
                ours.direction != transceiver.direction.and(theirs.direction.reversed())
            }
        })
    }

    pub(crate) fn add_candidate(&mut self, candidate: Option<&IceCandidate>) -> Result<(), Error> {
        if self.state == SignalingState::Closed {
            return Err(invalid_state("the connection is closed"));
        }
        let Some(remote) = self
            .pending_remote
            .as_mut()
            .or(self.current_remote.as_mut())
        else {
            return Err(invalid_state("the other side has not described itself yet"));
        };
        let failed = |message: &str| Error::new(ErrorKind::Operation, message);
        let line = candidate.map_or("", |candidate| candidate.candidate.trim());
        let line = line.strip_prefix("a=").unwrap_or(line);
        let of = candidate.and_then(|candidate| match (&candidate.mid, candidate.line) {
            (Some(mid), _) => Some(
                remote
                    .sdp
                    .sections
                    .iter()
                    .position(|s| s.mid.as_deref() == Some(mid)),
            ),
            (None, Some(line)) => {
                Some(Some(usize::from(line)).filter(|line| *line < remote.sdp.sections.len()))
            }
            (None, None) => None,
        });
        let section = match of {
            Some(None) => return Err(failed("there is no such section")),
            Some(Some(index)) => Some(&remote.sdp.sections[index]),
            None if !line.is_empty() => {
                return Err(Error::new(
                    ErrorKind::Type,
                    "the candidate names no section",
                ));
            }
            None => None,
        };
        let ufrag = candidate.and_then(|candidate| candidate.username_fragment.clone());
        if let (Some(ufrag), Some(section)) = (&ufrag, section) {
            // One from before an ICE restart is not an error for Chrome if the last one knew it.
            let theirs = section.transport.ufrag.as_ref();
            let first = remote
                .sdp
                .first()
                .and_then(|first| first.transport.ufrag.as_ref());
            if theirs != Some(ufrag) && first != Some(ufrag) {
                return Err(failed("the candidate belongs to another description"));
            }
        }
        if !line.is_empty() {
            if crate::candidate::Candidate::parse(line).is_none() {
                return Err(failed("the candidate is not understood"));
            }
            let mid = section.and_then(|section| section.mid.clone());
            if remote.text.len() < 1 << 20 {
                remote.text =
                    crate::sdp::with_candidates(&remote.text, &[(mid, line.to_owned())], false);
            }
        }
        let ufrag = ufrag.or_else(|| {
            remote
                .sdp
                .first()
                .and_then(|first| first.transport.ufrag.clone())
        });
        let lines = if line.is_empty() {
            Vec::new()
        } else {
            vec![line.to_owned()]
        };
        self.orders.push(Order::RemoteCandidates { ufrag, lines });
        Ok(())
    }

    // What descriptions are made of.

    /// Our codecs for a transceiver, in the order in which it wants them.
    fn offered(&self, transceiver: &Transceiver, direction: Direction) -> Vec<&Numbered> {
        let usable = |known: &&Numbered| {
            let Codec {
                encodes, decodes, ..
            } = known.codec;
            known.codec.kind() == transceiver.kind
                && match (direction.sends(), direction.receives()) {
                    (true, true) => encodes && decodes,
                    (true, false) => encodes,
                    (false, true) => decodes,
                    (false, false) => true,
                }
        };
        let all: Vec<_> = self.codecs.iter().filter(usable).collect();
        let wanted = transceiver.preferences.iter();
        let chosen: Vec<_> = wanted
            .filter_map(|codec| all.iter().find(|known| known.codec == *codec).copied())
            .collect();
        if chosen.is_empty() { all } else { chosen }
    }

    /// What both have, in the order of the other side.
    fn common<'a>(
        &'a self,
        ours: &Section,
        theirs: &'a Section,
    ) -> Vec<(&'a Numbered, &'a OfferedCodec)> {
        let codecs = theirs.codecs.iter().filter_map(|theirs| {
            let known = self.codecs.iter().find(|known| theirs.is(&known.codec))?;
            ours.codecs
                .iter()
                .any(|ours| ours.is(&known.codec))
                .then_some((known, theirs))
        });
        let codecs: Vec<_> = codecs.collect();
        let only_tones = codecs
            .iter()
            .all(|(known, _)| known.codec.name == CodecName::TelephoneEvent);
        if only_tones { Vec::new() } else { codecs }
    }

    fn extensions_for(&self, kind: Kind) -> Vec<(u8, &'static str)> {
        let fits = |uri: &str| {
            EXTENSIONS.iter().any(|(known, audio, video)| {
                *known == uri && if kind == Kind::Audio { *audio } else { *video }
            })
        };
        let known = self.extensions.iter().filter(|(_, uri, _)| fits(uri));
        let mut extensions: Vec<_> = known.map(|(id, uri, _)| (*id, *uri)).collect();
        extensions.sort_unstable();
        extensions
    }

    fn head(&self, group: &[Arc<str>]) -> String {
        let mut text = format!(
            "v=0\r\no=- {} {} IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n",
            self.id,
            self.version + 1
        );
        if !group.is_empty() {
            _ = write!(text, "a=group:BUNDLE {}\r\n", group.join(" "));
        }
        text + "a=extmap-allow-mixed\r\na=msid-semantic: WMS *\r\n"
    }

    fn write_transport(&self, text: &mut String, setup: &str, credentials: &Credentials) {
        _ = write!(
            text,
            "a=ice-ufrag:{}\r\na=ice-pwd:{}\r\na=ice-options:trickle\r\n\
             a=fingerprint:sha-256 {}\r\na=setup:{setup}\r\n",
            credentials.ufrag, credentials.password, self.fingerprint
        );
    }

    fn write_data(
        &self,
        text: &mut String,
        slot: &Slot,
        offer: Option<&Section>,
        setup: &str,
        credentials: &Credentials,
    ) {
        let (protocol, format) = match offer {
            Some(offer) => (
                offer.protocol.as_str(),
                offer.formats.first().map_or("", String::as_str),
            ),
            None => ("UDP/DTLS/SCTP", "webrtc-datachannel"),
        };
        _ = write!(
            text,
            "m=application 9 {protocol} {format}\r\nc=IN IP4 0.0.0.0\r\n"
        );
        self.write_transport(text, setup, credentials);
        _ = write!(
            text,
            "a=mid:{}\r\na=sctp-port:5000\r\na=max-message-size:{LARGEST_MESSAGE}\r\n",
            slot.mid
        );
    }

    fn write_media(
        &self,
        text: &mut String,
        section: Written,
        setup: &str,
        credentials: &Credentials,
    ) {
        let Written {
            slot,
            transceiver,
            direction,
            codecs,
            extensions,
            rids,
        } = section;
        let kind = transceiver.kind.as_str();
        // An answer uses the numbers of the offer.
        let numbers = |(known, theirs): &(&Numbered, Option<&OfferedCodec>)| match theirs {
            Some(theirs) => (theirs.payload, known.again.and(theirs.again)),
            None => (known.payload, known.again),
        };
        _ = write!(text, "m={kind} 9 UDP/TLS/RTP/SAVPF");
        for (payload, again) in codecs.iter().map(numbers) {
            _ = write!(text, " {payload}");
            if let Some(again) = again {
                _ = write!(text, " {again}");
            }
        }
        text.push_str("\r\nc=IN IP4 0.0.0.0\r\na=rtcp:9 IN IP4 0.0.0.0\r\n");
        self.write_transport(text, setup, credentials);
        _ = write!(text, "a=mid:{}\r\n", slot.mid);
        for (id, uri) in extensions {
            _ = write!(text, "a=extmap:{id} {uri}\r\n");
        }
        _ = write!(text, "a={}\r\n", direction.as_str());
        let sends = direction.sends();
        let name = &transceiver.sender_name;
        if sends {
            if transceiver.streams.is_empty() {
                _ = write!(text, "a=msid:- {name}\r\n");
            }
            for stream in &transceiver.streams {
                _ = write!(text, "a=msid:{stream} {name}\r\n");
            }
        }
        text.push_str("a=rtcp-mux\r\na=rtcp-rsize\r\n");
        for entry in &codecs {
            let (Numbered { codec, .. }, theirs) = entry;
            let (payload, again) = numbers(entry);
            _ = write!(
                text,
                "a=rtpmap:{payload} {}/{}",
                codec.name.as_str(),
                codec.clock_rate
            );
            if let Some(channels) = codec.channels.filter(|channels| *channels > 1) {
                _ = write!(text, "/{channels}");
            }
            text.push_str("\r\n");
            let feedback: &[&str] = match (transceiver.kind, codec.name) {
                (_, CodecName::TelephoneEvent) => &[],
                (Kind::Audio, _) => &["transport-cc"],
                (Kind::Video, _) => &["goog-remb", "transport-cc", "ccm fir", "nack", "nack pli"],
            };
            let is_wanted = |feedback: &&&str| {
                theirs.is_none_or(|theirs| theirs.feedback.iter().any(|other| other == **feedback))
            };
            for feedback in feedback.iter().filter(is_wanted) {
                _ = write!(text, "a=rtcp-fb:{payload} {feedback}\r\n");
            }
            if !codec.parameters.is_empty() {
                _ = write!(text, "a=fmtp:{payload} {}\r\n", codec.parameters);
            }
            if let Some(again) = again {
                _ = write!(
                    text,
                    "a=rtpmap:{again} rtx/{}\r\na=fmtp:{again} apt={payload}\r\n",
                    codec.clock_rate
                );
            }
        }
        if !sends {
            return;
        }
        if !rids.is_empty() {
            for rid in &rids {
                _ = write!(text, "a=rid:{rid} send\r\n");
            }
            _ = write!(text, "a=simulcast:send {}\r\n", rids.join(";"));
        }
        // With simulcast the names would be enough, and Chromium leaves it at that. But Google Meet
        // takes a section without sources for one that has no camera.
        let sources = match rids.is_empty() {
            true => vec![(transceiver.ssrc, transceiver.again)],
            false => rids.iter().map(|rid| transceiver.sources_of(rid)).collect(),
        };
        let has_again = codecs.iter().map(numbers).any(|(_, again)| again.is_some());
        if has_again {
            for (ssrc, again) in &sources {
                _ = write!(text, "a=ssrc-group:FID {ssrc} {again}\r\n");
            }
        }
        let stream = transceiver.streams.first().map_or("-", String::as_str);
        for ssrc in sources
            .iter()
            .flat_map(|(ssrc, again)| [Some(ssrc), has_again.then_some(again)])
            .flatten()
        {
            _ = write!(text, "a=ssrc:{ssrc} cname:{}\r\n", self.id);
            // Old software looks for it here.
            _ = write!(text, "a=ssrc:{ssrc} msid:{stream} {name}\r\n");
        }
    }
}

struct Written<'a> {
    slot: &'a Slot,
    transceiver: &'a Transceiver,
    direction: Direction,
    /// Ours, and the one from the offer in an answer.
    codecs: Vec<(&'a Numbered, Option<&'a OfferedCodec>)>,
    extensions: Vec<(u8, &'static str)>,
    rids: Vec<Arc<str>>,
}

impl Transceiver {
    /// The source of a simulcast encoding, and the one that repeats its lost packets.
    fn sources_of(&self, rid: &str) -> (u32, u32) {
        let index = self.encodings.iter().position(|other| other.rid.as_deref() == Some(rid));
        let more = index.and_then(|index| index.checked_sub(1)).and_then(|index| self.more.get(index));
        more.copied().unwrap_or((self.ssrc, self.again))
    }

    fn offered_rids(&self) -> Vec<Arc<str>> {
        if self.encodings.len() < 2 {
            return Vec::new();
        }
        self.encodings
            .iter()
            .filter_map(|encoding| encoding.rid.as_deref().map(Arc::from))
            .collect()
    }

    pub fn has_track(&self) -> bool {
        self.track.is_some()
    }
}

/// The encodings that the other side takes, in our order.
fn agreed_rids(transceiver: &Transceiver, theirs: &Section) -> Vec<Arc<str>> {
    let rids = transceiver
        .encodings
        .iter()
        .filter_map(|encoding| encoding.rid.as_ref());
    rids.filter(|rid| theirs.receive_rids.contains(rid))
        .map(|rid| rid.as_str().into())
        .collect()
}

/// `str0m` changes characters that it does not expect, and cuts what is too long. Packets of such
/// a section are told apart by their source instead.
pub fn mid_for_packets(mid: &str) -> String {
    let letter = |c: char| if c.is_ascii_alphanumeric() { c } else { '_' };
    mid.chars().take(LONGEST_MID).map(letter).collect()
}

fn write_rejected(text: &mut String, mid: &str, like: Option<&Section>) {
    let usual = ("audio", "UDP/TLS/RTP/SAVPF", vec!["0".to_owned()]);
    let (name, protocol, formats) = like.map_or(usual, |section| {
        (
            section.name.as_str(),
            section.protocol.as_str(),
            section.formats.clone(),
        )
    });
    let formats = if formats.is_empty() {
        "0".to_owned()
    } else {
        formats.join(" ")
    };
    _ = write!(
        text,
        "m={name} 0 {protocol} {formats}\r\nc=IN IP4 0.0.0.0\r\na=mid:{mid}\r\na=inactive\r\n"
    );
    // Without this the numbers would mean nothing.
    for codec in like.iter().flat_map(|section| &section.codecs) {
        _ = write!(
            text,
            "a=rtpmap:{} {}/{}\r\n",
            codec.payload,
            codec.name.as_str(),
            codec.clock_rate
        );
    }
}

/// A section that `str0m` has to count but not to use.
fn write_unused(text: &mut String, mid: &str, transport: &str) {
    _ = write!(
        text,
        "m=audio 0 UDP/TLS/RTP/SAVPF 0\r\nc=IN IP4 0.0.0.0\r\na=mid:{}\r\n{transport}\
         a=inactive\r\na=rtcp-mux\r\na=rtpmap:0 PCMU/8000\r\n",
        mid_for_packets(mid)
    );
}

/// One section as the other side would offer it to `str0m`. `direction` is ours; without one the
/// section has ended.
#[allow(clippy::too_many_arguments)]
fn write_agreed(
    text: &mut String,
    mid: &str,
    kind: Kind,
    direction: Option<Direction>,
    codecs: &[(&Numbered, &OfferedCodec)],
    theirs: &Section,
    rids: &[Arc<str>],
    transport: &str,
) {
    let Some(direction) = direction else {
        let (payload, codec) = match kind {
            Kind::Audio => (0, "PCMU/8000"),
            Kind::Video => (127, "VP8/90000"),
        };
        _ = write!(
            text,
            "m={} 0 UDP/TLS/RTP/SAVPF {payload}\r\nc=IN IP4 0.0.0.0\r\na=mid:{}\r\n{transport}\
             a=inactive\r\na=rtcp-mux\r\na=rtpmap:{payload} {codec}\r\n",
            kind.as_str(),
            mid_for_packets(mid)
        );
        return;
    };
    _ = write!(text, "m={} 9 UDP/TLS/RTP/SAVPF", kind.as_str());
    for (_, codec) in codecs {
        _ = write!(text, " {}", codec.payload);
        if let Some(again) = codec.again {
            _ = write!(text, " {again}");
        }
    }
    _ = write!(
        text,
        "\r\nc=IN IP4 0.0.0.0\r\na=mid:{}\r\n{transport}a={}\r\na=rtcp-mux\r\n",
        mid_for_packets(mid),
        direction.reversed().as_str()
    );
    for (id, uri) in &theirs.extensions {
        _ = write!(text, "a=extmap:{id} {uri}\r\n");
    }
    for (known, codec) in codecs {
        let OfferedCodec {
            payload,
            clock_rate,
            ..
        } = codec;
        _ = write!(
            text,
            "a=rtpmap:{payload} {}/{clock_rate}",
            codec.name.as_str()
        );
        if let Some(channels) = codec.channels.filter(|channels| *channels > 1) {
            _ = write!(text, "/{channels}");
        }
        text.push_str("\r\n");
        for feedback in ["goog-remb", "transport-cc", "ccm fir", "nack", "nack pli"] {
            if codec.feedback.iter().any(|other| other == feedback) {
                _ = write!(text, "a=rtcp-fb:{payload} {feedback}\r\n");
            }
        }
        // Ours, which we know to be in order.
        if !known.codec.parameters.is_empty() {
            _ = write!(text, "a=fmtp:{payload} {}\r\n", known.codec.parameters);
        }
        if let Some(again) = codec.again {
            _ = write!(
                text,
                "a=rtpmap:{again} rtx/{clock_rate}\r\na=fmtp:{again} apt={payload}\r\n"
            );
        }
    }
    for rid in rids {
        _ = write!(text, "a=rid:{rid} recv\r\n");
    }
    if !rids.is_empty() {
        _ = write!(text, "a=simulcast:recv {}\r\n", rids.join(";"));
        // `str0m` takes the sources for another kind of simulcast then.
        return;
    }
    for source in theirs
        .sources
        .iter()
        .take(8)
        .filter(|_| direction.receives())
    {
        if let Some(again) = source.again {
            _ = write!(
                text,
                "a=ssrc-group:FID {} {again}\r\na=ssrc:{again} cname:x\r\n",
                source.ssrc
            );
        }
        _ = write!(text, "a=ssrc:{} cname:x\r\n", source.ssrc);
    }
}

/// A random name in the form of a UUID.
pub fn name() -> String {
    let mut bytes = random::<16>();
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let mut name = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            name.push('-');
        }
        _ = write!(name, "{byte:02x}");
    }
    name
}

/// Whether it can stand in `a=msid` as it is.
fn is_token(text: &str) -> bool {
    (1..=64).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_graphic())
}

fn clean(streams: &[String]) -> Vec<String> {
    let mut clean: Vec<String> = Vec::new();
    for stream in streams.iter().take(16) {
        if is_token(stream) && !clean.contains(stream) {
            clean.push(stream.clone());
        }
    }
    clean
}
