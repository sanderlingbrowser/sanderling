//! Decodes calls. What comes in is what was in the network's packets, without a file around it, and
//! each picture comes out at once.

use std::collections::VecDeque;

use bytes::{BufMut, Bytes, BytesMut};

use super::{AudioDecoder, Failed, Picture, Sound, VideoDecoder, avc};
use crate::format::{Codec, Micros, Sample, Track};

fn track(codec: Codec, config: Bytes, (width, height): (u32, u32), channels: u32) -> Track {
    let sample_rate = 48_000;
    Track { id: 0, codec, config, width, height, sample_rate, channels, alpha: false, live: true }
}

/// Decodes the video of a call.
pub struct LiveVideo {
    codec: Codec,
    by_processor: bool,
    /// None until the next key picture.
    decoder: Option<Box<dyn VideoDecoder>>,
    /// For H.264: the parameter sets, sorted, and whether the decoder has these.
    sets: Vec<Bytes>,
    changed: bool,
    /// The times of pictures that have not come out yet.
    waiting: VecDeque<Micros>,
}

const MOST_WAITING: usize = 32;

/// The standard allows this many.
const MOST_SEQUENCES: u32 = 32;
const MOST_PICTURES: u32 = 256;

impl LiveVideo {
    /// For VP8, VP9 and H.264. Uses the graphics card if it can, unless `by_processor` is set.
    pub fn new(codec: Codec, by_processor: bool) -> Result<Self, Failed> {
        if !matches!(codec, Codec::H264 | Codec::Vp8 | Codec::Vp9) || !super::supports(codec) {
            return Err(Failed(format!("no decoder for calls in {codec:?}")));
        }
        Ok(Self { codec, by_processor, decoder: None, sets: Vec::new(), changed: false, waiting: VecDeque::new() })
    }

    /// Takes everything that belongs to one picture: a frame of VP8 or VP9, or the units of H.264
    /// with start codes. After an error, everything is refused until the next key picture, for
    /// which the sender should be asked.
    pub fn decode(
        &mut self,
        data: &Bytes,
        pts: Micros,
        out: &mut Vec<Picture>,
    ) -> Result<(), Failed> {
        let result = self.try_decode(data, pts, out);
        if result.is_err() && self.decoder.take().is_some() {
            // It may have been the graphics card.
            self.by_processor = true;
        }
        result
    }

    fn try_decode(
        &mut self,
        data: &Bytes,
        pts: Micros,
        out: &mut Vec<Picture>,
    ) -> Result<(), Failed> {
        let (data, key) = match self.codec {
            Codec::H264 => self.units(data)?,
            Codec::Vp8 => (data.clone(), data.first().is_some_and(|first| first & 1 == 0)),
            // Two bits that are always the same, profile 0, a new picture, a key picture.
            _ => {
                (data.clone(), data.first().is_some_and(|first| first & 0b1111_1100 == 0b1000_0000))
            },
        };
        if data.is_empty() {
            // Only had parameters.
            return Ok(());
        }
        if key && (self.decoder.is_none() || self.changed) {
            self.decoder = None;
            self.waiting.clear();
            let (config, size) = match self.codec {
                Codec::H264 => self.config()?,
                _ => (Bytes::new(), (0, 0)),
            };
            self.decoder =
                Some(super::video(&track(self.codec, config, size, 0), self.by_processor)?);
            self.changed = false;
        }
        let Some(decoder) = &mut self.decoder else {
            return Err(Failed("no key picture yet".into()));
        };
        if self.waiting.len() >= MOST_WAITING {
            self.waiting.pop_front();
        }
        self.waiting.push_back(pts);
        let before = out.len();
        let result = decoder.decode(&Sample { pts, duration: 0, key, data, alpha: None }, out);
        for picture in &mut out[before..] {
            picture.pts = time_of(&mut self.waiting, picture.pts);
        }
        result
    }

    /// Keeps the parameter sets, and returns the other units, each with its length before it, and
    /// whether they are a key picture.
    fn units(&mut self, data: &[u8]) -> Result<(Bytes, bool), Failed> {
        let mut rest = BytesMut::with_capacity(data.len() + 64);
        let mut key = false;
        for unit in start_codes(data) {
            let kind = avc::kind(unit);
            if !matches!(kind, avc::SEQUENCE | avc::PICTURES) {
                key |= kind == avc::START;
                rest.put_u32(unit.len() as u32);
                rest.put_slice(unit);
                continue;
            }
            let id = avc::id(unit);
            let most = if kind == avc::SEQUENCE { MOST_SEQUENCES } else { MOST_PICTURES };
            if id >= most || unit.len() < 4 || unit.len() > usize::from(u16::MAX) {
                return Err(Failed("damaged H.264 parameters".into()));
            }
            // First those of sequences.
            let name = |set: &[u8]| (avc::kind(set), avc::id(set));
            match self.sets.binary_search_by_key(&(kind, id), |set| name(set)) {
                Ok(at) if self.sets[at] == unit => continue,
                Ok(at) => self.sets[at] = Bytes::copy_from_slice(unit),
                Err(at) => self.sets.insert(at, Bytes::copy_from_slice(unit)),
            }
            self.changed = true;
        }
        Ok((rest.freeze(), key))
    }

