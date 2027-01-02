//! Which kinds of files and streams can be played.

use servo_media::SupportsMediaType;

use crate::decode::{self, Ability, Profile};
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
            // `codecs=` says as much as nothing at all.
            Some(codecs) if codecs.is_empty() => return SupportsMediaType::Maybe,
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

    /// Whether files of this kind have the same codec in all cases, so that it need not be named.
    fn has_only_one_codec(&self) -> bool {
        matches!(
            self.container.as_str(),
            "audio/mpeg" | "audio/mp3" | "audio/flac" | "audio/x-flac" | "audio/wav" | "audio/x-wav"
                | "audio/wave"
        )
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
            Codec::H264 | Codec::Hevc | Codec::Aac => mp4,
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
        // Main, up to level 6.2. The third part has the tier and the level.
        "hvc1" | "hev1" => (part(0)? == "1"
            && part(2)?.get(1..)?.parse::<u32>().is_ok_and(|level| level <= 186))
        .then_some(Codec::Hevc),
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

/// A video as `navigator.mediaCapabilities.decodingInfo` describes it.
#[derive(Clone, Copy, Debug)]
pub struct Stream {
    pub width: u32,
    pub height: u32,
    /// In bits per second.
    pub bitrate: u64,
    /// In pictures per second.
    pub rate: f64,
}

/// The answer to it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Playing {
    pub supported: bool,
    pub smooth: bool,
    pub power_efficient: bool,
}

/// The sizes that cards are said to have, with some room for whole blocks. The exact limits would
/// only serve to recognize a computer.
pub(crate) const COMMON_SIZES: [(u32, u32); 3] = [(8192, 4320), (4096, 2160), (1920, 1080)];

/// What a processor decodes per second in pictures of any codec, for each core up to eight: half of
/// 1080p with 30 pictures. It is an estimate on the careful side, not measured on this computer.
pub(crate) const PIXELS_PER_CORE: f64 = 1920.0 * 1080.0 * 15.0;
/// High bitrates cost time of their own.
const BITS_PER_CORE: u64 = 10_000_000;
/// The most that cards are made for: the highest level of H.264 that is played.
const MOST_BITS_ON_CARD: u64 = 240_000_000;

/// Rounds down to sizes that many cards have, with one entry for each kind.
pub(crate) fn common_sizes(abilities: &[Ability]) -> Vec<Ability> {
    let mut common: Vec<Ability> = Vec::new();
    for ability in abilities {
        let size = COMMON_SIZES
            .iter()
            .find(|(width, height)| ability.width >= *width && ability.height >= *height);
        if let Some(&(width, height)) = size
            && common.iter().all(|known| known.profile != ability.profile)
        {
            common.push(Ability { profile: ability.profile, width, height });
        }
    }
    common
}

impl Type {
    /// Whether a video of this kind can be played, without missing pictures, and by the graphics
    /// card. For sound, there is no `video`.
    ///
    /// The first question in the browser may start the process with the decoders. After that, no
    /// process is asked.
    pub fn playing(&self, video: Option<Stream>, in_media_source: bool) -> Playing {
        let supported = match in_media_source {
            // What is in it has to be clear.
            true => self.codecs.is_some() && self.can_append(),
            false => match self.support() {
                SupportsMediaType::Probably => true,
                SupportsMediaType::Maybe => self.has_only_one_codec(),
                SupportsMediaType::No => false,
            },
        };
        let Some(video) = video else {
            return Playing { supported, smooth: supported, power_efficient: supported };
        };
        let name = match self.codecs.as_deref() {
            Some([name]) => name,
            _ => return Playing::default(),
        };
        let Some(profile) = profile(name) else {
            return Playing::default();
        };
        if !supported || !crate::remote::fits(video.width, video.height) {
            return Playing::default();
        }
        let cores = std::thread::available_parallelism().map_or(1, |count| count.get());
        video.played_by(profile, &decode::abilities(), cores)
    }
}

impl Stream {
    fn played_by(self, profile: Profile, abilities: &[Ability], cores: usize) -> Playing {
        let pixels = f64::from(self.width) * f64::from(self.height) * self.rate;
        let long = self.width.max(self.height);
        let short = self.width.min(self.height);
        if decode::is_small(self.width, self.height) {
            // The processor does these also where there is a card.
            let smooth = self.on_processor(pixels, cores);
            return Playing { supported: true, smooth, power_efficient: smooth };
        }
        // Many videos are a bit higher than what they are called, to end with a whole block.
        let card = abilities.iter().find(|ability| {
            ability.profile == profile
                && long <= ability.width.next_multiple_of(64)
                && short <= ability.height.next_multiple_of(16)
        });
        match card {
            Some(card) => Playing {
                supported: true,
                smooth: self.bitrate <= MOST_BITS_ON_CARD
                    && pixels
                        <= f64::from(card.width.next_multiple_of(64))
                            * f64::from(card.height.next_multiple_of(16))
                            * 60.0,
                power_efficient: true,
            },
            None => Playing {
                supported: true,
                smooth: self.on_processor(pixels, cores),
                power_efficient: false,
            },
        }
    }

