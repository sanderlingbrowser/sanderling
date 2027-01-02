//! MP4, both as a file with an index and as a stream of fragments.

use std::collections::HashMap;

use bytes::Bytes;

use super::{Pending, Piece};
use crate::format::{Codec, Invalid, Kind, Micros, Parsed, Reader, SECOND, Sample, Track};
use crate::protection::PROTECTED;

/// No box that has to be read at once is larger than this. `mdat` can be, in a file.
const LARGEST_BOX: u64 = 512 << 20;

pub struct BoxHeader {
    pub kind: [u8; 4],
    pub header: u64,
    /// With the header. `None` for the rest of the file.
    pub size: Option<u64>,
}

/// The header of the box that starts here, or `None` if more bytes are needed for it.
pub fn box_header(data: &[u8]) -> Parsed<Option<BoxHeader>> {
    let mut reader = Reader(data);
    if data.len() < 8 {
        return Ok(None);
    }
    let size = u64::from(reader.u32()?);
    let kind = reader.take(4)?.try_into().unwrap();
    let (header, size) = match size {
        0 => (8, None),
        1 if data.len() < 16 => return Ok(None),
        1 => (16, Some(reader.u64()?)),
        size => (8, Some(size)),
    };
    if size.is_some_and(|size| size < header) {
        return Err(Invalid("box smaller than its header"));
    }
    Ok(Some(BoxHeader { kind, header, size }))
}

fn boxes(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let header = box_header(data).ok()??;
        let size = header.size.unwrap_or(data.len() as u64);
        let whole = data.get(..usize::try_from(size).ok()?)?;
        data = &data[whole.len()..];
        Some((header.kind, &whole[header.header as usize..]))
    })
}

fn find<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(data, |data, wanted| {
        boxes(data).find(|(kind, _)| kind == *wanted).map(|found| found.1)
    })
}

/// One track of a `moov`, with what is needed to find its samples.
pub struct Movie {
    pub tracks: Vec<MovieTrack>,
    pub duration: Option<Micros>,
    pub fragmented: bool,
}

pub struct MovieTrack {
    pub track: Track,
    timescale: u64,
    /// What the edit list says to add to each time, in the track's own time scale.
    shift: i64,
    /// The defaults for fragments: duration, size and flags.
    defaults: (u32, u32, u32),
    /// For a file with an index.
    pub index: Vec<Entry>,
}

/// Where a sample is in a file.
#[derive(Clone, Debug)]
pub struct Entry {
    pub offset: u64,
    pub size: u32,
    pub pts: Micros,
    pub duration: Micros,
    pub key: bool,
}

/// Rounds to the nearest.
fn scale(time: i64, timescale: u64) -> Micros {
    let timescale = i128::from(timescale.max(1));
    (i128::from(time) * i128::from(SECOND) + timescale / 2).div_euclid(timescale) as Micros
}

/// When something starts and how long it takes. It ends exactly where the next one starts, which
/// it would not if each were rounded by itself: players compare the end of what they have appended
/// with what they expect.
fn span(start: i64, duration: i64, timescale: u64) -> (Micros, Micros) {
    let pts = scale(start, timescale);
    (pts, scale(start.saturating_add(duration), timescale).saturating_sub(pts))
}

