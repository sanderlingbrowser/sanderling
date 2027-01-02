//! Which codecs there are, what SDP calls them, and when two of them are the same.

use str0m::format::{Codec as Theirs, CodecConfig, FormatParams};
use str0m::media::{Frequency, Pt};

use crate::types::{Codec, CodecName, Kind, PayloadCodec};

/// Header extensions that we know, in the order in which they get their numbers. All of them take
/// part in audio or video or both.
pub const EXTENSIONS: [(&str, bool, bool); 8] = [
    ("urn:ietf:params:rtp-hdrext:ssrc-audio-level", true, false),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time",
        true,
        true,
    ),
    (
        "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
        true,
        true,
    ),
    (MID, true, true),
    (RID, false, true),
    (REPAIRED_RID, false, true),
    ("urn:3gpp:video-orientation", false, true),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay",
        false,
        true,
    ),
];
pub const MID: &str = "urn:ietf:params:rtp-hdrext:sdes:mid";
pub const RID: &str = "urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id";
pub const REPAIRED_RID: &str = "urn:ietf:params:rtp-hdrext:sdes:repaired-rtp-stream-id";

impl CodecName {
    pub fn as_str(self) -> &'static str {
        match self {
            CodecName::Opus => "opus",
            CodecName::Pcmu => "PCMU",
            CodecName::Pcma => "PCMA",
            CodecName::TelephoneEvent => "telephone-event",
            CodecName::Vp8 => "VP8",
            CodecName::Vp9 => "VP9",
            CodecName::H264 => "H264",
            CodecName::Av1 => "AV1",
        }
    }

    pub(crate) fn parse(name: &str) -> Option<CodecName> {
        const ALL: [CodecName; 8] = [
            CodecName::Opus,
            CodecName::Pcmu,
            CodecName::Pcma,
            CodecName::TelephoneEvent,
            CodecName::Vp8,
            CodecName::Vp9,
            CodecName::H264,
            CodecName::Av1,
        ];
        ALL.into_iter()
            .find(|codec| codec.as_str().eq_ignore_ascii_case(name))
    }

    pub fn kind(self) -> Kind {
        match self {
            CodecName::Vp8 | CodecName::Vp9 | CodecName::H264 | CodecName::Av1 => Kind::Video,
            _ => Kind::Audio,
        }
    }

    pub(crate) fn theirs(self) -> Theirs {
        match self {
            CodecName::Opus => Theirs::Opus,
            CodecName::Pcmu => Theirs::PCMU,
            CodecName::Pcma => Theirs::PCMA,
            CodecName::TelephoneEvent => Theirs::Tele,
            CodecName::Vp8 => Theirs::Vp8,
            CodecName::Vp9 => Theirs::Vp9,
            CodecName::H264 => Theirs::H264,
            CodecName::Av1 => Theirs::Av1,
        }
    }

    pub(crate) fn from_theirs(codec: Theirs) -> Option<CodecName> {
        Some(match codec {
            Theirs::Opus => CodecName::Opus,
            Theirs::PCMU => CodecName::Pcmu,
            Theirs::PCMA => CodecName::Pcma,
            Theirs::Tele => CodecName::TelephoneEvent,
            Theirs::Vp8 => CodecName::Vp8,
            Theirs::Vp9 => CodecName::Vp9,
            Theirs::H264 => CodecName::H264,
            Theirs::Av1 => CodecName::Av1,
            _ => return None,
        })
    }
}

/// The header extensions that sound or pictures can have, for `getCapabilities()`.
pub fn header_extensions(kind: Kind) -> impl Iterator<Item = &'static str> {
    EXTENSIONS
        .iter()
        .filter(move |(_, audio, video)| if kind == Kind::Audio { *audio } else { *video })
        .map(|(uri, ..)| *uri)
}

/// What this browser is meant to have: Opus and VP8 both ways, H.264 as far as the system has it,
/// and VP9 and AV1 to watch.
pub fn usual_codecs(h264_encodes: bool, h264_decodes: bool, av1_decodes: bool) -> Vec<Codec> {
    let video = |name, parameters: &str, encodes, decodes| Codec {
        name,
        clock_rate: 90_000,
        channels: None,
        parameters: parameters.to_owned(),
        encodes,
        decodes,
    };
    let mut codecs = vec![
        Codec {
            name: CodecName::Opus,
            clock_rate: 48_000,
            channels: Some(2),
            parameters: "minptime=10;useinbandfec=1".to_owned(),
            encodes: true,
            decodes: true,
        },
        Codec {
            name: CodecName::TelephoneEvent,
            clock_rate: 48_000,
            channels: None,
            parameters: "0-16".to_owned(),
            encodes: true,
            decodes: true,
        },
        video(CodecName::Vp8, "", true, true),
    ];
    if h264_encodes || h264_decodes {
        let parameters = "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f";
        codecs.push(video(
            CodecName::H264,
            parameters,
            h264_encodes,
            h264_decodes,
        ));
    }
    codecs.push(video(CodecName::Vp9, "profile-id=0", false, true));
    if av1_decodes {
        codecs.push(video(
            CodecName::Av1,
            "level-idx=5;profile=0;tier=0",
            false,
            true,
        ));
    }
    codecs
}

