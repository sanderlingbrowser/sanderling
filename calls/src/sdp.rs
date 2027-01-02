//! Reads session descriptions. It understands what browsers and media servers write, keeps what it
//! does not know out of the way, and takes nothing for granted: a description comes from a page.

use crate::codec::{self, EXTENSIONS};
use crate::types::{Codec, CodecName, Direction, Error, ErrorKind, Kind};

/// Large meetings have some hundred sections of a few kilobytes.
const MOST_BYTES: usize = 4 << 20;
const MOST_SECTIONS: usize = 1024;
/// Of codecs, sources and the like in one section.
const MOST_ENTRIES: usize = 256;
/// `str0m` has room for this many characters.
pub const LONGEST_MID: usize = 16;
pub const LONGEST_RID: usize = 8;

#[derive(Clone, Debug, Default)]
pub struct Sdp {
    pub sections: Vec<Section>,
    /// The `mid`s of the first "BUNDLE" group.
    pub bundle: Option<Vec<String>>,
    pub ice_lite: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Media {
    Rtp(Kind),
    Data,
    #[default]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setup {
    ActPass,
    Active,
    Passive,
}

/// What a section says about the way to the other side.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Transport {
    pub ufrag: Option<String>,
    pub password: Option<String>,
    /// The hash function and the value, in small letters.
    pub fingerprints: Vec<(String, String)>,
    pub setup: Option<Setup>,
}