    /// The parameter sets as in a file, and the size of the pictures.
    fn config(&self) -> Result<(Bytes, (u32, u32)), Failed> {
        let count = self.sets.partition_point(|set| avc::kind(set) == avc::SEQUENCE);
        let (sequences, pictures) = self.sets.split_at(count);
        // The counts have five and eight bits.
        if sequences.is_empty()
            || pictures.is_empty()
            || sequences.len() > 31
            || pictures.len() > 255
        {
            return Err(Failed("H.264 without parameters".into()));
        }
        let sizes = sequences.iter().map(|set| avc::size(set)).collect::<Option<Vec<_>>>();
        let size = sizes.and_then(|sizes| sizes.into_iter().max());
        let size = size.ok_or_else(|| Failed("damaged H.264 parameters".into()))?;
        let mut config =
            BytesMut::from(&[1, sequences[0][1], sequences[0][2], sequences[0][3], 0xff][..]);
        for (mask, sets) in [(0xe0, sequences), (0, pictures)] {
            config.put_u8(mask | sets.len() as u8);
            for set in sets {
                config.put_u16(set.len() as u16);
                config.put_slice(set);
            }
        }
        Ok((config.freeze(), size))
    }
}

/// The time of a picture that comes out of a decoder or an encoder, which has these left. The one of
/// Windows sometimes says that its first picture has the time 0. In calls, nothing changes places.
pub fn time_of(waiting: &mut VecDeque<Micros>, said: Micros) -> Micros {
    match waiting.iter().position(|time| *time == said) {
        Some(place) => {
            waiting.drain(..=place);
            said
        },
        None => waiting.pop_front().unwrap_or(said),
    }
}

/// The units between start codes.
pub fn start_codes(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    /// Where the next start code is.
    fn next(data: &[u8]) -> usize {
        data.windows(3).position(|bytes| bytes == [0, 0, 1]).unwrap_or(data.len())
    }

    let mut rest = data.get(next(data) + 3..).unwrap_or(&[]);
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = next(rest);
        let unit = &rest[..end];
        rest = rest.get(end + 3..).unwrap_or(&[]);
        // Zeros can follow, and longer start codes begin with one.
        let length = unit.iter().rposition(|byte| *byte != 0).map_or(0, |at| at + 1);
        Some(&unit[..length])
    })
    .filter(|unit| !unit.is_empty())
}

/// Decodes the sound of a call, which is in Opus.
pub struct LiveAudio(Box<dyn AudioDecoder>);

impl LiveAudio {
    /// Gives one or two channels, whatever the packets have, at 48 kHz.
    pub fn new(channels: u32) -> Result<Self, Failed> {
        if !(1..=2).contains(&channels) {
            return Err(Failed(format!("a call with {channels} channels")));
        }
        Ok(Self(super::audio(&track(Codec::Opus, Bytes::new(), (0, 0), channels))?))
    }

    /// Replaces `out` with the sound of a packet.
    pub fn decode(&mut self, data: &Bytes, out: &mut Sound) -> Result<(), Failed> {
        self.0.decode(
            &Sample { pts: 0, duration: 0, key: true, data: data.clone(), alpha: None },
            out,
        )
    }

