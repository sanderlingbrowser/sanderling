//! Which kinds of files and streams can be played.

use servo_media::SupportsMediaType;

use crate::decode;
use crate::format::{Codec, Kind};

/// A kind such as `video/mp4; codecs="avc1.4d401f, mp4a.40.2"`.
pub struct Type {
    pub container: String,
    codecs: Option<Vec<String>>,
}

impl Type {
    pub fn parse(text: &str) -> Self {
        let mut parts = text.split(';');
        let container = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        // Codecs are between quotes, but may also be without if there is only one.
        let codecs = text.split_once(';').and_then(|(_, parameters)| {
            let at = parameters.to_ascii_lowercase().find("codecs")?;
            let value = parameters[at + 6..].trim_start().strip_prefix('=')?.trim_start();
            let value = match value.strip_prefix('"') {
                Some(value) => value.split('"').next()?,
                None => value.split(';').next()?,
            };
            Some(
                value
                    .split(',')
                    .map(|codec| codec.trim().to_owned())
                    .filter(|codec| !codec.is_empty())
                    .collect(),
            )
        });
        Self { container, codecs }
    }

    /// Whether files of this kind can be played.
    pub fn support(&self) -> SupportsMediaType {
        let answer = match &self.codecs {
            _ if !self.is_known() => return SupportsMediaType::No,
            None => return SupportsMediaType::Maybe,
            Some(codecs) => codecs.iter().all(|codec| self.has(codec)),
        };
        if answer { SupportsMediaType::Probably } else { SupportsMediaType::No }
    }

    /// Whether streams of this kind can be appended to a media source.
    pub fn can_append(&self) -> bool {
        crate::source::parser(&self.container).is_some()
            && self.codecs.as_ref().is_none_or(|codecs| codecs.iter().all(|codec| self.has(codec)))
    }

    fn is_known(&self) -> bool {
        match self.container.as_str() {
            "video/mp4" | "video/x-m4v" | "audio/mp4" | "audio/x-m4a" => {
                decode::supports(Codec::H264) || decode::supports(Codec::Aac)
            },
            "video/webm" | "audio/webm" => {
                decode::supports(Codec::Vp9) || decode::supports(Codec::Opus)
            },
            "audio/mpeg" | "audio/mp3" | "audio/ogg" | "application/ogg" | "audio/flac"
            | "audio/x-flac" | "audio/wav" | "audio/x-wav" | "audio/wave" => true,
            _ => false,
        }
    }

    fn has(&self, name: &str) -> bool {
        let webm = self.container.ends_with("webm");
        let mp4 = self.container.starts_with("video") && !webm
            || matches!(self.container.as_str(), "audio/mp4" | "audio/x-m4a");
        if !webm && !mp4 {
            return match name.to_ascii_lowercase().as_str() {
                "opus" => self.container.ends_with("ogg") && decode::supports(Codec::Opus),
                "vorbis" => self.container.ends_with("ogg"),
                "flac" => self.container.ends_with("flac") || self.container.ends_with("ogg"),
                "mp3" => self.container.starts_with("audio/mp"),
                "1" => self.container.contains("wav"),
                _ => false,
            };
        }
        let Some(codec) = codec(name) else {
            return false;
        };
        let fits = match codec {
            Codec::H264 | Codec::Aac => mp4,
            Codec::Vp8 => webm,
            _ => true,
        };
        fits && (codec.kind() == Kind::Audio || self.container.starts_with("video"))
            && decode::supports(codec)
    }
}

/// The codec with this name, if pictures in it have eight bits for each value and colours at
/// half the size. The player draws no others.
fn codec(name: &str) -> Option<Codec> {
    let lower = name.to_ascii_lowercase();
    let mut parts = lower.split('.');
    let codec = parts.next()?;
    let parts: Vec<&str> = parts.collect();
    let part = |at: usize| parts.get(at).copied();
    match codec {
        "avc1" | "avc3" => {
            let numbers = u32::from_str_radix(part(0).filter(|part| part.len() == 6)?, 16).ok()?;
            // Baseline, main, extended and high. Windows decodes up to level 5.2.
            (matches!(numbers >> 16, 66 | 77 | 88 | 100) && numbers & 0xff <= 52)
                .then_some(Codec::H264)
        },
        "vp8" => Some(Codec::Vp8),
        "vp9" => Some(Codec::Vp9),
        "vp08" => Some(Codec::Vp8),
        "vp09" => {
            let sdr = part(4).is_none_or(|primaries| matches!(primaries, "01" | "02" | "05" | "06"));
            (part(0)? == "00" && part(2).is_none_or(|depth| depth == "08") && sdr)
                .then_some(Codec::Vp9)
        },
        "av01" => (part(0)? == "0" && part(2).is_none_or(|depth| depth == "08")).then_some(Codec::Av1),
        // LC, and HE in its versions.
        "mp4a" => matches!(
            (part(0)?, part(1)),
            ("40", None | Some("2" | "02" | "5" | "05" | "29")) | ("67" | "66" | "68", None)
        )
        .then_some(Codec::Aac),
        "opus" => Some(Codec::Opus),
        _ => None,
    }
}
