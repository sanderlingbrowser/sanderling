//! Decoders. They are those of the system, except for VP8 and Opus where it has none, and in calls.

#[cfg(target_os = "macos")]
mod apple;
// Only macOS needs all of it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub mod avc;
#[cfg(not(any(windows, target_os = "macos")))]
mod card;
#[cfg(not(any(windows, target_os = "macos")))]
mod ffmpeg;
pub mod live;
#[cfg(windows)]
pub mod media_foundation;
mod vp8;

use std::collections::VecDeque;
use std::env;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};

#[cfg(target_os = "macos")]
use apple as system;
use bytes::Bytes;
#[cfg(not(any(windows, target_os = "macos")))]
use ffmpeg as system;
#[cfg(windows)]
use media_foundation as system;
#[cfg(windows)]
pub use media_foundation::use_com;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericSharedMemory;
use servo_media_player::video::VideoColor;

use crate::format::{Codec, Micros, Sample, Track};
#[cfg(any(windows, target_os = "macos", test))]
use crate::format::Reader;
use crate::remote;

/// A decoded picture: a plane of brightness, then one of colours at half the size, in pairs.
#[derive(Deserialize, Serialize)]
pub struct Picture {
    pub pts: Micros,
    pub width: u32,
    pub height: u32,
    /// The painter may be in another process, and then uses the same memory.
    pub pixels: GenericSharedMemory,
    /// How opaque each pixel is, unless they all are.
    pub alpha: Option<Vec<u8>>,
    pub color: VideoColor,
}

impl Picture {
    /// None if there are not as many pixels as it should have.
    pub fn new(
        pts: Micros,
        width: u32,
        height: u32,
        pixels: GenericSharedMemory,
        color: VideoColor,
    ) -> Option<Self> {
        let fits = width > 0 && height > 0 && remote::fits(width, height);
        (fits && pixels.len() == picture_size(width, height))
            .then_some(Self { pts, width, height, pixels, alpha: None, color })
    }
}

/// How many bytes such a picture has.
pub fn picture_size(width: u32, height: u32) -> usize {
    let (width, height) = (width as usize, height as usize);
    width * height + width.div_ceil(2) * 2 * height.div_ceil(2)
}

/// Where the pictures of a decoder go, one plane after the other.
struct Pixels<'a>(&'a mut [u8]);

impl Pixels<'_> {
    /// Panics if there is more than the picture has.
    fn put(&mut self, line: &[u8]) {
        self.next(line.len()).copy_from_slice(line);
    }

    /// The place for so many bytes.
    fn next(&mut self, length: usize) -> &mut [u8] {
        let (start, rest) = std::mem::take(&mut self.0).split_at_mut(length);
        self.0 = rest;
        start
    }
}

/// The rates of sound that are played. Buffers grow with the rate, and files can say anything.
pub const RATES: std::ops::RangeInclusive<u32> = 3_000..=768_000;

/// Decoded sound, with the channels interleaved.
#[derive(Default, Deserialize, Serialize)]
pub struct Sound {
    pub samples: Vec<f32>,
    pub channels: u32,
    pub rate: u32,
}

#[derive(Debug)]
pub struct Failed(pub String);

pub trait VideoDecoder {
    fn decode(&mut self, sample: &Sample, out: &mut Vec<Picture>) -> Result<(), Failed>;
    /// Gives the pictures that it still holds back.
    fn finish(&mut self, out: &mut Vec<Picture>) -> Result<(), Failed>;
    /// Something from elsewhere follows.
    fn flush(&mut self);
}

pub trait AudioDecoder {
    /// Replaces `out` with the sound of this sample, which may be none at first.
    fn decode(&mut self, sample: &Sample, out: &mut Sound) -> Result<(), Failed>;
    /// Replaces `out` with a guess at samples that did not come, for which it can use the one after
    /// them. Only for calls.
    fn conceal(&mut self, _: Micros, _: Option<&Bytes>, _: &mut Sound) -> Result<(), Failed> {
        Err(Failed("this decoder does not fill gaps".into()))
    }
    fn flush(&mut self);
}

/// A kind of video that a graphics card can or cannot decode, with eight bits for each value.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Profile {
    H264Baseline,
    H264Main,
    H264High,
    Hevc,
    Vp8,
    Vp9,
    Av1,
}