/// The value of one parameter, as in "a=1;b=2".
fn parameter<'a>(parameters: &'a str, name: &str) -> Option<&'a str> {
    parameters.split(';').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// Whether packets of one can be understood as the other. Levels and hints do not matter.
pub(crate) fn same(
    codec: &Codec,
    name: CodecName,
    clock: u32,
    channels: Option<u8>,
    parameters: &str,
) -> bool {
    if codec.name != name || codec.clock_rate != clock {
        return false;
    }
    let equal = |key, usual| {
        parameter(&codec.parameters, key).unwrap_or(usual)
            == parameter(parameters, key).unwrap_or(usual)
    };
    match name {
        CodecName::Opus | CodecName::Pcmu | CodecName::Pcma => {
            codec.channels.unwrap_or(1) == channels.unwrap_or(1)
        }
        CodecName::TelephoneEvent | CodecName::Vp8 => true,
        CodecName::Vp9 => equal("profile-id", "0"),
        // `str0m` wants all three to be the same.
        CodecName::Av1 => equal("profile", "0") && equal("level-idx", "5") && equal("tier", "0"),
        CodecName::H264 => {
            equal("packetization-mode", "0")
                && h264_profile(&codec.parameters)
                    .is_some_and(|one| h264_profile(parameters) == Some(one))
        }
    }
}

/// The profile from `profile-level-id`: its number and the restrictions that make it another one.
/// Constrained Baseline can be written in several ways (RFC 6184, section 8.1).
fn h264_profile(parameters: &str) -> Option<(u8, bool)> {
    let id = parameter(parameters, "profile-level-id").unwrap_or("42000a");
    let id = u32::from_str_radix(id, 16).ok().filter(|_| id.len() == 6)?;
    let (profile, flags) = ((id >> 16) as u8, (id >> 8) as u8);
    Some(match profile {
        0x42 if flags & 0x40 != 0 => (0x42, true),
        0x4d if flags & 0x80 != 0 => (0x42, true),
        0x58 if flags & 0xc0 == 0xc0 => (0x42, true),
        0x64 if flags & 0x0c == 0x0c => (0x64, true),
        _ => (profile, false),
    })
}

/// Numbers for packets, as Chrome gives them where it matters to old servers.
pub(crate) struct Numbers(Vec<u8>);

impl Numbers {
    pub(crate) fn new(taken: impl IntoIterator<Item = u8>) -> Numbers {
        Numbers(taken.into_iter().collect())
    }

    /// `None` if all are used up.
    pub(crate) fn next(&mut self, wanted: Option<u8>) -> Option<u8> {
        let number = wanted
            .into_iter()
            // The numbers from 64 to 95 would look like RTCP.
            .chain(96..=127)
            .chain(35..=63)
            .find(|number| !self.0.contains(number))?;
        self.0.push(number);
        Some(number)
    }
}

pub(crate) fn wanted_number(name: CodecName) -> Option<u8> {
    match name {
        CodecName::Opus => Some(111),
        CodecName::Pcmu => Some(0),
        CodecName::Pcma => Some(8),
        CodecName::TelephoneEvent => Some(110),
        CodecName::Vp8 => Some(96),
        CodecName::Vp9 => Some(98),
        CodecName::H264 => Some(102),
        CodecName::Av1 => Some(45),
    }
}

/// The same list for `str0m`.
pub(crate) fn configure(config: &mut CodecConfig, codecs: &[(PayloadCodec, Option<u8>)]) {
    config.clear();
    for (PayloadCodec { payload, codec }, again) in codecs {
        let Some(clock) = Frequency::new(codec.clock_rate) else {
            continue;
        };
        config.add_config(
            Pt::new_with_value(*payload),
            again.map(Pt::new_with_value),
            codec.name.theirs(),
            clock,
            codec.channels,
            FormatParams::parse_line(&codec.parameters),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_of_h264_are_compared() {
        let ours = &usual_codecs(true, true, true)[3];
        let same = |parameters| same(ours, CodecName::H264, 90_000, None, parameters);
        assert!(same("profile-level-id=42e01f;packetization-mode=1"));
        assert!(same(
            "level-asymmetry-allowed=1; packetization-mode=1; profile-level-id=42C02A"
        ));
        assert!(!same("profile-level-id=42e01f"));
        assert!(!same("packetization-mode=1;profile-level-id=42001f"));
        assert!(!same("packetization-mode=1;profile-level-id=640c1f"));
        assert!(!same("packetization-mode=1;profile-level-id=é2e01"));
    }

    #[test]
    fn numbers_are_used_once() {
        let mut numbers = Numbers::new([96, 111]);
        assert_eq!(numbers.next(Some(111)), Some(97));
        assert_eq!(numbers.next(Some(0)), Some(0));
        let mut all: Vec<_> = std::iter::from_fn(|| numbers.next(None)).collect();
        assert!(all.iter().all(|number| !(64..96).contains(number)));
        all.dedup();
        assert_eq!(all.len(), 32 + 29 - 3);
    }
}
