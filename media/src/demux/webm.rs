//! WebM, read from the start to the end, or from one of its clusters.

use bytes::Bytes;

use super::{Pending, Piece};
use crate::format::{Codec, Invalid, Kind, Micros, Parsed, Reader, Sample, Track};
use crate::protection::PROTECTED;

const EBML: u32 = 0x1a45_dfa3;
const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_a966;
const TRACKS: u32 = 0x1654_ae6b;
const CLUSTER: u32 = 0x1f43_b675;
const CUES: u32 = 0x1c53_bb6b;
const SEEK_HEAD: u32 = 0x114d_9b74;
const CLUSTER_TIME: u32 = 0xe7;
const SIMPLE_BLOCK: u32 = 0xa3;
const BLOCK_GROUP: u32 = 0xa0;

const LARGEST: u64 = 64 << 20;

/// The id and size of an element, and how long the two are. A size of `None` is not known.
type Header = (u32, Option<u64>, usize);

fn header(data: &[u8]) -> Parsed<Option<Header>> {
    let Some(&first) = data.first() else {
        return Ok(None);
    };
    let id_length = first.leading_zeros() as usize + 1;
    if id_length > 4 {
        return Err(Invalid("not WebM"));
    }
    let Some(&first) = data.get(id_length) else {
        return Ok(None);
    };
    let size_length = first.leading_zeros() as usize + 1;
    if size_length > 8 {
        return Err(Invalid("size of an element is too long"));
    }
    let length = id_length + size_length;
    if data.len() < length {
        return Ok(None);
    }
    let mut reader = Reader(data);
    let id = reader.number(id_length)? as u32;
    let mask = (1 << (7 * size_length)) - 1;
    let size = reader.number(size_length)? & mask;
    Ok(Some((id, (size != mask).then_some(size), length)))
}

/// The elements directly in this one.
fn elements(mut data: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let (id, size, length) = header(data).ok()??;
        let size = size.map_or(data.len() - length, |size| size as usize);
        let content = data[length..].get(..size)?;
        data = &data[length + size..];
        Some((id, content))
    })
}

fn number(data: &[u8]) -> u64 {
    data.iter().take(8).fold(0, |value, byte| value << 8 | u64::from(*byte))
}

fn float(data: &[u8]) -> f64 {
    match data.len() {
        4 => f32::from_bits(number(data) as u32).into(),
        8 => f64::from_bits(number(data)),
        _ => 0.0,
    }
}

struct WebmTrack {
    track: Track,
    /// If the file says how long each sample is.
    duration: Option<Micros>,
    /// A sample that waits for the next one, which tells how long it is.
    held: Option<Sample>,
    last_duration: Micros,
}

pub struct Stream {
    pending: Pending,
    /// Where `pending` starts, counted from the start of the file.
    position: u64,
    skip: u64,
    /// In nanoseconds.
    timescale: u64,
    duration: Option<Micros>,
    tracks: Vec<WebmTrack>,
    in_cluster: bool,
    cluster_time: i64,
    cluster_end: Option<u64>,
    /// Where the content of the segment starts. Cues count from here.
    pub segment_start: u64,
    /// When a cluster starts and where it is in the file.
    pub cues: Vec<(Micros, u64)>,
    /// Where the cues are, if the file says so.
    pub cues_at: Option<u64>,
}

impl Default for Stream {
    fn default() -> Self {
        Self {
            pending: Pending::default(),
            position: 0,
            skip: 0,
            timescale: 1_000_000,
            duration: None,
            tracks: Vec::new(),
            in_cluster: false,
            cluster_time: 0,
            cluster_end: None,
            segment_start: 0,
            cues: Vec::new(),
            cues_at: None,
        }
    }
}

impl Stream {
    pub fn reset(&mut self) {
        self.pending.clear();
        self.skip = 0;
        self.in_cluster = false;
        self.cluster_end = None;
        self.tracks.iter_mut().for_each(|track| track.held = None);
    }