impl Profile {
    pub fn codec(self) -> Codec {
        match self {
            Profile::H264Baseline | Profile::H264Main | Profile::H264High => Codec::H264,
            Profile::Hevc => Codec::Hevc,
            Profile::Vp8 => Codec::Vp8,
            Profile::Vp9 => Codec::Vp9,
            Profile::Av1 => Codec::Av1,
        }
    }
}

/// That the graphics card decodes such videos, up to this size.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Ability {
    pub profile: Profile,
    pub width: u32,
    pub height: u32,
}

/// With `0`, the processor decodes everything, whatever the settings say.
const SWITCH: &str = "SANDERLING_HARDWARE_DECODING";

static IS_ALLOWED: LazyLock<bool> = LazyLock::new(|| env::var_os(SWITCH).is_none_or(|value| value != "0"));
static IS_WANTED: AtomicBool = AtomicBool::new(true);

/// Whether graphics cards may decode. Call this in the browser, where it counts for all pages, from
/// the next video on.
pub fn set_hardware_decoding(is_wanted: bool) {
    IS_WANTED.store(is_wanted, Ordering::Relaxed);
}

/// Whether graphics cards may decode, by the settings and by the environment.
pub fn hardware_decoding() -> bool {
    *IS_ALLOWED && IS_WANTED.load(Ordering::Relaxed)
}

/// Whether the processor decodes pictures of this size with next to no work.
pub fn is_small(width: u32, height: u32) -> bool {
    u64::from(width) * u64::from(height) < 640 * 360
}

/// How many threads decode a video on the processor. Each one takes memory, but one or two do not
/// keep up with large pictures. Each one also holds a picture back until more samples come, and if a
/// page waits for the picture before it appends more, they never come.
#[cfg(not(target_os = "macos"))]
fn threads(track: &Track) -> u32 {
    #[cfg(test)]
    if let count @ 1.. = tests::THREADS.load(Ordering::Relaxed) {
        return count;
    }
    let processors = std::thread::available_parallelism().map_or(2, |count| count.get() as u32);
    let wanted = match u64::from(track.width) * u64::from(track.height) {
        0..=1_000_000 => 2,
        1_000_001..=2_500_000 => 4,
        _ => 8,
    };
    wanted.min(processors).max(2)
}

/// Uses the graphics card if it can, unless `by_processor` is set.
pub fn video(track: &Track, by_processor: bool) -> Result<Box<dyn VideoDecoder>, Failed> {
    if track.alpha {
        // These are small as a rule, and the processor puts the two together in any case.
        return Ok(Box::new(WithAlpha {
            pictures: one_video(track, true)?,
            masks: Some(one_video(track, true)?),
            waiting: VecDeque::new(),
            expected: VecDeque::new(),
            ready: Vec::new(),
        }));
    }
    one_video(track, by_processor)
}

/// Without looking at how opaque its pixels are.
fn one_video(track: &Track, by_processor: bool) -> Result<Box<dyn VideoDecoder>, Failed> {
    match remote::host() {
        Some(host) => host.video(track, by_processor),
        None => video_here(track, by_processor),
    }
}

/// The same in this process.
pub fn video_here(track: &Track, by_processor: bool) -> Result<Box<dyn VideoDecoder>, Failed> {
    if track.codec == Codec::Vp8 && (track.live || !system::supports(Codec::Vp8)) {
        return Ok(Box::new(vp8::Vp8::new()));
    }
    system::video(track, by_processor || !hardware_decoding())
}

/// Decodes a video whose pixels can be see-through. How opaque they are comes as a second video,
/// with a decoder of its own. Either decoder can hold pictures back.
struct WithAlpha {
    pictures: Box<dyn VideoDecoder>,
    /// None after it failed. The pictures are opaque from then on.
    masks: Option<Box<dyn VideoDecoder>>,
    waiting: VecDeque<Picture>,
    /// The times of the masks that are still to come.
    expected: VecDeque<Micros>,
    ready: Vec<Picture>,
}

impl WithAlpha {
    /// Hands out the pictures that do not wait for anything.
    fn join(&mut self, out: &mut Vec<Picture>) {
        while let Some(picture) = self.waiting.front() {
            let pts = picture.pts;
            let mask = self.ready.iter().position(|mask| mask.pts == pts);
            if mask.is_none() && self.masks.is_some() && self.expected.contains(&pts) {
                return;
            }
            let mut picture = self.waiting.pop_front().unwrap();
            if let Some(mask) = mask.map(|mask| self.ready.swap_remove(mask))
                && (mask.width, mask.height) == (picture.width, picture.height)
            {
                let mut alpha = mask.pixels.to_vec();
                alpha.truncate(mask.width as usize * mask.height as usize);
                picture.alpha = Some(alpha);
            }
            self.ready.retain(|mask| mask.pts > pts);
            self.expected.retain(|time| *time > pts);
            out.push(picture);
        }
    }