    /// Replaces `out` with a guess at packets that did not come, of at most 120 ms. If the packet
    /// after the gap is there already, it may know better. It still has to be decoded afterwards.
    pub fn conceal(
        &mut self,
        missing: Micros,
        next: Option<&Bytes>,
        out: &mut Sound,
    ) -> Result<(), Failed> {
        self.0.conceal(missing, next, out)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::decode::tests::alone;
    use crate::demux::{Piece, StreamParser};
    use crate::encode::{
        AudioSettings, Layout, PACKET, RawPicture, VideoSettings, audio_encoder, can_encode,
        video_encoder,
    };

    /// The frames in a file as `vpxenc` writes it.
    fn frames(file: &'static [u8]) -> Vec<Bytes> {
        let mut rest = &file[32..];
        let mut frames = Vec::new();
        while let Some((head, data)) = rest.split_at_checked(12) {
            let length = u32::from_le_bytes(head[..4].try_into().unwrap()) as usize;
            frames.push(Bytes::from_static(&data[..length]));
            rest = &data[length..];
        }
        frames
    }

    /// Made with libvpx, whose own pictures have these sums. Other kinds of filters, eight parts,
    /// frames that are not shown, and sizes that do not fill the blocks.
    #[test]
    fn vp8_is_exact() {
        macro_rules! file {
            ($name:literal) => {
                frames(include_bytes!(concat!("../../tests/streams/vp8-", $name, ".ivf")))
            };
        }
        for (frames, size, count, wanted) in [
            (file!("calls"), (160, 144), 24, 0x01bc_9b01_6a7a_8d92u64),
            (file!("hidden"), (175, 143), 30, 0x4b82_9e86_b259_e5b8),
            (file!("profile1"), (97, 65), 24, 0xf5c9_453b_e701_4d64),
            (file!("profile2"), (98, 63), 24, 0xcad0_7620_40f8_7c33),
            (file!("profile3"), (101, 67), 24, 0xdab6_af91_8fc6_c79f),
        ] {
            let mut decoder = LiveVideo::new(Codec::Vp8, true).unwrap();
            let mut pictures = Vec::new();
            for (at, frame) in frames.iter().enumerate() {
                decoder.decode(frame, at as i64, &mut pictures).unwrap();
            }
            assert_eq!(pictures.len(), count);
            let mut sum = 0xcbf2_9ce4_8422_2325u64;
            for picture in &pictures {
                assert_eq!((picture.width, picture.height), size);
                for byte in picture.pixels.iter() {
                    sum = (sum ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
                }
            }
            assert_eq!(sum, wanted, "{size:?}");
        }
    }

    #[test]
    fn vp9_comes_at_once() {
        let _alone = alone();
        if !super::super::supports(Codec::Vp9) {
            return println!("No decoder for VP9 here");
        }
        let mut parser = StreamParser::WebM(Default::default());
        let mut pieces = Vec::new();
        let data = include_bytes!("../../tests/files/both.webm");
        parser.push(Bytes::from_static(data), &mut pieces).unwrap();
        let Piece::Start { tracks, .. } = pieces.remove(0) else {
            panic!("no start");
        };
        let video = tracks.iter().find(|track| track.codec == Codec::Vp9).unwrap().id;
        let mut decoder = LiveVideo::new(Codec::Vp9, true).unwrap();
        let mut count = 0;
        for piece in pieces {
            if let Piece::Sample(id, sample) = piece
                && id == video
            {
                let mut pictures = Vec::new();
                decoder.decode(&sample.data, sample.pts, &mut pictures).unwrap();
                assert_eq!(pictures.len(), 1);
                assert_eq!(pictures[0].pts, sample.pts);
                count += 1;
            }
        }
        assert!(count > 20);
    }

    #[test]
    fn units() {
        let data =
            [9, 0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 0, 0, 1, 0, 0, 1, 0x65, 0, 3, 0];
        let units: Vec<&[u8]> = start_codes(&data).collect();
        assert_eq!(units, [&[0x67, 1][..], &[0x68, 2], &[0x65, 0, 3]]);
        for empty in [&[][..], &[0, 0], &[0, 0, 1], &[1, 2, 3, 4], &[0, 0, 1, 0, 0, 1]] {
            assert_eq!(start_codes(empty).count(), 0);
        }
    }

    #[test]
    fn times_without_leaps() {
        let mut waiting = VecDeque::from([10, 20, 30, 40, 50]);
        assert_eq!(time_of(&mut waiting, 0), 10);
        assert_eq!(time_of(&mut waiting, 30), 30, "one got lost");
        assert_eq!(time_of(&mut waiting, 40), 40);
        assert_eq!(time_of(&mut waiting, 0), 50);
        assert_eq!(time_of(&mut waiting, 60), 60);
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 8) as usize % limit
        }

        fn damage(&mut self, from: &[Bytes]) -> Bytes {
            let mut data = from[self.below(from.len())].to_vec();
            match self.below(5) {
                0 => data.truncate(self.below(data.len() + 1)),
                1 => data = (0..self.below(200)).map(|_| self.below(256) as u8).collect(),
                // Headers are at the start.
                2 if !data.is_empty() => {
                    let at = self.below(data.len().min(40));
                    data[at] = self.below(256) as u8;
                },
                3 if !data.is_empty() => {
                    for _ in 0..1 + self.below(8) {
                        let at = self.below(data.len());
                        data[at] = self.below(256) as u8;
                    }
                },
                _ => {},
            }
            data.into()
        }
    }