    /// The next bytes are from here, where an element starts.
    pub fn go_to(&mut self, position: u64) {
        self.reset();
        self.position = position;
    }

    pub fn in_segment(&self) -> bool {
        self.in_cluster || !self.pending.bytes().is_empty() || self.skip > 0
    }

    /// Nothing follows, so the last samples are as long as those before them.
    pub fn finish(&mut self, pieces: &mut Vec<Piece>) {
        self.in_cluster = false;
        self.cluster_end = None;
        for track in &mut self.tracks {
            if let Some(mut sample) = track.held.take() {
                sample.duration = track.last_duration;
                pieces.push(Piece::Sample(track.track.id, sample));
            }
        }
    }

    pub fn push(&mut self, data: Bytes, pieces: &mut Vec<Piece>) -> Parsed<()> {
        self.pending.push(data);
        loop {
            let skipped = self.skip.min(self.pending.bytes().len() as u64);
            self.take(skipped as usize);
            self.skip -= skipped;
            if self.in_cluster && self.cluster_end.is_some_and(|end| self.position >= end) {
                self.finish(pieces);
            }
            let Some((id, size, length)) = header(self.pending.bytes())? else {
                return Ok(());
            };
            match id {
                SEGMENT => {
                    self.take(length);
                    self.segment_start = self.position;
                    self.cues.clear();
                    continue;
                },
                CLUSTER => {
                    self.take(length);
                    // The first sample of this cluster tells how long the held ones are.
                    self.in_cluster = true;
                    self.cluster_end = size.map(|size| self.position + size);
                    continue;
                },
                EBML | INFO | TRACKS | CUES | SEEK_HEAD | CLUSTER_TIME | SIMPLE_BLOCK
                | BLOCK_GROUP => {},
                _ => {
                    let size = size.ok_or(Invalid("element without an end"))?;
                    self.skip = size + length as u64;
                    continue;
                },
            }
            let size = size.filter(|size| *size <= LARGEST).ok_or(Invalid("element is too large"))?;
            if self.pending.bytes().len() < length + size as usize {
                return Ok(());
            }
            let content = self.take(length + size as usize).slice(length..);
            match id {
                EBML => {
                    // Another stream may follow the one before.
                    self.finish(pieces);
                    self.timescale = 1_000_000;
                    self.duration = None;
                },
                INFO => {
                    let mut duration = 0.0;
                    for (id, content) in elements(&content) {
                        match id {
                            0x2a_d7b1 => self.timescale = number(content).max(1),
                            0x4489 => duration = float(content),
                            _ => {},
                        }
                    }
                    self.duration = (duration > 0.0)
                        .then(|| (duration * self.timescale as f64 / 1000.0) as Micros);
                },
                TRACKS => {
                    if elements(&content).any(|(id, entry)| id == 0xae && key(entry).is_some()) {
                        return Err(Invalid(PROTECTED));
                    }
                    self.tracks = elements(&content)
                        .filter(|(id, _)| *id == 0xae)
                        .filter_map(|(_, entry)| track(entry))
                        .collect();
                    pieces.push(Piece::Start {
                        tracks: self.tracks.iter().map(|track| track.track.clone()).collect(),
                        duration: self.duration,
                    });
                },
                CUES => self.read_cues(&content),
                SEEK_HEAD => {
                    for (_, seek) in elements(&content).filter(|(id, _)| *id == 0x4dbb) {
                        let part = |wanted| elements(seek).find(|(id, _)| *id == wanted);
                        if let (Some((_, id)), Some((_, position))) = (part(0x53ab), part(0x53ac))
                            && number(id) == u64::from(CUES)
                        {
                            self.cues_at = Some(self.segment_start.saturating_add(number(position)));
                        }
                    }
                },
                CLUSTER_TIME => self.cluster_time = number(&content) as i64,
                SIMPLE_BLOCK => self.block(content, None, None, None, pieces)?,
                _ => {
                    let mut block = None;
                    let mut duration = None;
                    let mut key = true;
                    let mut alpha = None;
                    for (id, part) in elements(&content) {
                        match id {
                            0xa1 => block = Some(content.slice_ref(part)),
                            0x9b => duration = Some(number(part) as i64),
                            0xfb => key = false,
                            0x75a1 => alpha = opacity(part).map(|part| content.slice_ref(part)),
                            _ => {},
                        }
                    }
                    if let Some(block) = block {
                        self.block(block, alpha, Some(key), duration, pieces)?;
                    }
                },
            }
        }
    }