    fn masks(&mut self, run: impl FnOnce(&mut dyn VideoDecoder, &mut Vec<Picture>) -> Result<(), Failed>) {
        if let Some(masks) = &mut self.masks
            && let Err(error) = run(masks.as_mut(), &mut self.ready)
        {
            log::warn!("Could not decode what is see-through in a video: {}", error.0);
            self.masks = None;
        }
    }
}

impl VideoDecoder for WithAlpha {
    fn decode(&mut self, sample: &Sample, out: &mut Vec<Picture>) -> Result<(), Failed> {
        if let Some(alpha) = &sample.alpha {
            self.expected.push_back(sample.pts);
            let mask = Sample { data: alpha.clone(), alpha: None, ..*sample };
            self.masks(|masks, ready| masks.decode(&mask, ready));
        }
        let mut decoded = Vec::new();
        let result = self.pictures.decode(sample, &mut decoded);
        self.waiting.extend(decoded);
        self.join(out);
        result
    }

    fn finish(&mut self, out: &mut Vec<Picture>) -> Result<(), Failed> {
        self.masks(|masks, ready| masks.finish(ready));
        let mut decoded = Vec::new();
        let result = self.pictures.finish(&mut decoded);
        self.waiting.extend(decoded);
        // Those that have not come by now never will.
        self.expected.clear();
        self.join(out);
        self.ready.clear();
        result
    }

    fn flush(&mut self) {
        self.pictures.flush();
        if let Some(masks) = &mut self.masks {
            masks.flush();
        }
        self.waiting.clear();
        self.expected.clear();
        self.ready.clear();
    }
}

pub fn audio(track: &Track) -> Result<Box<dyn AudioDecoder>, Failed> {
    if track.codec == Codec::Pcm {
        return Ok(Box::new(Pcm { channels: track.channels, rate: track.sample_rate }));
    }
    match remote::host() {
        Some(host) => host.audio(track),
        None => audio_here(track),
    }
}

pub fn audio_here(track: &Track) -> Result<Box<dyn AudioDecoder>, Failed> {
    if track.codec == Codec::Opus && (track.live || !system::supports(Codec::Opus)) {
        return Ok(Box::new(crate::opus::Decoder::new(track)?));
    }
    system::audio(track)
}

/// We bring the decoders for these.
fn is_always_there(codec: Codec) -> bool {
    matches!(codec, Codec::Pcm | Codec::Vp8 | Codec::Opus)
}

/// Whether there is a decoder for this.
pub fn supports(codec: Codec) -> bool {
    is_always_there(codec) || match remote::supported() {
        Some(codecs) => codecs.contains(&codec),
        None => supports_here(codec),
    }
}

/// What the graphics card decodes. The answer is kept, so for a page it stays the same after the
/// settings have changed.
pub fn abilities() -> Vec<Ability> {
    static ANSWER: OnceLock<Vec<Ability>> = OnceLock::new();
    ANSWER
        .get_or_init(|| match remote::host() {
            Some(host) => host.abilities(),
            None => crate::support::common_sizes(&abilities_here()),
        })
        .clone()
}

/// What the graphics card decodes in this process, or nothing if it must not.
pub fn abilities_here() -> Vec<Ability> {
    if hardware_decoding() { system::abilities() } else { Vec::new() }
}

/// Opens the graphics card. Returns whether it is there and decodes anything.
#[cfg(target_os = "linux")]
pub fn prepare_card() -> bool {
    hardware_decoding() && card::get().is_some()
}

/// Loads what the decoders are made of.
pub fn prepare() {
    #[cfg(not(any(windows, target_os = "macos")))]
    ffmpeg::prepare();
}

/// A decoder from Microsoft's store: its library, and the name of its class.
#[derive(Clone, Deserialize, Serialize)]
pub struct FromStore {
    pub library: String,
    pub class: String,
}

/// Windows does not list those decoders in a locked-in process, but they work there. So the browser
/// looks for them, without loading any.
#[cfg_attr(not(windows), expect(unused_variables))]
pub fn list_store(codec: Codec) -> Vec<FromStore> {
    #[cfg(windows)]
    return media_foundation::list_store(codec);
    #[cfg(not(windows))]
    Vec::new()
}

