//! Decoders. On Windows and macOS they are those of the system.

#[cfg(target_os = "macos")]
mod apple;
#[cfg(any(target_os = "macos", test))]
mod avc;
#[cfg(not(any(windows, target_os = "macos")))]
mod ffmpeg;
#[cfg(windows)]
mod media_foundation;

use std::collections::VecDeque;
use std::sync::OnceLock;

#[cfg(target_os = "macos")]
use apple as system;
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
    fn flush(&mut self);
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
    system::video(track, by_processor)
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
    system::audio(track)
}

/// Whether there is a decoder for this. The answer is kept.
pub fn supports(codec: Codec) -> bool {
    static ANSWERS: [OnceLock<bool>; 7] = [const { OnceLock::new() }; 7];
    codec == Codec::Pcm
        || *ANSWERS[codec as usize].get_or_init(|| match remote::host() {
            Some(host) => host.supports(codec),
            None => supports_here(codec),
        })
}

/// Sanderling: cache local codec support probes in-process so repeated host-side queries
/// never re-probe system decoders.
pub fn supports_here(codec: Codec) -> bool {
    static ANSWERS: [OnceLock<bool>; 7] = [const { OnceLock::new() }; 7];
    codec == Codec::Pcm || *ANSWERS[codec as usize].get_or_init(|| system::supports(codec))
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

/// The same with start codes, as some decoders want them.
#[cfg(windows)]
pub fn avc_config(avcc: &[u8]) -> Option<(Vec<u8>, usize)> {
    let (sets, length) = avc_sets(avcc)?;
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
        let files: [(StreamParser, &[u8]); 3] = [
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
                    assert_eq!(track.codec, Codec::Vp9);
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
