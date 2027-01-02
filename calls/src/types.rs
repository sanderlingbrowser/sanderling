//! What the DOM and the calls thread tell each other.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// The errors of the specification. The DOM makes a `DOMException` or a `TypeError` of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    InvalidState,
    InvalidAccess,
    InvalidModification,
    NotSupported,
    Operation,
    /// `SyntaxError`, for addresses of servers.
    Syntax,
    /// `OperationError` as an `RTCError` with `errorDetail` "sdp-syntax-error".
    SdpSyntax {
        line: usize,
    },
    Type,
    Range,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    pub(crate) fn new(kind: ErrorKind, message: impl Into<String>) -> Error {
        Error {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Audio,
    Video,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Audio => "audio",
            Kind::Video => "video",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    SendRecv,
    SendOnly,
    RecvOnly,
    Inactive,
}

impl Direction {
    pub(crate) fn new(sends: bool, receives: bool) -> Direction {
        match (sends, receives) {
            (true, true) => Direction::SendRecv,
            (true, false) => Direction::SendOnly,
            (false, true) => Direction::RecvOnly,
            (false, false) => Direction::Inactive,
        }
    }

    pub fn sends(self) -> bool {
        matches!(self, Direction::SendRecv | Direction::SendOnly)
    }

    pub fn receives(self) -> bool {
        matches!(self, Direction::SendRecv | Direction::RecvOnly)
    }

    /// The same as the other side sees it.
    pub(crate) fn reversed(self) -> Direction {
        Direction::new(self.receives(), self.sends())
    }

    pub(crate) fn and(self, other: Direction) -> Direction {
        Direction::new(
            self.sends() && other.sends(),
            self.receives() && other.receives(),
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Direction::SendRecv => "sendrecv",
            Direction::SendOnly => "sendonly",
            Direction::RecvOnly => "recvonly",
            Direction::Inactive => "inactive",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CodecName {
    Opus,
    Pcmu,
    Pcma,
    TelephoneEvent,
    Vp8,
    Vp9,
    H264,
    Av1,
}

/// One entry of `getCapabilities()`, of an offer, or of what was agreed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Codec {
    pub name: CodecName,
    /// 48000 for Opus and 90000 for video.
    pub clock_rate: u32,
    /// Only for sound.
    pub channels: Option<u8>,
    /// As in SDP, without the payload type: "minptime=10;useinbandfec=1".
    pub parameters: String,
    /// Whether this browser can encode it.
    pub encodes: bool,
    pub decodes: bool,
}

impl Codec {
    pub fn kind(&self) -> Kind {
        self.name.kind()
    }

    /// "video/VP8"
    pub fn mime_type(&self) -> String {
        format!("{}/{}", self.kind().as_str(), self.name.as_str())
    }
}

/// A codec with the number that packets carry for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadCodec {
    pub payload: u8,
    pub codec: Codec,
}

/// A name of a server for ICE as `RTCIceServer` has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub credential: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    pub servers: Vec<IceServer>,
    /// `iceTransportPolicy` "relay".
    pub only_relays: bool,
    /// What to offer, the best first. See [`crate::usual_codecs`].
    pub codecs: Vec<Codec>,
    /// Made anew if there is none.
    pub certificate: Option<crate::Certificate>,
}

/// Stands for an `RTCRtpTransceiver` with its sender and its receiver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TransceiverId(pub u32);

/// Stands for an `RTCDataChannel`. The page's own have even numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChannelId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdpType {
    Offer,
    Pranswer,
    Answer,
    Rollback,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    pub kind: SdpType,
    pub sdp: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalingState {
    Stable,
    HaveLocalOffer,
    HaveRemoteOffer,
    HaveLocalPranswer,
    HaveRemotePranswer,
    Closed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OfferOptions {
    pub ice_restart: bool,
    /// `offerToReceiveAudio` and `offerToReceiveVideo`, which old sites still use.
    pub receive_audio: Option<bool>,
    pub receive_video: Option<bool>,
}

/// One of `sendEncodings`. Only `rid` is sent to the other side; the rest is for the encoder.
#[derive(Clone, Debug, PartialEq)]
pub struct Encoding {
    pub rid: Option<String>,
    pub active: bool,
    pub max_bitrate: Option<u32>,
    pub max_framerate: Option<f64>,
    pub scale_down_by: Option<f64>,
}

impl Default for Encoding {
    fn default() -> Encoding {
        Encoding {
            rid: None,
            active: true,
            max_bitrate: None,
            max_framerate: None,
            scale_down_by: None,
        }
    }
}

/// What setting a description changed, in the order in which the DOM has to act on it. All of it
/// is already in effect in the [`crate::Peer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The other side wants to send something that needed a new transceiver. It is before the
    /// `TrackAdded` for the same one.
    TransceiverAdded(TransceiverId),
    /// By a rollback. The object is of no use any more: `stopped`, and not in `getTransceivers()`.
    TransceiverRemoved(TransceiverId),
    /// `direction` and `currentDirection` are "stopped" now, and the receiver's track ends.
    TransceiverStopped(TransceiverId),
    /// Fire `track`, after adding the receiver's track to the streams with these names.
    TrackAdded {
        transceiver: TransceiverId,
        streams: Vec<String>,
    },
    /// The streams of a track that was there before are now these.
    StreamsChanged {
        transceiver: TransceiverId,
        streams: Vec<String>,
    },
    /// Mute the receiver's track and take it out of all its streams.
    TrackRemoved(TransceiverId),
    /// Fire `signalingstatechange`.
    SignalingState(SignalingState),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IceCandidate {
    /// "candidate:..." or empty for the end of candidates.
    pub candidate: String,
    pub mid: Option<String>,
    pub line: Option<u16>,
    pub username_fragment: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GatheringState {
    New,
    Gathering,
    Complete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IceState {
    New,
    Checking,
    Connected,
    Completed,
    Disconnected,
    Failed,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    New,
    Connecting,
    Connected,
    Disconnected,
    Failed,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DtlsState {
    New,
    Connecting,
    Connected,
    Closed,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reliability {
    #[default]
    Reliable,
    MaxRetransmits(u16),
    /// In milliseconds.
    MaxPacketLifeTime(u16),
}

/// What `createDataChannel()` takes, or what the other side chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelOptions {
    pub label: String,
    pub protocol: String,
    pub ordered: bool,
    pub reliability: Reliability,
    /// `negotiated` with its `id`: the other side opens the same one without being told.
    pub negotiated: Option<u16>,
}

impl Default for ChannelOptions {
    fn default() -> ChannelOptions {
        ChannelOptions {
            label: String::new(),
            protocol: String::new(),
            ordered: true,
            reliability: Reliability::Reliable,
            negotiated: None,
        }
    }
}

/// A whole picture or packet of sound, encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoded {
    pub mid: Arc<str>,
    /// Which of the simulcast encodings it is.
    pub rid: Option<Arc<str>>,
    pub codec: CodecName,
    /// One of [`crate::Sending::codecs`] when sending.
    pub payload: u8,
    /// In units of the codec's clock rate. It counts on beyond 32 bits, and its start is free,
    /// but it must go on evenly also if another track takes the place of the first.
    pub time: u64,
    /// When sending, only for the caller's own use.
    pub key_frame: bool,
    /// False if something before it is missing. For video, a key frame has been asked for then.
    /// Ignored when sending.
    pub contiguous: bool,
    /// When it was made, by the clock of the other side, whatever that shows. It is the same clock
    /// for sound and pictures, so they can be kept together. Unknown at first, and when sending.
    pub captured: Option<Duration>,
    /// In -dBov: 0 is the loudest, -127 is silence.
    pub audio_level: Option<i8>,
    /// How far the picture has to be turned clockwise to stand upright.
    pub rotation: u16,
    pub data: Arc<[u8]>,
}

/// What happens on the calls thread. They come through the function given to [`crate::Calls::peer`].
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Fire `icecandidate`. It is already in the local description. `None` ends it all, and is
    /// followed by `GatheringState::Complete`.
    IceCandidate(Option<IceCandidate>),
    /// Fire `icecandidateerror`.
    IceCandidateError {
        url: String,
        code: u16,
        text: String,
    },
    Gathering(GatheringState),
    Ice(IceState),
    /// `Stats::pair` is another one than before.
    Pair,
    Dtls(DtlsState),
    Connection(ConnectionState),
    /// Something to decode. The first one of a transceiver unmutes its track.
    Media(Encoded),
    /// The other side needs a key frame to go on.
    KeyFrameWanted {
        mid: Arc<str>,
        rid: Option<Arc<str>>,
    },
    /// How much the network takes now, in bits per second, for all encoders together.
    Bitrate(u64),
    /// The page's own channel is open and has got its `id`, or the other side made one: then
    /// `options` say how, and the DOM fires `datachannel` and then `open`.
    ChannelOpen {
        channel: ChannelId,
        id: u16,
        options: Option<ChannelOptions>,
    },
    ChannelMessage {
        channel: ChannelId,
        binary: bool,
        data: Vec<u8>,
    },
    /// That many bytes went out: take them from `bufferedAmount`.
    ChannelSent {
        channel: ChannelId,
        bytes: usize,
    },
    /// `error` says why if it was not one of the two sides that closed it.
    ChannelClosed {
        channel: ChannelId,
        error: Option<String>,
    },
    /// The tone was handed to the network. The next one can follow after `duration`.
    ToneSent {
        mid: Arc<str>,
    },
    /// Nothing more comes.
    Closed,
}

/// For `getStats()`. Bytes and packets are counted since the start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub packets_sent: u64,
    pub packets_received: u64,
    pub available_outgoing_bitrate: Option<u64>,
    pub pair: Option<PairStats>,
    pub local_candidates: Vec<CandidateStats>,
    pub remote_candidates: Vec<CandidateStats>,
    pub incoming: Vec<StreamStats>,
    pub outgoing: Vec<StreamStats>,
    pub channels_opened: u32,
    pub channels_closed: u32,
    pub channels: Vec<ChannelStats>,
    /// The certificate that the other side showed is known by this, once connected.
    pub remote_fingerprint: Option<String>,
    pub dtls_client: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PairStats {
    /// Places in `local_candidates` and `remote_candidates`.
    pub local: Option<usize>,
    pub remote: Option<usize>,
    pub round_trip: Option<Duration>,
    pub total_round_trip: Duration,
    pub responses_received: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateStats {
    /// "host", "srflx", "prflx" or "relay"
    pub kind: &'static str,
    /// Missing if the page must not know it.
    pub address: Option<String>,
    pub port: u16,
    /// Between this computer and a relay it can be "tcp" or "tls".
    pub relay_protocol: Option<&'static str>,
    pub url: Option<String>,
    pub priority: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreamStats {
    pub mid: Arc<str>,
    pub rid: Option<Arc<str>>,
    pub ssrc: Option<u32>,
    pub bytes: u64,
    pub packets: u64,
    /// Whole pictures or packets of sound.
    pub frames: u64,
    pub key_frames: u64,
    pub nacks: u64,
    pub plis: u64,
    pub firs: u64,
    /// Between 0 and 1, of the last report.
    pub loss: Option<f32>,
    pub packets_lost: Option<u64>,
    /// In units of the codec's clock rate.
    pub jitter: Option<u32>,
    pub round_trip: Option<Duration>,
    pub payload: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelStats {
    pub channel: ChannelId,
    pub id: Option<u16>,
    pub messages_sent: u64,
    pub messages_received: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
}