/// `moov`, without its header.
pub fn movie(moov: &[u8]) -> Parsed<Movie> {
    let mvhd = find(moov, &[b"mvhd"]).ok_or(Invalid("no mvhd"))?;
    let (movie_scale, movie_duration) = times(mvhd)?;
    let mvex = find(moov, &[b"mvex"]);
    let mut defaults = HashMap::new();
    for (_, trex) in boxes(mvex.unwrap_or_default()).filter(|(kind, _)| kind == b"trex") {
        let mut reader = Reader(trex);
        reader.u32()?;
        let id = reader.u32()?;
        reader.u32()?;
        defaults.insert(id, (reader.u32()?, reader.u32()?, reader.u32()?));
    }
    let fragment_duration = mvex
        .and_then(|mvex| find(mvex, &[b"mehd"]))
        .and_then(|mehd| {
            let mut reader = Reader(mehd);
            let long = reader.u32().ok()? >> 24 == 1;
            reader.number(if long { 8 } else { 4 }).ok()
        });

    let mut tracks = Vec::new();
    let mut longest = 0;
    let mut alike = MOST_ALIKE_IN_FILE;
    for (_, trak) in boxes(moov).filter(|(kind, _)| kind == b"trak") {
        let tkhd = find(trak, &[b"tkhd"]).ok_or(Invalid("no tkhd"))?;
        let mut reader = Reader(tkhd);
        let long = reader.u32()? >> 24 == 1;
        reader.take(if long { 16 } else { 8 })?;
        let id = reader.u32()?;
        let mdhd = find(trak, &[b"mdia", b"mdhd"]).ok_or(Invalid("no mdhd"))?;
        let (timescale, duration) = times(mdhd)?;
        let stbl = find(trak, &[b"mdia", b"minf", b"stbl"]).ok_or(Invalid("no stbl"))?;
        let stsd = find(stbl, &[b"stsd"]).ok_or(Invalid("no stsd"))?;
        if is_protected(stsd) {
            return Err(Invalid(PROTECTED));
        }
        let Some(track) = description(id, stsd) else {
            // Text, or a codec that is not known. The other tracks may be fine.
            continue;
        };
        let shift = find(trak, &[b"edts", b"elst"])
            .and_then(|elst| edit_shift(elst, movie_scale, timescale).ok())
            .unwrap_or(0);
        longest = longest.max(scale(duration as i64, timescale));
        tracks.push(MovieTrack {
            track,
            timescale,
            shift,
            defaults: defaults.get(&id).copied().unwrap_or_default(),
            index: index(stbl, timescale, shift, &mut alike)?,
        });
    }
    let duration = match fragment_duration {
        Some(duration) if duration > 0 => Some(scale(duration as i64, movie_scale)),
        _ if movie_duration > 0 && movie_duration < u64::from(u32::MAX) => {
            Some(scale(movie_duration as i64, movie_scale))
        },
        _ => (longest > 0).then_some(longest),
    };
    Ok(Movie {
        tracks,
        duration,
        fragmented: mvex.is_some(),
    })
}

/// The time scale and duration in `mvhd` and `mdhd`.
fn times(header: &[u8]) -> Parsed<(u64, u64)> {
    let mut reader = Reader(header);
    let long = reader.u32()? >> 24 == 1;
    reader.take(if long { 16 } else { 8 })?;
    let timescale = u64::from(reader.u32()?);
    let duration = reader.number(if long { 8 } else { 4 })?;
    if timescale == 0 {
        return Err(Invalid("time scale of zero"));
    }
    Ok((timescale, duration))
}

/// Edit lists can do more, but nearly all in use say either that the track starts later or that
/// its first samples are only there for the decoder.
fn edit_shift(elst: &[u8], movie_scale: u64, timescale: u64) -> Parsed<i64> {
    let mut reader = Reader(elst);
    let size = if reader.u32()? >> 24 == 1 { 8 } else { 4 };
    let count = reader.u32()?;
    let mut shift = 0;
    for _ in 0..count.min(16) {
        let duration = reader.number(size)?;
        let start = reader.number(size)?;
        let start = if size == 4 { i64::from(start as u32 as i32) } else { start as i64 };
        reader.u32()?;
        if start == -1 {
            let time = u128::from(duration) * u128::from(timescale) / u128::from(movie_scale);
            shift = i64::saturating_add(shift, time as i64);
        } else {
            return Ok(shift.saturating_sub(start));
        }
    }
    Ok(shift)
}

/// Whether this describes pictures or sound that need a key.
fn is_protected(stsd: &[u8]) -> bool {
    boxes(stsd.get(8..).unwrap_or_default()).any(|(kind, _)| matches!(&kind, b"encv" | b"enca"))
}

/// The boxes with which a page can ask for the key, one after the other. None if none is needed.
pub fn protection(data: &[u8]) -> Option<Vec<u8>> {
    let moov = find(data, &[b"moov"])?;
    let needs_key = boxes(moov).filter(|(kind, _)| kind == b"trak").any(|(_, trak)| {
        find(trak, &[b"mdia", b"minf", b"stbl", b"stsd"]).is_some_and(is_protected)
    });
    needs_key.then(|| {
        let mut all = Vec::new();
        for (kind, content) in boxes(moov).filter(|(kind, _)| kind == b"pssh") {
            all.extend((content.len() as u32 + 8).to_be_bytes());
            all.extend(kind);
            all.extend(content);
        }
        all
    })
}

