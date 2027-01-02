//! What `navigator.mediaCapabilities` tells pages. They describe a video or sound, and choose the
//! quality and the codec by the answer.

use crate::encode;
use crate::format::Codec;
use crate::support::{PIXELS_PER_CORE, Playing, Stream, Type};

/// What a page wants to do with it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Purpose {
    File,
    MediaSource,
    /// Watch or hear it in a call.
    Receive,
    /// Send it in a call.
    Send,
    Record,
}

#[derive(Clone, Debug)]
pub struct VideoQuestion {
    pub kind: String,
    pub stream: Stream,
    pub alpha: bool,
    /// Whether it has more colours or more light than usual screens.
    pub hdr: bool,
    /// Whether it is in layers of several qualities.
    pub layers: bool,
}

#[derive(Clone, Debug)]
pub struct AudioQuestion {
    pub kind: String,
    /// Whether it is to sound as if it came from places in the room.
    pub spatial: bool,
}

const NO: Playing = Playing { supported: false, smooth: false, power_efficient: false };

/// A type such as `video/mp4; codecs="avc1.4d401f"`.
struct Mime {
    kind: String,
    inner: String,
    parameters: Vec<(String, String)>,
}

impl Mime {
    fn parse(text: &str) -> Option<Self> {
        let is_token = |text: &str| {
            let is_part =
                |byte: u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte);
            !text.is_empty() && text.bytes().all(is_part)
        };
        let (essence, mut rest) = text.split_once(';').unwrap_or((text, ""));
        let (kind, inner) = essence.trim_ascii().split_once('/')?;
        if !is_token(kind) || !is_token(inner) {
            return None;
        }
        let mut parameters = Vec::new();
        while !rest.trim_ascii().is_empty() {
            let (name, after) = rest.split_once('=')?;
            let after = after.trim_ascii_start();
            let value;
            (value, rest) = match after.strip_prefix('"') {
                Some(quoted) => {
                    let (value, after) = quoted.split_once('"')?;
                    let after = after.trim_ascii_start();
                    (value, if after.is_empty() { after } else { after.strip_prefix(';')? })
                }
                None => after.split_once(';').unwrap_or((after, "")),
            };
            if !is_token(name.trim_ascii()) {
                return None;
            }
            parameters
                .push((name.trim_ascii().to_ascii_lowercase(), value.trim_ascii().to_owned()));
        }
        let (kind, inner) = (kind.to_ascii_lowercase(), inner.to_ascii_lowercase());
        Some(Self { kind, inner, parameters })
    }

    fn parameter(&self, name: &str) -> Option<&str> {
        self.parameters.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    /// The codec that packets of a call have, and its name in a file.
    fn in_call(&self) -> Option<(Codec, String)> {
        Some(match (self.kind.as_str(), self.inner.as_str()) {
            ("audio", "opus") => (Codec::Opus, r#"audio/webm; codecs="opus""#.into()),
            ("video", "vp8") => (Codec::Vp8, r#"video/webm; codecs="vp8""#.into()),
            ("video", "vp9")
                if self.parameter("profile-id").is_none_or(|profile| profile == "0") =>
            {
                (Codec::Vp9, r#"video/webm; codecs="vp09.00.10.08""#.into())
            }
            ("video", "h264") => {
                let profile = self.parameter("profile-level-id").unwrap_or("42e01f");
                (Codec::H264, format!(r#"video/mp4; codecs="avc1.{profile}""#))
            }
            _ => return None,
        })
    }
}

/// Whether such a question makes sense: otherwise the page hears that it has made a mistake, and not
/// that there is no such thing.
pub fn is_valid(kind: &str, is_video: bool, purpose: Purpose) -> bool {
    let Some(mime) = Mime::parse(kind) else {
        return false;
    };
    let wanted = if is_video { "video" } else { "audio" };
    if matches!(purpose, Purpose::Receive | Purpose::Send) {
        return mime.kind == wanted;
    }
    (mime.kind == wanted || mime.kind == "application")
        && match &mime.parameters[..] {
            [] => true,
            [(name, codecs)] => name == "codecs" && !codecs.is_empty(),
            _ => false,
        }
}

/// The answer to a valid question about something with pictures, sound, or both. May have to wait for
/// other processes, as [`Type::playing`].
pub fn answer(
    purpose: Purpose,
    video: Option<VideoQuestion>,
    audio: Option<AudioQuestion>,
) -> Playing {
    let video = video.map(|video| video.answer(purpose));
    let audio = audio.map(|audio| audio.answer(purpose));
    let both = [video, audio].into_iter().flatten();
    both.reduce(|one, other| Playing {
        supported: one.supported && other.supported,
        smooth: one.smooth && other.smooth,
        power_efficient: one.power_efficient && other.power_efficient,
    })
    .filter(|playing| playing.supported)
    .unwrap_or(NO)
}

impl VideoQuestion {
    fn answer(&self, purpose: Purpose) -> Playing {
        let Some(mime) = Mime::parse(&self.kind) else {
            return NO;
        };
        if self.hdr || self.layers {
            return NO;
        }
        let is_vp8_or_vp9 = |name: &str| name.to_ascii_lowercase().starts_with("vp");
        if self.alpha
            && !(mime.inner == "webm" && mime.parameter("codecs").is_some_and(is_vp8_or_vp9))
        {
            return NO;
        }
        match purpose {
            Purpose::File => Type::parse(&self.kind).playing(Some(self.stream), false),
            Purpose::MediaSource => Type::parse(&self.kind).playing(Some(self.stream), true),
            Purpose::Receive => (mime.in_call())
                .map_or(NO, |(_, kind)| Type::parse(&kind).playing(Some(self.stream), false)),
            Purpose::Send => (mime.in_call()).map_or(NO, |(codec, _)| self.encoding(codec)),
            Purpose::Record => match recorded(&mime) {
                Some(Codec::Vp8) if !self.alpha => self.encoding(Codec::Vp8),
                _ => NO,
            },
        }
    }

    fn encoding(&self, codec: Codec) -> Playing {
        let Stream { width, height, rate, .. } = self.stream;
        if !encode::can_encode(codec) || !crate::remote::fits(width, height) {
            return NO;
        }
        let cores = std::thread::available_parallelism().map_or(1, |count| count.get()).min(4);
        // Encoding takes about twice as long as decoding, as a careful estimate.
        let most = PIXELS_PER_CORE / 2.0 * cores as f64;
        let smooth = f64::from(width) * f64::from(height) * rate <= most;
        Playing { supported: true, smooth, power_efficient: false }
    }
}

impl AudioQuestion {
    fn answer(&self, purpose: Purpose) -> Playing {
        let Some(mime) = Mime::parse(&self.kind) else {
            return NO;
        };
        if self.spatial {
            return NO;
        }
        let supported = match purpose {
            Purpose::File => return Type::parse(&self.kind).playing(None, false),
            Purpose::MediaSource => return Type::parse(&self.kind).playing(None, true),
            Purpose::Receive | Purpose::Send => mime.in_call().is_some(),
            Purpose::Record => recorded(&mime) == Some(Codec::Opus),
        };
        Playing { supported, smooth: supported, power_efficient: supported }
    }
}

/// The codec, if it can be recorded: VP8 and Opus in WebM.
fn recorded(mime: &Mime) -> Option<Codec> {
    let codec = mime.parameter("codecs")?.to_ascii_lowercase();
    match (mime.kind.as_str(), mime.inner.as_str(), codec.as_str()) {
        ("video", "webm", "vp8" | "vp8.0") => Some(Codec::Vp8),
        ("audio", "webm", "opus") => Some(Codec::Opus),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::supports;

    const HD: Stream = Stream { width: 1920, height: 1080, bitrate: 4_000_000, rate: 30.0 };

    fn video(purpose: Purpose, kind: &str, stream: Stream) -> Playing {
        assert!(is_valid(kind, true, purpose), "{kind}");
        let video =
            VideoQuestion { kind: kind.into(), stream, alpha: false, hdr: false, layers: false };
        answer(purpose, Some(video), None)
    }

    fn audio(purpose: Purpose, kind: &str) -> bool {
        assert!(is_valid(kind, false, purpose), "{kind}");
        answer(purpose, None, Some(AudioQuestion { kind: kind.into(), spatial: false })).supported
    }

    #[test]
    fn mistakes() {
        for (kind, video, sound) in [
            (r#"video/webm; codecs="vp9""#, true, false),
            ("video/webm;codecs=vp9", true, false),
            ("audio/mpeg", false, true),
            ("application/ogg; codecs=vorbis", true, true),
            ("video/webm; codecs=\"vp9\"; width=640", false, false),
            ("video/webm; width=640", false, false),
            ("video/webm; codecs=\"\"", false, false),
            ("video/webm; codecs=\"vp9", false, false),
            ("video/webm; vp9", false, false),
            ("webm", false, false),
            ("video/", false, false),
            ("", false, false),
            ("\u{e4}/\u{e4}", false, false),
        ] {
            for purpose in [Purpose::File, Purpose::MediaSource, Purpose::Record] {
                assert_eq!(is_valid(kind, true, purpose), video, "{kind}");
                assert_eq!(is_valid(kind, false, purpose), sound, "{kind}");
            }
        }
        let h264 = "video/H264; packetization-mode=1; profile-level-id=42e01f";
        assert!(is_valid(h264, true, Purpose::Receive));
        assert!(!is_valid(h264, false, Purpose::Receive));
        assert!(!is_valid(h264, true, Purpose::File));
    }

    /// As YouTube asks before it chooses.
    #[test]
    fn questions_of_players() {
        for (codec, kind) in [
            (Codec::H264, r#"video/mp4; codecs="avc1.640028""#),
            (Codec::Vp9, r#"video/webm; codecs="vp09.00.51.08.01.01.01.01.00""#),
            (Codec::Av1, r#"video/mp4; codecs="av01.0.08M.08""#),
        ] {
            let playing = video(Purpose::MediaSource, kind, HD);
            assert_eq!(playing.supported, supports(codec), "{kind}");
            // Nothing here does this many at once.
            let much = Stream { width: 7680, height: 4320, bitrate: 1 << 30, rate: 480.0 };
            assert!(!video(Purpose::MediaSource, kind, much).smooth, "{kind}");
        }
        for (kind, codec) in [
            (r#"audio/mp4; codecs="mp4a.40.2""#, Codec::Aac),
            (r#"audio/webm; codecs="opus""#, Codec::Opus),
        ] {
            assert_eq!(audio(Purpose::MediaSource, kind), supports(codec), "{kind}");
        }
        for (kind, purpose) in [
            // More bits for each colour than the player draws.
            (r#"video/webm; codecs="vp09.02.51.10.01.09.16.09.00""#, Purpose::MediaSource),
            (r#"video/mp4; codecs="av01.0.08M.10""#, Purpose::MediaSource),
            // It does not say what is in it.
            ("video/webm", Purpose::MediaSource),
            ("video/webm", Purpose::File),
            (r#"video/webm; codecs="vp9, opus""#, Purpose::File),
        ] {
            assert_eq!(video(purpose, kind, HD), NO, "{kind}");
        }
        assert!(audio(Purpose::File, "audio/mpeg"));
        assert!(!audio(Purpose::MediaSource, "audio/mpeg"));
        assert!(!audio(Purpose::MediaSource, "audio/webm"));
        assert!(!audio(Purpose::File, r#"audio/mp4; codecs="ec-3""#));
    }

    #[test]
    fn calls_and_recordings() {
        let small = Stream { width: 640, height: 360, bitrate: 500_000, rate: 15.0 };
        let send = video(Purpose::Send, "video/VP8", small);
        assert_eq!(send, Playing { supported: true, smooth: true, power_efficient: false });
        assert!(!video(Purpose::Send, "video/VP8", Stream { rate: 1000.0, ..HD }).smooth);
        assert!(video(Purpose::Receive, "video/VP8", HD).supported);
        assert_eq!(video(Purpose::Receive, "video/VP9", HD).supported, supports(Codec::Vp9));
        for kind in ["video/VP9", "video/AV1", "video/H265", "video/rtx"] {
            assert_eq!(video(Purpose::Send, kind, small), NO, "{kind}");
        }
        assert!(audio(Purpose::Send, "audio/opus"));
        assert!(!audio(Purpose::Receive, "audio/G722"));
        assert!(video(Purpose::Record, "video/webm; codecs=vp8", small).supported);
        assert!(audio(Purpose::Record, "audio/webm; codecs=opus"));
        assert_eq!(video(Purpose::Record, "video/webm; codecs=vp9", small), NO);
    }

    #[test]
    fn everything_has_to_work() {
        let question = |hdr, sound: &str| {
            let kind = "video/VP8".to_owned();
            let video = VideoQuestion { kind, stream: HD, alpha: false, hdr, layers: false };
            let audio = AudioQuestion { kind: sound.into(), spatial: false };
            answer(Purpose::Receive, Some(video), Some(audio)).supported
        };
        assert!(question(false, "audio/opus"));
        assert!(!question(true, "audio/opus"));
        assert!(!question(false, "audio/speex"));
    }
}