/// Decoders that this process can use from now on, as the browser has found them.
#[cfg_attr(not(windows), expect(unused_variables))]
pub fn use_store(codec: Codec, found: Vec<FromStore>) {
    #[cfg(windows)]
    media_foundation::use_store(codec, found);
}

/// The same for this process. The answer is kept, as finding it out can mean to make a decoder.
pub fn supports_here(codec: Codec) -> bool {
    static ANSWERS: [OnceLock<bool>; 8] = [const { OnceLock::new() }; 8];
    is_always_there(codec) || *ANSWERS[codec as usize].get_or_init(|| system::supports(codec))
}

struct Pcm {
    channels: u32,
    rate: u32,
}

impl AudioDecoder for Pcm {
    fn decode(&mut self, sample: &Sample, out: &mut Sound) -> Result<(), Failed> {
        out.channels = self.channels;
        out.rate = self.rate;
        out.samples.clear();
        out.samples.extend(
            sample
                .data
                .chunks_exact(4)
                .map(|bytes| f32::from_ne_bytes(bytes.try_into().unwrap())),
        );
        Ok(())
    }

    fn flush(&mut self) {}
}

/// The parameter sets in an `avcC` box, and how many bytes the length of each unit has.
#[cfg(any(windows, target_os = "macos", test))]
pub fn avc_sets(avcc: &[u8]) -> Option<(Vec<Vec<u8>>, usize)> {
    let mut sets = Vec::new();
    let length = usize::from(avcc.get(4)? & 3) + 1;
    let mut rest = avcc.get(5..)?;
    for mask in [0x1f, 0xff] {
        let (count, mut data) = rest.split_first()?;
        for _ in 0..count & mask {
            let size = usize::from(u16::from_be_bytes(data.get(..2)?.try_into().unwrap()));
            sets.push(data.get(2..2 + size)?.to_vec());
            data = &data[2 + size..];
        }
        rest = data;
    }
    Some((sets, length))
}

/// The same for an `hvcC` box, for HEVC. It can also have other units that belong to the start.
#[cfg(any(windows, target_os = "macos", test))]
pub fn hevc_sets(hvcc: &[u8]) -> Option<(Vec<Vec<u8>>, usize)> {
    let mut sets = Vec::new();
    let length = usize::from(hvcc.get(21)? & 3) + 1;
    let mut reader = Reader(hvcc.get(22..)?);
    for _ in 0..reader.u8().ok()? {
        reader.u8().ok()?;
        for _ in 0..reader.u16().ok()? {
            let size = reader.u16().ok()?;
            sets.push(reader.take(size.into()).ok()?.to_vec());
        }
    }
    Some((sets, length))
}

/// The sets of either with start codes, as some decoders want them.
#[cfg(windows)]
pub fn start_config(codec: Codec, config: &[u8]) -> Option<(Vec<u8>, usize)> {
    let (sets, length) =
        if codec == Codec::Hevc { hevc_sets(config)? } else { avc_sets(config)? };
    Some((sets.iter().flat_map(|set| [&[0, 0, 0, 1], &set[..]].concat()).collect(), length))
}