fn description(id: u32, stsd: &[u8]) -> Option<Track> {
    let mut track = Track {
        id,
        codec: Codec::Pcm,
        config: Bytes::new(),
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
        alpha: false,
        live: false,
    };
    for (kind, entry) in boxes(stsd.get(8..)?) {
        let mut reader = Reader(entry);
        reader.take(8).ok()?;
        match &kind {
            b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"vp08" | b"vp09" | b"av01" => {
                reader.take(16).ok()?;
                track.width = reader.u16().ok()?.into();
                track.height = reader.u16().ok()?.into();
                let inner = entry.get(78..)?;
                let (codec, config) = match &kind {
                    b"vp08" => (Codec::Vp8, &[][..]),
                    b"vp09" => (Codec::Vp9, &[][..]),
                    b"av01" => (Codec::Av1, find(inner, &[b"av1C"])?),
                    b"hvc1" | b"hev1" => (Codec::Hevc, find(inner, &[b"hvcC"])?),
                    _ => (Codec::H264, find(inner, &[b"avcC"])?),
                };
                track.codec = codec;
                track.config = Bytes::copy_from_slice(config);
                return Some(track);
            },
            b"mp4a" | b"Opus" => {
                let version = reader.u16().ok()?;
                reader.take(6).ok()?;
                track.channels = reader.u16().ok()?.into();
                reader.take(6).ok()?;
                track.sample_rate = reader.u32().ok()? >> 16;
                let inner = entry.get(match version {
                    1 => 44,
                    2 => 64,
                    _ => 28,
                }..)?;
                if &kind == b"Opus" {
                    track.codec = Codec::Opus;
                    track.sample_rate = 48_000;
                    let head = opus_head(find(inner, &[b"dOps"])?)?;
                    track.channels = u32::from(head[9]);
                    track.config = head.into();
                } else {
                    track.codec = Codec::Aac;
                    let esds = find(inner, &[b"esds"]).or_else(|| find(inner, &[b"wave", b"esds"]))?;
                    track.config = Bytes::copy_from_slice(aac_config(esds)?);
                    let (rate, channels) = aac_format(&track.config)?;
                    track.sample_rate = rate;
                    if channels > 0 {
                        track.channels = channels;
                    }
                }
                return Some(track);
            },
            _ => {},
        }
    }
    None
}

/// `dOps` holds the same as the `OpusHead` of other files, in the other byte order.
fn opus_head(dops: &[u8]) -> Option<Vec<u8>> {
    let mut reader = Reader(dops);
    reader.u8().ok()?;
    let channels = reader.u8().ok()?;
    let skip = reader.u16().ok()?;
    let rate = reader.u32().ok()?;
    let gain = reader.u16().ok()?;
    let mut head = b"OpusHead\x01".to_vec();
    head.push(channels);
    head.extend(skip.to_le_bytes());
    head.extend(rate.to_le_bytes());
    head.extend(gain.to_le_bytes());
    head.extend(reader.0);
    Some(head)
}

/// Finds the `AudioSpecificConfig` in `esds`, if the track is AAC.
fn aac_config(esds: &[u8]) -> Option<&[u8]> {
    fn descriptor<'a>(reader: &mut Reader<'a>) -> Option<(u8, Reader<'a>)> {
        let tag = reader.u8().ok()?;
        let mut size = 0;
        for _ in 0..4 {
            let byte = reader.u8().ok()?;
            size = size << 7 | usize::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                break;
            }
        }
        let size = size.min(reader.0.len());
        Some((tag, Reader(reader.take(size).ok()?)))
    }
    let mut reader = Reader(esds.get(4..)?);
    let (3, mut stream) = descriptor(&mut reader)? else {
        return None;
    };
    stream.u16().ok()?;
    let flags = stream.u8().ok()?;
    if flags & 0x80 != 0 {
        stream.u16().ok()?;
    }
    if flags & 0x40 != 0 {
        let length = stream.u8().ok()?;
        stream.take(length.into()).ok()?;
    }
    if flags & 0x20 != 0 {
        stream.u16().ok()?;
    }
    let (4, mut decoder) = descriptor(&mut stream)? else {
        return None;
    };
    let object = decoder.take(13).ok()?[0];
    // MPEG-4 audio and the three kinds of MPEG-2 AAC. MP3 in MP4 is something else.
    if !matches!(object, 0x40 | 0x66..=0x68) {
        return None;
    }
    let (5, config) = descriptor(&mut decoder)? else {
        return None;
    };
    Some(config.0)
}