    fn take(&mut self, count: usize) -> Bytes {
        self.position += count as u64;
        self.pending.take(count)
    }

    fn time(&self, ticks: i64) -> Micros {
        (i128::from(ticks) * i128::from(self.timescale) / 1000) as Micros
    }

    /// Reads the cues if they start here.
    pub fn read_cues_element(&mut self, data: &[u8]) {
        if let Some((CUES, content)) = elements(data).next() {
            self.read_cues(content);
        }
    }

    fn read_cues(&mut self, content: &[u8]) {
        let mut cues = Vec::new();
        for (_, point) in elements(content).filter(|(id, _)| *id == 0xbb) {
            let time = elements(point).find(|(id, _)| *id == 0xb3);
            let position = elements(point)
                .find(|(id, _)| *id == 0xb7)
                .and_then(|(_, positions)| elements(positions).find(|(id, _)| *id == 0xf1));
            if let (Some((_, time)), Some((_, position))) = (time, position) {
                cues.push((
                    self.time(number(time) as i64),
                    self.segment_start.saturating_add(number(position)),
                ));
            }
        }
        cues.sort_unstable();
        self.cues = cues;
    }

    fn block(
        &mut self,
        block: Bytes,
        alpha: Option<Bytes>,
        key: Option<bool>,
        duration: Option<i64>,
        pieces: &mut Vec<Piece>,
    ) -> Parsed<()> {
        let mut reader = Reader(&block);
        let length = reader.0.first().map_or(9, |first| first.leading_zeros() as usize + 1);
        if length > 8 {
            return Err(Invalid("block without a track"));
        }
        let id = reader.number(length)? & ((1 << (7 * length)) - 1);
        let ticks = i64::from(reader.u16()? as i16);
        let flags = reader.u8()?;
        let pts = self.time(self.cluster_time.saturating_add(ticks));
        let duration = duration.map(|duration| self.time(duration));
        let Some(track) = self.tracks.iter_mut().find(|track| u64::from(track.track.id) == id)
        else {
            return Ok(());
        };
        if flags & 6 != 0 {
            return Err(Invalid("several samples in one block"));
        }
        let data = block.slice(length + 3..);
        let duration = duration.or(track.duration).or_else(|| {
            (track.track.codec == Codec::Opus).then(|| opus_duration(&data))
        });
        let audio = track.track.codec.kind() == Kind::Audio;
        let sample = Sample {
            pts,
            duration: duration.unwrap_or(0),
            key: audio || key.unwrap_or(flags & 0x80 != 0),
            data,
            alpha: alpha.filter(|_| track.track.alpha),
        };
        if let Some(mut held) = track.held.take() {
            held.duration = pts.saturating_sub(held.pts);
            // After a jump, the time to the next sample says nothing.
            if held.duration <= 0 || held.duration > 1_000_000 {
                held.duration = track.last_duration;
            }
            track.last_duration = held.duration;
            pieces.push(Piece::Sample(track.track.id, held));
        }
        if duration.is_some() {
            pieces.push(Piece::Sample(track.track.id, sample));
        } else {
            track.held = Some(sample);
        }
        Ok(())
    }
}