    fn on_processor(self, pixels: f64, cores: usize) -> bool {
        let cores = cores.clamp(1, 8);
        pixels <= PIXELS_PER_CORE * cores as f64 && self.bitrate <= BITS_PER_CORE * cores as u64
    }
}

/// What a card has to be able to do for the video codec with this name.
fn profile(name: &str) -> Option<Profile> {
    Some(match codec(name)? {
        Codec::H264 => match name.get(5..7)?.to_ascii_lowercase().as_str() {
            "64" => Profile::H264High,
            "4d" => Profile::H264Main,
            "42" => Profile::H264Baseline,
            // No card does the extended one.
            _ => return None,
        },
        Codec::Hevc => Profile::Hevc,
        Codec::Vp8 => Profile::Vp8,
        Codec::Vp9 => Profile::Vp9,
        Codec::Av1 => Profile::Av1,
        Codec::Aac | Codec::Opus | Codec::Pcm => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: Stream = Stream { width: 1920, height: 1080, bitrate: 8_000_000, rate: 60.0 };

    fn answer(video: Stream, profile: Profile, cores: usize) -> (bool, bool) {
        let ability = |profile, width, height| Ability { profile, width, height };
        let card = common_sizes(&[
            ability(Profile::H264High, 4096, 4096),
            ability(Profile::Vp9, 8192, 8192),
            ability(Profile::Vp8, 2000, 1200),
            ability(Profile::Av1, 1000, 1000),
        ]);
        let playing = video.played_by(profile, &card, cores);
        assert!(playing.supported);
        (playing.smooth, playing.power_efficient)
    }

    #[test]
    fn cards_and_processors() {
        assert_eq!(answer(HD, Profile::H264High, 1), (true, true));
        // The card only does another profile of the same codec.
        assert_eq!(answer(HD, Profile::H264Main, 2), (false, false));
        assert_eq!(answer(HD, Profile::H264Main, 4), (true, false));
        assert_eq!(answer(HD, Profile::Av1, 1), (false, false));
        let upright = Stream { width: 1088, height: 1920, ..HD };
        assert_eq!(answer(upright, Profile::Vp8, 1), (true, true));
        let uhd = Stream { width: 3840, height: 2160, ..HD };
        assert_eq!(answer(uhd, Profile::H264High, 1), (true, true));
        assert_eq!(answer(uhd, Profile::Vp8, 8), (false, false));
        assert_eq!(answer(Stream { rate: 240.0, ..uhd }, Profile::H264High, 8), (false, true));
        assert_eq!(answer(Stream { bitrate: 1 << 40, ..HD }, Profile::Vp9, 8), (false, true));
        assert_eq!(answer(Stream { rate: f64::NAN, ..HD }, Profile::Vp9, 8), (false, true));
        let small = Stream { width: 320, height: 180, rate: 30.0, bitrate: 500_000 };
        assert_eq!(answer(small, Profile::Av1, 1), (true, true));
    }

    #[test]
    fn sizes_do_not_tell_cards_apart() {
        let like = |width, height| {
            common_sizes(&[Ability { profile: Profile::Vp9, width, height }; 2])
        };
        assert_eq!(like(4096, 4096), like(5000, 3000));
        assert_eq!(like(4096, 4096).len(), 1);
        assert_eq!(like(1000, 1000), []);
    }

    #[test]
    fn questions() {
        let ask = |kind: &str, video| Type::parse(kind).playing(video, true);
        let no = Playing::default();
        assert_eq!(ask("video/mp4; codecs=\"avc1.6e0028\"", Some(HD)), no);
        assert_eq!(ask("video/webm; codecs=\"vp09.02.40.10\"", Some(HD)), no);
        assert_eq!(ask("video/webm; codecs=\"vp8, opus\"", Some(HD)), no);
        assert_eq!(ask("video/webm", Some(HD)), no);
        let huge = Stream { width: u32::MAX, height: u32::MAX, ..HD };
        assert_eq!(ask("video/webm; codecs=vp8", Some(huge)), no);
        if decode::supports(Codec::Vp8) {
            assert!(ask("video/webm; codecs=vp8", Some(HD)).supported);
        }
        assert_eq!(ask("audio/webm; codecs=nothing", None), no);
        if decode::supports(Codec::Opus) {
            assert!(ask("audio/webm; codecs=opus", None).power_efficient);
        }
    }
}