/// The sample rate and number of channels in an `AudioSpecificConfig`.
fn aac_format(config: &[u8]) -> Option<(u32, u32)> {
    const RATES: [u32; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8_000, 7_350,
    ];
    let bits = config.iter().take(16).fold(0u128, |bits, byte| bits << 8 | u128::from(*byte));
    let mut left = config.len().min(16) * 8;
    let mut take = |count: usize| {
        left = left.checked_sub(count)?;
        Some((bits >> left) as u32 & ((1 << count) - 1))
    };
    let mut object = take(5)?;
    if object == 31 {
        object = 32 + take(6)?;
    }
    let rate = match take(4)? {
        15 => take(24)?,
        index => *RATES.get(index as usize)?,
    };
    let channels = match take(4)? {
        7 => 8,
        channels => channels,
    };
    // Parametric stereo turns one channel into two.
    Some((rate, if object == 29 { 2 } else { channels }))
}

/// How many samples a fragment can have that take no room in it. A few bytes could fill the memory
/// otherwise.
const MOST_ALIKE: u32 = 1 << 16;

/// The same for all tracks of a file together. This is a day of sound.
const MOST_ALIKE_IN_FILE: usize = 1 << 22;

/// The samples of a track in a file that is not fragmented.
///
/// `alike` is how many samples there can still be that take no room in the index.
fn index(stbl: &[u8], timescale: u64, shift: i64, alike: &mut usize) -> Parsed<Vec<Entry>> {
    let table = |kind: &[u8; 4]| find(stbl, &[kind]).map(Reader);
    let mut sizes = Vec::new();
    if let Some(mut stsz) = table(b"stsz") {
        stsz.u32()?;
        let size = stsz.u32()?;
        let count = stsz.u32()? as usize;
        if size > 0 {
            // Nothing in the file backs this count up, so it is not believed blindly.
            let count = count.min(*alike);
            *alike -= count;
            sizes.resize(count, size);
        } else {
            for size in stsz.take(count.checked_mul(4).ok_or(Invalid("too many samples"))?)?.chunks(4) {
                sizes.push(u32::from_be_bytes(size.try_into().unwrap()));
            }
        }
    }
    if sizes.is_empty() {
        return Ok(Vec::new());
    }

    let mut offsets = Vec::new();
    for (mut table, size) in [(table(b"stco"), 4), (table(b"co64"), 8)]
        .into_iter()
        .filter_map(|(table, size)| Some((table?, size)))
    {
        table.u32()?;
        for _ in 0..table.u32()? {
            offsets.push(table.number(size)?);
        }
    }
    let mut runs = Vec::new();
    let mut stsc = table(b"stsc").ok_or(Invalid("no stsc"))?;
    stsc.u32()?;
    for _ in 0..stsc.u32()? {
        runs.push((stsc.u32()?, stsc.u32()?));
        stsc.u32()?;
    }

    let mut index = Vec::with_capacity(sizes.len());
    let mut next = sizes.iter();
    'chunks: for (position, &(first, count)) in runs.iter().enumerate() {
        let last = runs
            .get(position + 1)
            .map_or(offsets.len(), |next| next.0.saturating_sub(1) as usize);
        let first = first.saturating_sub(1) as usize;
        for &start in offsets.get(first..last.min(offsets.len())).unwrap_or_default() {
            let mut offset = start;
            for _ in 0..count {
                let Some(&size) = next.next() else {
                    break 'chunks;
                };
                index.push(Entry { offset, size, pts: 0, duration: 0, key: true });
                offset = offset.saturating_add(size.into());
            }
        }
    }

    let mut stts = table(b"stts").ok_or(Invalid("no stts"))?;
    stts.u32()?;
    let mut entries = index.iter_mut();
    let mut time = 0i64;
    // How much later each one is shown than decoded.
    let mut delays = table(b"ctts");
    let mut delay = (0u32, 0i64);
    let mut left = 0;
    if let Some(ctts) = &mut delays {
        ctts.u32()?;
        left = ctts.u32()?;
    }
    'times: for _ in 0..stts.u32()? {
        let count = stts.u32()?;
        let duration = i64::from(stts.u32()?);
        for _ in 0..count {
            let Some(entry) = entries.next() else {
                break 'times;
            };
            if let Some(ctts) = &mut delays {
                while delay.0 == 0 && left > 0 {
                    delay = (ctts.u32()?, i64::from(ctts.u32()? as i32));
                    left -= 1;
                }
                delay.0 = delay.0.saturating_sub(1);
            }
            (entry.pts, entry.duration) = span(time.saturating_add(delay.1).saturating_add(shift), duration, timescale);
            time = time.saturating_add(duration);
        }
    }

    if let Some(mut stss) = table(b"stss") {
        index.iter_mut().for_each(|entry| entry.key = false);
        stss.u32()?;
        for _ in 0..stss.u32()? {
            if let Some(entry) = index.get_mut((stss.u32()? as usize).wrapping_sub(1)) {
                entry.key = true;
            }
        }
    }
    Ok(index)
}