    fn encoded(codec: Codec) -> Vec<Bytes> {
        let settings = VideoSettings {
            codec,
            bitrate: 300_000,
            frame_rate: 30,
            scale_down: 1.0,
            by_processor: true,
        };
        let mut encoder = video_encoder(&settings).unwrap();
        let mut out = Vec::new();
        for at in 0..40u32 {
            let pixels = (0..160 * 120 * 4u32).map(|value| (value / 97 * at) as u8).collect();
            let pixels = servo_base::generic_channel::GenericSharedMemory::from_vec(pixels);
            let layout = Layout::Bgra;
            let raw =
                RawPicture { pts: i64::from(at) * 33_000, width: 160, height: 120, layout, pixels };
            encoder.encode(&raw, at % 10 == 0, &mut out).unwrap();
        }
        out.into_iter().map(|picture| picture.data).collect()
    }

    /// Anybody can send anything in a call. It must end in errors at most, and a good key picture
    /// has to work again afterwards.
    #[test]
    fn damaged_video() {
        let _alone = alone();
        let mut random = Random(0x5eed);
        let mut sources = vec![
            (Codec::Vp8, frames(include_bytes!("../../tests/streams/vp8-hidden.ivf"))),
            (Codec::Vp8, frames(include_bytes!("../../tests/streams/vp8-profile3.ivf"))),
            (Codec::Vp8, encoded(Codec::Vp8)),
        ];
        if can_encode(Codec::H264) {
            sources.push((Codec::H264, encoded(Codec::H264)));
        }
        for (codec, frames) in sources {
            let mut decoder = LiveVideo::new(codec, true).unwrap();
            let (mut good, mut bad, mut slowest) = (0, 0, 0.0f64);
            for at in 0..1500 {
                let frame = match at % 25 {
                    0 => frames[0].clone(),
                    _ => random.damage(&frames),
                };
                let mut pictures = Vec::new();
                let start = Instant::now();
                let result = decoder.decode(&frame, at, &mut pictures);
                slowest = slowest.max(start.elapsed().as_secs_f64());
                assert!(pictures.len() <= 2);
                if at % 25 == 0 {
                    assert!(result.is_ok() && pictures.len() == 1, "{codec:?}: {result:?}");
                }
                *(if result.is_ok() { &mut good } else { &mut bad }) += 1;
            }
            println!("{codec:?}: {good} taken, {bad} refused, slowest {:.0} ms", slowest * 1e3);
            assert!(good > 60 && bad > 60);
        }
    }

    /// Ten bytes must not take gigabytes.
    #[test]
    fn huge_pictures() {
        let mut frame = include_bytes!("../../tests/streams/vp8-calls.ivf")[44..5000].to_vec();
        frame[6..10].fill(0xff);
        let mut decoder = LiveVideo::new(Codec::Vp8, true).unwrap();
        assert!(decoder.decode(&frame.into(), 0, &mut Vec::new()).is_err());
    }

    #[test]
    fn damaged_sound() {
        let mut random = Random(0x0b5);
        for channels in [1, 2] {
            for bitrate in [12_000, 24_000, 96_000] {
                let settings = AudioSettings {
                    channels,
                    bitrate,
                    speech: channels == 1,
                    fec: true,
                    loss: 10,
                    dtx: false,
                };
                let mut encoder = audio_encoder(&settings).unwrap();
                let mut packet = |at: usize| {
                    let wave = |at: usize| ((at * at / 5000) as f32 / 40.0).sin() * 0.5;
                    let part = (at * PACKET..(at + 1) * PACKET).map(wave);
                    let part: Vec<f32> = part.flat_map(|v| vec![v; channels as usize]).collect();
                    encoder.encode(&part).unwrap().unwrap()
                };
                let packets: Vec<Bytes> = (0..30).map(&mut packet).collect();
                // Another number of channels than what is sent.
                for wanted in [1, 2] {
                    let mut decoder = LiveAudio::new(wanted).unwrap();
                    let mut sound = Sound::default();
                    for _ in 0..700 {
                        let data = random.damage(&packets);
                        let missing = random.below(200_000) as i64;
                        let _ = match random.below(4) {
                            0 => decoder.conceal(missing, Some(&data), &mut sound),
                            1 => decoder.conceal(missing, None, &mut sound),
                            _ => decoder.decode(&data, &mut sound),
                        };
                        assert!(sound.samples.len() <= 5760 * wanted as usize);
                        assert!(sound.samples.iter().all(|value| value.abs() <= 1.0));
                    }
                }
            }
        }
    }
}