#[derive(Clone, Debug)]
pub struct Section {
    /// "audio", "video", "application" or something else.
    pub name: String,
    pub media: Media,
    /// The port is zero, and it is not in a group that has a port elsewhere.
    pub rejected: bool,
    pub protocol: String,
    pub formats: Vec<String>,
    pub mid: Option<String>,
    pub direction: Direction,
    pub codecs: Vec<OfferedCodec>,
    pub extensions: Vec<(u8, String)>,
    /// The streams that the track belongs to.
    pub streams: Vec<String>,
    pub sources: Vec<Source>,
    /// In the order of the encodings, only those that are not switched off for good.
    pub send_rids: Vec<String>,
    pub receive_rids: Vec<String>,
    pub transport: Transport,
    pub candidates: Vec<String>,
    pub end_of_candidates: bool,
    pub rtcp_mux: bool,
    pub max_message_size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferedCodec {
    pub payload: u8,
    pub name: CodecName,
    pub clock_rate: u32,
    pub channels: Option<u8>,
    pub parameters: String,
    /// The number for packets that are sent again.
    pub again: Option<u8>,
    pub feedback: Vec<String>,
}

impl OfferedCodec {
    pub fn is(&self, codec: &Codec) -> bool {
        codec::same(
            codec,
            self.name,
            self.clock_rate,
            self.channels,
            &self.parameters,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub ssrc: u32,
    pub again: Option<u32>,
    pub stream: Option<String>,
}

impl Default for Section {
    fn default() -> Section {
        Section {
            name: String::new(),
            media: Media::Other,
            rejected: false,
            protocol: String::new(),
            formats: Vec::new(),
            mid: None,
            direction: Direction::SendRecv,
            codecs: Vec::new(),
            extensions: Vec::new(),
            streams: Vec::new(),
            sources: Vec::new(),
            send_rids: Vec::new(),
            receive_rids: Vec::new(),
            transport: Transport::default(),
            candidates: Vec::new(),
            end_of_candidates: false,
            rtcp_mux: false,
            max_message_size: None,
        }
    }
}

/// What has to be put together after a section has been read.
#[derive(Default)]
struct Pieces {
    maps: Vec<(u8, String, u32, Option<u8>)>,
    parameters: Vec<(u8, String)>,
    feedback: Vec<(Option<u8>, String)>,
    pairs: Vec<(u32, u32)>,
    rids: Vec<(String, bool)>,
    simulcast: Option<(Vec<String>, Vec<String>)>,
}

impl Sdp {
    pub fn parse(text: &str) -> Result<Sdp, Error> {
        let mut line = 0;
        let fail = |line, message: &str| Error::new(ErrorKind::SdpSyntax { line }, message);
        if text.len() > MOST_BYTES {
            return Err(fail(0, "the description is too long"));
        }
        let mut sdp = Sdp::default();
        let mut whole = Transport::default();
        let mut open: Option<(Section, Pieces, bool)> = None;
        let mut ended = false;
        for text in text.lines() {
            line += 1;
            let text = text.trim_end_matches('\r');
            if text.is_empty() {
                continue;
            }
            let (kind, value) = match text.as_bytes() {
                [kind @ b'a'..=b'z', b'=', ..] => (*kind, &text[2..]),
                _ => return Err(fail(line, "a line is not of the form a=b")),
            };
            if line == 1 && text != "v=0" {
                return Err(fail(line, "it does not start with v=0"));
            }
            match kind {
                b'm' => {
                    if let Some((section, pieces, zero)) = open.take() {
                        sdp.sections.push(finish(section, pieces, zero, line)?);
                    }
                    if sdp.sections.len() >= MOST_SECTIONS {
                        return Err(fail(line, "there are too many media sections"));
                    }
                    let (section, zero) =
                        media_line(value).ok_or_else(|| fail(line, "the media line is wrong"))?;
                    open = Some((section, Pieces::default(), zero));
                }
                b'a' => {
                    let (name, value) = value.split_once(':').unwrap_or((value, ""));
                    let read = match &mut open {
                        None => session_attribute(&mut sdp, &mut whole, &mut ended, name, value),
                        Some((section, pieces, _)) => attribute(section, pieces, name, value),
                    };
                    read.map_err(|message| fail(line, &format!("a={name}: {message}")))?;
                }
                _ => {}
            }
        }
        if line == 0 {
            return Err(fail(1, "the description is empty"));
        }
        if let Some((section, pieces, zero)) = open.take() {
            sdp.sections.push(finish(section, pieces, zero, line)?);
        }

        for section in &mut sdp.sections {
            let transport = &mut section.transport;
            // A name and a password only make sense together.
            if transport.ufrag.is_none() || transport.password.is_none() {
                transport.ufrag = transport.ufrag.take().or_else(|| whole.ufrag.clone());
                transport.password = transport.password.take().or_else(|| whole.password.clone());
            }
            if transport.fingerprints.is_empty() {
                transport.fingerprints.clone_from(&whole.fingerprints);
            }
            transport.setup = transport.setup.or(whole.setup);
            section.end_of_candidates |= ended;
            // With "max-bundle" only the first section of the group has a port.
            let in_group = |mid: &String| {
                sdp.bundle
                    .as_ref()
                    .is_some_and(|mids| mids.iter().any(|other| other == mid))
            };
            section.rejected &= !section.mid.as_ref().is_some_and(in_group);
        }
        let mut mids: Vec<_> = sdp
            .sections
            .iter()
            .filter_map(|s| s.mid.as_deref())
            .collect();
        mids.sort_unstable();
        if mids.windows(2).any(|two| two[0] == two[1]) {
            return Err(fail(line, "two sections have the same mid"));
        }
        Ok(sdp)
    }

    /// The section that carries the others along.
    pub fn first(&self) -> Option<&Section> {
        let tag = self.bundle.as_ref().and_then(|mids| mids.first());
        let tagged = self
            .sections
            .iter()
            .find(|section| tag.is_some() && section.mid.as_ref() == tag);
        tagged
            .or_else(|| self.sections.iter().find(|section| !section.rejected))
            .or(self.sections.first())
    }
}

fn media_line(value: &str) -> Option<(Section, bool)> {
    let mut words = value.split_ascii_whitespace();
    let name = words.next()?.to_owned();
    let port: u16 = words.next()?.split('/').next()?.parse().ok()?;
    let protocol = words.next()?.to_owned();
    let formats: Vec<_> = words.map(str::to_owned).take(MOST_ENTRIES).collect();
    let media = match name.as_str() {
        "audio" if protocol.contains("RTP/") => Media::Rtp(Kind::Audio),
        "video" if protocol.contains("RTP/") => Media::Rtp(Kind::Video),
        "application" if protocol.contains("SCTP") => Media::Data,
        _ => Media::Other,
    };
    let section = Section {
        name,
        media,
        protocol,
        formats,
        rejected: port == 0,
        ..Section::default()
    };
    Some((section, port == 0))
}

type Read = Result<(), &'static str>;

fn session_attribute(
    sdp: &mut Sdp,
    whole: &mut Transport,
    ended: &mut bool,
    name: &str,
    value: &str,
) -> Read {
    match name {
        "group" => {
            let mut words = value.split_ascii_whitespace();
            if words.next() == Some("BUNDLE") && sdp.bundle.is_none() {
                sdp.bundle = Some(words.take(MOST_SECTIONS).map(str::to_owned).collect());
            }
        }
        "ice-lite" => sdp.ice_lite = true,
        "end-of-candidates" => *ended = true,
        _ => return transport_attribute(whole, name, value),
    }
    Ok(())
}

fn transport_attribute(transport: &mut Transport, name: &str, value: &str) -> Read {
    // RFC 8839, section 5.4
    let allowed = |least| {
        (least..=256).contains(&value.len())
            && value.bytes().all(|b| {
                b.is_ascii_alphanumeric() || b == b'+' || b == b'/'
                // Not allowed, but there are servers that send them.
                || b == b'-' || b == b'_' || b == b'='
            })
    };
    match name {
        "ice-ufrag" if !allowed(4) => return Err("wrong length or characters"),
        "ice-pwd" if !allowed(22) => return Err("wrong length or characters"),
        "ice-ufrag" => transport.ufrag = Some(value.to_owned()),
        "ice-pwd" => transport.password = Some(value.to_owned()),
        "fingerprint" => {
            let (hash, bytes) = value.split_once(' ').ok_or("no hash function")?;
            let bytes = bytes.trim().to_ascii_lowercase();
            let is_byte =
                |byte: &str| byte.len() == 2 && byte.bytes().all(|b| b.is_ascii_hexdigit());
            let count = bytes.split(':').count();
            if !bytes.split(':').all(is_byte) || !(16..=64).contains(&count) {
                return Err("wrong number");
            }
            if transport.fingerprints.len() < 8 {
                transport
                    .fingerprints
                    .push((hash.to_ascii_lowercase(), bytes));
            }
        }
        "setup" => {
            transport.setup = Some(match value {
                "actpass" => Setup::ActPass,
                "active" => Setup::Active,
                "passive" => Setup::Passive,
                _ => return Err("unknown role"),
            })
        }
        _ => {}
    }
    Ok(())
}

fn attribute(section: &mut Section, pieces: &mut Pieces, name: &str, value: &str) -> Read {
    /// More are ignored.
    fn push<T>(list: &mut Vec<T>, value: T) {
        if list.len() < MOST_ENTRIES {
            list.push(value);
        }
    }
    let payload = |word: &str| word.parse::<u8>().ok().filter(|number| *number < 128);
    match name {
        "mid" => {
            // What `str0m` cannot send in packets would not find its way to the section.
            let allowed = |b: u8| b.is_ascii_graphic();
            if value.is_empty() || value.len() > 64 || !value.bytes().all(allowed) {
                return Err("wrong length or characters");
            }
            section.mid = Some(value.to_owned());
        }
        "sendrecv" => section.direction = Direction::SendRecv,
        "sendonly" => section.direction = Direction::SendOnly,
        "recvonly" => section.direction = Direction::RecvOnly,
        "inactive" => section.direction = Direction::Inactive,
        "rtcp-mux" => section.rtcp_mux = true,
        "end-of-candidates" => section.end_of_candidates = true,
        "candidate" => push(&mut section.candidates, format!("candidate:{value}")),
        "max-message-size" => section.max_message_size = value.trim().parse().ok(),
        "rtpmap" => {
            let (number, rest) = value.split_once(' ').ok_or("no codec")?;
            let number = payload(number).ok_or("wrong number")?;
            let mut words = rest.trim().split('/');
            let codec = words.next().unwrap_or("").to_owned();
            let clock = words
                .next()
                .and_then(|clock| clock.parse().ok())
                .ok_or("no clock rate")?;
            let channels = words.next().and_then(|channels| channels.parse().ok());
            push(&mut pieces.maps, (number, codec, clock, channels));
        }
        "fmtp" => {
            let (number, rest) = value.split_once(' ').ok_or("no parameters")?;
            if let Some(number) = payload(number) {
                push(&mut pieces.parameters, (number, rest.trim().to_owned()));
            }
        }
        "rtcp-fb" => {
            let (number, rest) = value.split_once(' ').ok_or("no feedback")?;
            if number == "*" || payload(number).is_some() {
                push(
                    &mut pieces.feedback,
                    (payload(number), rest.trim().to_owned()),
                );
            }
        }
        "extmap" => {
            let mut words = value.split_ascii_whitespace();
            let number = words
                .next()
                .and_then(|word| word.split('/').next())
                .ok_or("no number")?;
            let uri = words.next().ok_or("no name")?;
            let number: u16 = number.parse().map_err(|_| "wrong number")?;
            let known = EXTENSIONS.iter().any(|(known, ..)| *known == uri);
            // One that is encrypted would be something else.
            if let (1..=14, true) = (number, known) {
                push(&mut section.extensions, (number as u8, uri.to_owned()));
            }
        }
        "msid" => {
            let stream = value.split_ascii_whitespace().next().ok_or("no stream")?;
            if stream != "-" && !section.streams.iter().any(|other| other == stream) {
                push(&mut section.streams, stream.to_owned());
            }
        }
        "ssrc" => {
            let (number, rest) = value.split_once(' ').unwrap_or((value, ""));
            let ssrc: u32 = number.parse().map_err(|_| "wrong number")?;
            if ssrc == 0 {
                return Ok(());
            }
            let known = section
                .sources
                .iter()
                .position(|source| source.ssrc == ssrc);
            let place = known.unwrap_or_else(|| {
                push(
                    &mut section.sources,
                    Source {
                        ssrc,
                        again: None,
                        stream: None,
                    },
                );
                section.sources.len() - 1
            });
            let stream = rest
                .strip_prefix("msid:")
                .and_then(|rest| rest.split_ascii_whitespace().next());
            if let Some(stream) = stream.filter(|stream| *stream != "-")
                && let Some(source) = section.sources.get_mut(place)
                && source.ssrc == ssrc
            {
                source.stream = Some(stream.to_owned());
            }
        }
        "ssrc-group" => {
            let mut words = value.split_ascii_whitespace();
            if words.next() == Some("FID") {
                let mut number = || words.next().and_then(|word| word.parse().ok());
                if let (Some(first), Some(again)) = (number(), number()) {
                    push(&mut pieces.pairs, (first, again));
                }
            }
        }
        "rid" => {
            let mut words = value.split_ascii_whitespace();
            if let (Some(rid), Some(direction @ ("send" | "recv"))) = (words.next(), words.next()) {
                push(&mut pieces.rids, (rid.to_owned(), direction == "send"));
            }
        }
        "simulcast" => {
            let mut words = value.split_ascii_whitespace();
            let mut simulcast = (Vec::new(), Vec::new());
            while let (Some(direction), Some(list)) = (words.next(), words.next()) {
                // Of alternatives we take the first. "~" means that it is paused for now.
                let first = |choice: &str| {
                    choice
                        .split(',')
                        .next()
                        .map(|rid| rid.trim_start_matches('~').to_owned())
                };
                let rids = list.split(';').filter_map(first).take(8).collect();
                match direction {
                    "send" => simulcast.0 = rids,
                    "recv" => simulcast.1 = rids,
                    _ => return Err("unknown direction"),
                }
            }
            pieces.simulcast = Some(simulcast);
        }
        _ => return transport_attribute(&mut section.transport, name, value),
    }
    Ok(())
}

fn finish(mut section: Section, pieces: Pieces, zero: bool, line: usize) -> Result<Section, Error> {
    section.rejected = zero;
    if let Media::Rtp(kind) = section.media {
        let parameters = |payload: u8| {
            let found = pieces
                .parameters
                .iter()
                .find(|(number, _)| *number == payload);
            found.map_or("", |(_, parameters)| parameters.as_str())
        };
        for format in &section.formats {
            let Some(payload) = format.parse::<u8>().ok().filter(|number| *number < 128) else {
                return Err(Error::new(
                    ErrorKind::SdpSyntax { line },
                    "a payload type is wrong",
                ));
            };
            if section.codecs.iter().any(|codec| codec.payload == payload) {
                continue;
            }
            let mapped = pieces.maps.iter().find(|(number, ..)| *number == payload);
            let (name, clock_rate, channels) = match (mapped, payload) {
                (Some((_, name, clock, channels)), _) => {
                    (CodecName::parse(name), *clock, *channels)
                }
                (None, 0) => (Some(CodecName::Pcmu), 8000, None),
                (None, 8) => (Some(CodecName::Pcma), 8000, None),
                _ => (None, 0, None),
            };
            let Some(name) = name.filter(|name| name.kind() == kind) else {
                continue;
            };
            let again = pieces.maps.iter().find(|(number, name, ..)| {
                let of = || {
                    parameters(*number)
                        .split(';')
                        .find_map(|p| p.trim().strip_prefix("apt="))
                };
                name.eq_ignore_ascii_case("rtx")
                    && of().and_then(|of| of.trim().parse().ok()) == Some(payload)
                    && section
                        .formats
                        .iter()
                        .any(|format| *format == number.to_string())
            });
            let feedback = pieces.feedback.iter();
            section.codecs.push(OfferedCodec {
                payload,
                name,
                clock_rate,
                channels,
                parameters: parameters(payload).to_owned(),
                again: again.map(|(number, ..)| *number),
                feedback: feedback
                    .filter(|(number, _)| number.is_none_or(|number| number == payload))
                    .map(|(_, feedback)| feedback.clone())
                    .collect(),
            });
        }
        let is_second = |ssrc| pieces.pairs.iter().any(|(_, again)| *again == ssrc);
        section.sources.retain(|source| !is_second(source.ssrc));
        for source in &mut section.sources {
            let pair = pieces.pairs.iter().find(|(first, _)| *first == source.ssrc);
            source.again = pair.map(|(_, again)| *again);
        }
        if section.streams.is_empty() {
            // From before there was `a=msid`.
            let streams = section
                .sources
                .iter()
                .filter_map(|source| source.stream.clone());
            section.streams = streams.take(1).collect();
        }
        if let Some((send, receive)) = pieces.simulcast {
            let announced = |sends| {
                let rids = &pieces.rids;
                move |rid: &String| {
                    rids.iter()
                        .any(|(other, send)| other == rid && *send == sends)
                        && rid.len() <= LONGEST_RID
                        && rid.bytes().all(|b| b.is_ascii_alphanumeric())
                }
            };
            section.send_rids = send.into_iter().filter(announced(true)).collect();
            section.receive_rids = receive.into_iter().filter(announced(false)).collect();
        }
    }
    Ok(section)
}

/// Puts the candidates found so far into a description, where browsers have them.
pub fn with_candidates(text: &str, found: &[(Option<String>, String)], complete: bool) -> String {
    if found.is_empty() && !complete {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len() + found.len() * 120);
    let mut starts: Vec<_> = text.match_indices("\r\nm=").map(|(at, _)| at + 2).collect();
    let head = starts.first().copied().unwrap_or(text.len());
    out.push_str(&text[..head]);
    starts.push(text.len());
    for place in starts.windows(2) {
        let section = &text[place[0]..place[1]];
        out.push_str(section);
        let mid = section.lines().find_map(|line| line.strip_prefix("a=mid:"));
        let ours = |(of, _): &&(Option<String>, String)| of.as_deref() == mid;
        let mut any = false;
        for (_, line) in found.iter().filter(ours) {
            any = true;
            out.push_str("a=");
            out.push_str(line);
            out.push_str("\r\n");
        }
        if complete && any {
            out.push_str("a=end-of-candidates\r\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n\
        a=group:BUNDLE 0 1\r\na=extmap-allow-mixed\r\na=msid-semantic: WMS s\r\n\
        m=video 9 UDP/TLS/RTP/SAVPF 96 97 103 104 106\r\nc=IN IP4 0.0.0.0\r\n\
        a=ice-ufrag:abcd\r\na=ice-pwd:0123456789012345678901\r\n\
        a=fingerprint:sha-256 AB:CD:AB:CD:AB:CD:AB:CD:AB:CD:AB:CD:AB:CD:AB:CD\r\n\
        a=setup:actpass\r\na=mid:0\r\na=extmap:4 urn:ietf:params:rtp-hdrext:sdes:mid\r\n\
        a=extmap:15 urn:3gpp:video-orientation\r\na=sendonly\r\na=msid:s t\r\na=rtcp-mux\r\n\
        a=rtpmap:96 VP8/90000\r\na=rtcp-fb:96 nack pli\r\na=rtpmap:97 rtx/90000\r\na=fmtp:97 apt=96\r\n\
        a=rtpmap:103 H264/90000\r\na=rtcp-fb:* transport-cc\r\n\
        a=fmtp:103 packetization-mode=1;profile-level-id=42e01f\r\n\
        a=rtpmap:104 rtx/90000\r\na=fmtp:104 apt=103\r\na=rtpmap:106 red/90000\r\n\
        a=rid:h send\r\na=rid:l send\r\na=simulcast:send h;~l;x\r\n\
        a=ssrc-group:FID 11 12\r\na=ssrc:11 cname:c\r\na=ssrc:12 cname:c\r\n\
        m=application 0 UDP/DTLS/SCTP webrtc-datachannel\r\na=mid:1\r\na=max-message-size:262144\r\n";

    #[test]
    fn a_description_of_chrome_is_read() {
        let sdp = Sdp::parse(CHROME).unwrap();
        let [video, data] = &sdp.sections[..] else {
            panic!()
        };
        assert_eq!(video.media, Media::Rtp(Kind::Video));
        assert_eq!(video.direction, Direction::SendOnly);
        let codecs: Vec<_> = video.codecs.iter().map(|c| (c.payload, c.again)).collect();
        assert_eq!(codecs, [(96, Some(97)), (103, Some(104))]);
        assert_eq!(video.codecs[0].feedback, ["nack pli", "transport-cc"]);
        assert_eq!(video.extensions.len(), 1);
        assert_eq!(video.send_rids, ["h", "l"]);
        assert_eq!(
            video.sources,
            [Source {
                ssrc: 11,
                again: Some(12),
                stream: None
            }]
        );
        assert_eq!(video.streams, ["s"]);
        // Its port is zero because it goes along with the first.
        assert!(!data.rejected);
        assert_eq!(data.max_message_size, Some(262_144));
    }

    #[test]
    fn mistakes_name_their_line() {
        let line = |text: &str| match Sdp::parse(text).unwrap_err().kind {
            ErrorKind::SdpSyntax { line } => line,
            kind => panic!("{kind:?}"),
        };
        assert_eq!(line(""), 1);
        assert_eq!(line("hello"), 1);
        assert_eq!(line("v=0\r\nfoo"), 2);
        assert_eq!(line("v=0\r\nm=audio x RTP/SAVPF 0\r\n"), 2);
        assert_eq!(line("v=0\r\nt=0 0\r\na=ice-ufrag:a\r\n"), 3);
    }

    #[test]
    fn candidates_go_to_their_sections() {
        let found = [(Some("1".to_owned()), "candidate:x".to_owned())];
        let text = with_candidates(CHROME, &found, true);
        assert!(
            text.ends_with("a=max-message-size:262144\r\na=candidate:x\r\na=end-of-candidates\r\n")
        );
        assert_eq!(text.matches("candidate").count(), 2);
        assert_eq!(with_candidates(CHROME, &[], false), CHROME);
        Sdp::parse(&text).unwrap();
    }
}