/// Fragments one after the other: `moov`, then pairs of `moof` and `mdat`.
#[derive(Default)]
pub struct Stream {
    pending: Pending,
    tracks: Vec<MovieTrack>,
    fragment: Option<Vec<Run>>,
    /// Where decoding is, for each track, for fragments that do not say it.
    next: HashMap<u32, i64>,
    /// How far into the `moof` the `mdat`s so far reach.
    offset: u64,
    /// Bytes of a box of no interest that are still to come.
    skip: u64,
    /// For a file, not for what scripts append: how much of it has been read. Fragments may
    /// then say where their samples are from the start of the file.
    read: Option<u64>,
}

/// Samples of a fragment that are one after the other.
struct Run {
    track: u32,
    /// From the start of the `moof`.
    offset: u64,
    samples: Vec<Entry>,
}

impl Stream {
    /// Of a file that is read from its start.
    pub fn file() -> Self {
        Self { read: Some(0), ..Self::default() }
    }

    fn take(&mut self, count: usize) -> Bytes {
        if let Some(read) = &mut self.read {
            *read += count as u64;
        }
        self.pending.take(count)
    }

    /// Forgets what was not finished. A file starts again.
    pub fn reset(&mut self) {
        self.read = self.read.map(|_| 0);
        self.pending.clear();
        self.fragment = None;
        self.skip = 0;
        self.next.clear();
    }

    pub fn in_segment(&self) -> bool {
        self.fragment.is_some() || !self.pending.bytes().is_empty() || self.skip > 0
    }

    pub fn push(&mut self, data: Bytes, pieces: &mut Vec<Piece>) -> Parsed<()> {
        self.pending.push(data);
        loop {
            let available = self.pending.bytes().len() as u64;
            let skipped = self.skip.min(available);
            self.take(skipped as usize);
            self.skip -= skipped;
            let data = self.pending.bytes();
            let Some(header) = box_header(data)? else {
                return Ok(());
            };
            let size = header.size.ok_or(Invalid("box without an end"))?;
            if !matches!(&header.kind, b"moov" | b"moof" | b"mdat") {
                if !header.kind.iter().all(|byte| byte.is_ascii_graphic() || *byte == b' ') {
                    return Err(Invalid("not MP4"));
                }
                if self.fragment.is_some() {
                    self.offset += size;
                }
                self.skip = size;
                continue;
            }
            if size > LARGEST_BOX {
                return Err(Invalid("box is too large"));
            }
            if (data.len() as u64) < size {
                // A long `mdat` can be used while it arrives.
                return Ok(());
            }
            let position = self.read;
            let whole = self.take(size as usize);
            let inner = whole.slice(header.header as usize..);
            match &header.kind {
                b"moov" => {
                    let movie = movie(&inner)?;
                    self.next.clear();
                    self.fragment = None;
                    pieces.push(Piece::Start {
                        tracks: movie.tracks.iter().map(|track| track.track.clone()).collect(),
                        duration: movie.duration,
                    });
                    self.tracks = movie.tracks;
                },
                b"moof" => {
                    self.fragment = Some(self.fragment(&inner, position)?);
                    self.offset = size;
                },
                _ => {
                    let start = self.offset + header.header;
                    self.offset += size;
                    let Some(runs) = &mut self.fragment else {
                        continue;
                    };
                    let end = self.offset;
                    // In the order in which they are in the file.
                    runs.retain(|run| {
                        if run.offset < start || run.offset >= end {
                            return true;
                        }
                        for entry in &run.samples {
                            let from = (entry.offset - start) as usize;
                            let to = from + entry.size as usize;
                            if to > inner.len() {
                                break;
                            }
                            // Nothing in the stream would back up how many there are.
                            if entry.size == 0 {
                                continue;
                            }
                            pieces.push(Piece::Sample(run.track, Sample {
                                pts: entry.pts,
                                duration: entry.duration,
                                key: entry.key,
                                data: inner.slice(from..to),
                                alpha: None,
                            }));
                        }
                        false
                    });
                    if runs.is_empty() {
                        self.fragment = None;
                    }
                },
            }
        }
    }