/// The picture among the additions to a block that says how opaque its pixels are.
fn opacity(additions: &[u8]) -> Option<&[u8]> {
    elements(additions).filter(|(id, _)| *id == 0xa6).find_map(|(_, addition)| {
        let part = |wanted| elements(addition).find(|(id, _)| *id == wanted);
        let kind = part(0xee).map_or(1, |(_, kind)| number(kind));
        part(0xa5).filter(|_| kind == 1).map(|(_, data)| data)
    })
}

/// The key that a track needs, by its id.
fn key(entry: &[u8]) -> Option<&[u8]> {
    let find = |data, wanted| elements(data).find(|(id, _)| *id == wanted).map(|(_, inner)| inner);
    let encryption = find(find(find(entry, 0x6d80)?, 0x6240)?, 0x5035)?;
    Some(find(encryption, 0x47e2).unwrap_or_default())
}

/// The id of the key that a page has to ask for. None if none is needed.
pub fn protection(data: &[u8]) -> Option<Vec<u8>> {
    let (EBML, Some(size), length) = header(data).ok()?? else {
        return None;
    };
    let rest = data.get(length.checked_add(usize::try_from(size).ok()?)?..)?;
    let (SEGMENT, _, length) = header(rest).ok()?? else {
        return None;
    };
    // Most of the segment has not arrived yet.
    let (_, tracks) = elements(&rest[length..]).find(|(id, _)| *id == TRACKS)?;
    let mut entries = elements(tracks).filter(|(id, _)| *id == 0xae);
    entries.find_map(|(_, entry)| key(entry)).map(<[u8]>::to_vec)
}

fn track(entry: &[u8]) -> Option<WebmTrack> {
    let mut track = Track {
        id: 0,
        codec: Codec::Pcm,
        config: Bytes::new(),
        width: 0,
        height: 0,
        sample_rate: 48_000,
        channels: 2,
        alpha: false,
        live: false,
    };
    let mut known = false;
    let mut duration = None;
    for (id, content) in elements(entry) {
        match id {
            0xd7 => track.id = number(content) as u32,
            0x86 => {
                track.codec = match content.trim_ascii_end() {
                    b"V_VP8" => Codec::Vp8,
                    b"V_VP9" => Codec::Vp9,
                    b"V_AV1" => Codec::Av1,
                    b"V_MPEG4/ISO/AVC" => Codec::H264,
                    b"A_OPUS" => Codec::Opus,
                    b"A_AAC" => Codec::Aac,
                    _ => return None,
                };
                known = true;
            },
            0x63a2 => track.config = Bytes::copy_from_slice(content),
            0x23_e383 => duration = Some((number(content) / 1000) as Micros).filter(|time| *time > 0),
            0xe0 => {
                for (id, content) in elements(content) {
                    match id {
                        0xb0 => track.width = number(content) as u32,
                        0xba => track.height = number(content) as u32,
                        0x53c0 => track.alpha = number(content) == 1,
                        _ => {},
                    }
                }
            },
            0xe1 => {
                for (id, content) in elements(content) {
                    match id {
                        0xb5 => track.sample_rate = float(content) as u32,
                        0x9f => track.channels = number(content) as u32,
                        _ => {},
                    }
                }
            },
            // Packed.
            0x6d80 => return None,
            _ => {},
        }
    }
    if track.codec == Codec::Opus {
        track.sample_rate = 48_000;
    }
    known.then_some(WebmTrack {
        track,
        duration,
        held: None,
        last_duration: 33_333,
    })
}

/// How long an Opus packet plays, from its first byte or two.
pub fn opus_duration(packet: &[u8]) -> Micros {
    let Some(&toc) = packet.first() else {
        return 0;
    };
    let frame = match toc >> 3 {
        mode @ 0..12 => [10_000, 20_000, 40_000, 60_000][usize::from(mode & 3)],
        mode @ 12..16 => [10_000, 20_000][usize::from(mode & 1)],
        mode => [2_500, 5_000, 10_000, 20_000][usize::from(mode & 3)],
    };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => packet.get(1).map_or(0, |count| count & 0x3f),
    };
    frame * Micros::from(count)
}