/// Puts start codes in place of the lengths before each unit.
#[cfg(windows)]
pub fn avc_units(data: &[u8], length: usize, out: &mut Vec<u8>) {
    let mut rest = data;
    while rest.len() > length {
        let size = rest[..length].iter().fold(0usize, |size, byte| size << 8 | usize::from(*byte));
        rest = &rest[length..];
        let unit = &rest[..size.min(rest.len())];
        out.extend([0, 0, 0, 1]);
        out.extend(unit);
        rest = &rest[unit.len()..];
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::AtomicU32;
    use std::sync::{Mutex, MutexGuard};

    use servo_base::generic_channel::GenericSharedMemoryPool;

    use super::*;
    use crate::demux::{Piece, StreamParser};
    use crate::format::Kind;

    /// Keeps other tests that decode pictures waiting until the result is dropped. On virtual
    /// Macs, ending a decoder for VP9 stops all others in the chip for two seconds. What they
    /// decode then is sometimes called bad data, and there may be no decoder for VP9 afterwards.
    pub fn alone() -> MutexGuard<'static, ()> {
        static ALONE: Mutex<()> = Mutex::new(());
        ALONE.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// The only track of a file with fragments, and its samples.
    pub fn parts(file: &'static [u8]) -> (Track, Vec<Sample>) {
        let mut parser = StreamParser::Mp4(Default::default());
        let mut pieces = Vec::new();
        parser.push(bytes::Bytes::from_static(file), &mut pieces).unwrap();
        let mut pieces = pieces.into_iter();
        let Some(Piece::Start { mut tracks, .. }) = pieces.next() else {
            panic!("no start");
        };
        let samples = pieces.map(|piece| match piece {
            Piece::Sample(_, sample) => sample,
            _ => panic!("another start"),
        });
        (tracks.remove(0), samples.collect())
    }

    /// Instead of the usual number of threads, if it is not zero.
    pub static THREADS: AtomicU32 = AtomicU32::new(0);

    /// How many samples a decoder on the processor takes before it gives the first picture.
    fn held_back() -> usize {
        let (track, samples) = parts(include_bytes!("../../tests/files/large.frag.mp4"));
        let mut decoder = video(&track, true).unwrap();
        let mut pictures = Vec::new();
        let first = samples.iter().position(|sample| {
            decoder.decode(sample, &mut pictures).unwrap();
            !pictures.is_empty()
        });
        first.unwrap_or(samples.len())
    }

    /// After a jump, a page may append little and wait for the first picture before it goes on. On
    /// computers with many processors, Windows took more than there was: 39 with 32 threads. With two it
    /// takes 16 to 18, FFmpeg takes 3.
    #[test]
    fn few_pictures_are_held_back() {
        let _alone = alone();
        if !supports(Codec::H264) {
            return println!("No decoder for H.264 here");
        }
        let usual = held_back();
        println!("usual: {usual}");
        for count in [2, 8, 32] {
            THREADS.store(count, Ordering::Relaxed);
            println!("{count} threads: {}", held_back());
        }
        THREADS.store(0, Ordering::Relaxed);
        assert!(usual <= 26, "{usual} pictures are held back");
    }

    /// Every codec there is a file for, without the player around the decoders.
    #[test]
    fn memory_of_pictures_is_used_again() {
        let mut pool = GenericSharedMemoryPool::default();
        let mut next = |value: u8| {
            pool.filled(9000, |bytes| {
                bytes.fill(value);
                Ok::<_, ()>(())
            })
            .unwrap()
        };
        let first = next(1);
        let start = first.as_ptr();
        // While somebody still looks at a picture, the next one goes elsewhere.
        let second = next(2);
        assert_ne!(second.as_ptr(), start);
        assert!(first.iter().all(|byte| *byte == 1));
        drop(first);
        let third = next(3);
        assert_eq!(third.as_ptr(), start);
        assert!(second.iter().all(|byte| *byte == 2));
        assert!(third.iter().all(|byte| *byte == 3));
    }

    #[test]
    fn small_files() {
        let _alone = alone();
        let mp4 = || StreamParser::Mp4(Default::default());
        let files: [(StreamParser, &[u8]); 4] = [
            (mp4(), include_bytes!("../../tests/files/hevc.frag.mp4")),
            (mp4(), include_bytes!("../../tests/files/video.frag.mp4")),
            (mp4(), include_bytes!("../../tests/files/audio.frag.mp4")),
            (StreamParser::WebM(Default::default()), include_bytes!("../../tests/files/both.webm")),
        ];
        for (mut parser, data) in files {
            let mut pieces = Vec::new();
            parser.push(bytes::Bytes::from_static(data), &mut pieces).unwrap();
            if let StreamParser::WebM(stream) = &mut parser {
                stream.finish(&mut pieces);
            }
            let Piece::Start { tracks, .. } = pieces.remove(0) else {
                panic!("no start");
            };
            for track in tracks {
                if !supports(track.codec) {
                    println!("No decoder for {:?} here", track.codec);
                    // Not every Mac and Windows has this one.
                    assert!(matches!(track.codec, Codec::Vp9 | Codec::Hevc));
                    continue;
                }
                let samples: Vec<&Sample> = pieces
                    .iter()
                    .filter_map(|piece| match piece {
                        Piece::Sample(id, sample) if *id == track.id => Some(sample),
                        _ => None,
                    })
                    .collect();
                match track.codec.kind() {
                    Kind::Video => {
                        check_pictures(&track, &samples, false);
                        check_pictures(&track, &samples, true);
                    },
                    Kind::Audio => check_sound(&track, &samples),
                }
            }
        }
    }

    /// These are not said to be supported, but files with them are there, and play.
    #[test]
    #[cfg(target_os = "linux")]
    fn ten_bits() {
        let _alone = alone();
        let (track, samples) = parts(include_bytes!("../../tests/files/ten-bits.frag.mp4"));
        if !supports(track.codec) {
            return println!("No decoder for {:?} here", track.codec);
        }
        check_pictures(&track, &samples.iter().collect::<Vec<_>>(), false);
    }

    #[test]
    fn see_through() {
        let _alone = alone();
        let mut parser = StreamParser::WebM(Default::default());
        let mut pieces = Vec::new();
        let data = include_bytes!("../../tests/files/alpha.webm");
        parser.push(bytes::Bytes::from_static(data), &mut pieces).unwrap();
        if let StreamParser::WebM(stream) = &mut parser {
            stream.finish(&mut pieces);
        }
        let Piece::Start { tracks, .. } = pieces.remove(0) else {
            panic!("no start");
        };
        assert!(tracks[0].alpha);
        if !supports(Codec::Vp9) {
            return println!("No decoder for VP9 here");
        }
        let mut decoder = video(&tracks[0], false).unwrap();
        for _ in 0..2 {
            let mut pictures = Vec::new();
            for piece in &pieces {
                let Piece::Sample(_, sample) = piece else {
                    panic!("another start");
                };
                assert!(sample.alpha.is_some());
                decoder.decode(sample, &mut pictures).unwrap();
            }
            decoder.finish(&mut pictures).unwrap();
            assert_eq!(pictures.len(), 10);
            assert!(pictures.is_sorted_by_key(|picture| picture.pts));
            for picture in &pictures {
                let alpha = picture.alpha.as_ref().unwrap();
                assert_eq!(alpha.len(), 128 * 72);
                for (x, wanted) in [(16, 255u8), (48, 128), (100, 0)] {
                    let value = alpha[30 * 128 + x];
                    assert!(value.abs_diff(wanted) <= 6, "{value} at {x}");
                }
            }
            decoder.flush();
        }
    }

    fn check_pictures(track: &Track, samples: &[&Sample], by_processor: bool) {
        let codec = track.codec;
        let mut decoder = video(track, by_processor).unwrap();
        let mut times: Vec<Micros> = samples.iter().map(|sample| sample.pts).collect();
        times.sort();
        // The second time after a jump back in the middle.
        for count in [samples.len() / 2, samples.len()] {
            let mut pictures = Vec::new();
            for sample in &samples[..count] {
                decoder.decode(sample, &mut pictures).unwrap();
            }
            if count < samples.len() {
                decoder.flush();
                continue;
            }
            decoder.finish(&mut pictures).unwrap();
            let shown: Vec<Micros> = pictures.iter().map(|picture| picture.pts).collect();
            assert_eq!(shown, times, "{codec:?}");
            for picture in &pictures {
                let (width, height) = (picture.width, picture.height);
                assert_eq!((width, height), (320, 180), "{codec:?}");
                assert_eq!(picture.pixels.len(), picture_size(width, height));
                assert!(!picture.color.full_range);
                // There is a red stripe, with something that moves in front of it.
                let middle = |start: usize, pitch: usize, lines: usize| {
                    let mut values: Vec<u8> =
                        (0..lines).map(|line| picture.pixels[start + line * pitch]).collect();
                    values.sort();
                    values[lines / 2]
                };
                let bright = middle(40 * 320 + 20, 320, 140);
                let colors = (180 + 20) * 320 + 20;
                let (blue, red) = (middle(colors, 320, 70), middle(colors + 1, 320, 70));
                let near = |value: u8, wanted: u8| value.abs_diff(wanted) <= 6;
                assert!(
                    near(bright, 81) && near(blue, 90) && near(red, 240),
                    "{codec:?}: {bright} {blue} {red}"
                );
            }
        }
    }

    fn check_sound(track: &Track, samples: &[&Sample]) {
        let codec = track.codec;
        let mut decoder = audio(track).unwrap();
        let mut sound = Sound::default();
        let mut frames = 0;
        let mut loudest = 0f32;
        for sample in samples {
            decoder.decode(sample, &mut sound).unwrap();
            assert_eq!(sound.samples.len() % sound.channels.max(1) as usize, 0);
            frames += sound.samples.len() / sound.channels.max(1) as usize;
            loudest = sound.samples.iter().fold(loudest, |loudest, value| loudest.max(value.abs()));
        }
        let length = frames as f64 / f64::from(sound.rate);
        assert!((5.8..6.2).contains(&length), "{codec:?}: {length} seconds");
        assert!((0.05..1.5).contains(&loudest), "{codec:?}: {loudest}");
    }
}