    /// `position` is where the `moof` starts in the file, if it is one.
    fn fragment(&mut self, moof: &[u8], position: Option<u64>) -> Parsed<Vec<Run>> {
        let mut runs = Vec::new();
        let mut alike = MOST_ALIKE;
        for (_, traf) in boxes(moof).filter(|(kind, _)| kind == b"traf") {
            let mut tfhd = Reader(find(traf, &[b"tfhd"]).ok_or(Invalid("no tfhd"))?);
            let flags = tfhd.u32()?;
            let id = tfhd.u32()?;
            let Some(track) = self.tracks.iter().find(|track| track.track.id == id) else {
                continue;
            };
            let mut base = 0;
            if flags & 1 != 0 {
                // Counted from the start of the file, which a stream does not know.
                let position = position.ok_or(Invalid("fragment with an absolute offset"))?;
                base = tfhd
                    .number(8)?
                    .checked_sub(position)
                    .ok_or(Invalid("fragment before its start"))?;
            }
            if flags & 2 != 0 {
                tfhd.u32()?;
            }
            let mut field = |flag, default| {
                if flags & flag != 0 { tfhd.u32() } else { Ok(default) }
            };
            let duration = field(8, track.defaults.0)?;
            let size = field(0x10, track.defaults.1)?;
            let sample_flags = field(0x20, track.defaults.2)?;
            let mut time = match find(traf, &[b"tfdt"]) {
                Some(tfdt) => {
                    let mut reader = Reader(tfdt);
                    let long = reader.u32()? >> 24 == 1;
                    reader.number(if long { 8 } else { 4 })? as i64
                },
                None => self.next.get(&id).copied().unwrap_or(0),
            };
            let mut offset = base;
            for (_, trun) in boxes(traf).filter(|(kind, _)| kind == b"trun") {
                let mut trun = Reader(trun);
                let flags = trun.u32()?;
                let count = trun.u32()?;
                if flags & 0xf00 == 0 {
                    alike = alike.checked_sub(count).ok_or(Invalid("too many samples"))?;
                }
                if flags & 1 != 0 {
                    offset = base
                        .checked_add_signed(i64::from(trun.u32()? as i32))
                        .ok_or(Invalid("fragment before its start"))?;
                }
                let first = if flags & 4 != 0 { Some(trun.u32()?) } else { None };
                let start = offset;
                let mut samples = Vec::with_capacity(count.min(1 << 16) as usize);
                for number in 0..count {
                    let mut field = |flag, default| {
                        if flags & flag != 0 { trun.u32() } else { Ok(default) }
                    };
                    let duration = field(0x100, duration)?;
                    let size = field(0x200, size)?;
                    let own = field(0x400, sample_flags)?;
                    let delay = field(0x800, 0)? as i32;
                    let sample_flags = match first {
                        Some(first) if number == 0 => first,
                        _ => own,
                    };
                    let start = time.saturating_add(i64::from(delay)).saturating_add(track.shift);
                    let (pts, length) = span(start, duration.into(), track.timescale);
                    samples.push(Entry {
                        offset,
                        size,
                        pts,
                        duration: length,
                        key: track.track.codec.kind() == Kind::Audio || sample_flags & 0x1_0000 == 0,
                    });
                    offset = offset.saturating_add(size.into());
                    time = time.saturating_add(duration.into());
                }
                runs.push(Run { track: id, offset: start, samples });
            }
            self.next.insert(id, time);
        }
        Ok(runs)
    }
}
