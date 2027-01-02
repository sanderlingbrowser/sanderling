//! A file that is played while it arrives.
//!
//! The page's element fetches it and pushes the bytes. A thread takes them apart and puts the
//! samples in a [`MediaSource`], some way ahead of what is played. If bytes from elsewhere in
//! the file are needed, the element is asked to fetch from there.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource as SymphoniaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, Timestamp};

use crate::decode;
use crate::demux::mp4::{self, MovieTrack};
use crate::demux::{Piece, StreamParser, webm};
use crate::format::{Codec, Invalid, Kind, Micros, SECOND, Sample, Track, micros};
use crate::source::MediaSource;

/// Files up to this size are kept whole, so that they can start again at once.
const SMALL_FILE: u64 = 24 << 20;
/// Of larger ones, this much is fetched ahead of what is needed.
const BYTES_AHEAD: u64 = 12 << 20;
/// Of larger ones, this much is kept behind it. Sound and pictures can be some way apart.
const BYTES_BEHIND: u64 = 4 << 20;
/// It is quicker to wait for bytes this close than to ask for them.
const NEAR: u64 = 1 << 20;

/// How far ahead samples are taken out of the file, and how many bytes of them are kept.
const TIME_AHEAD: Micros = 10 * SECOND;
const TIME_AHEAD_BEFORE_PLAYING: Micros = SECOND;
const SAMPLE_BYTES: usize = 48 << 20;
/// With more bytes than this for less than a second, something is wrong with the file.
const MOST_SAMPLE_BYTES: usize = 512 << 20;
/// No sample is larger, not even a picture that is hardly compressed.
const LARGEST_SAMPLE: u32 = 64 << 20;
/// If the server sends only the whole file, no more of it than this is kept.
const MOST_KEPT: u64 = 2 << 30;

/// What the feeding thread tells the player.
pub enum Report {
    /// The file can be played.
    Started,
    /// Bytes from here are needed.
    Fetch(u64),
    /// How long the file is, if it did not say so at its start.
    Length(Micros),
    Failed(&'static str),
}

/// Returns whether it worked. After `Fetch`, [`File::fetch_from`] has been called.
pub type Reporter = Arc<dyn Fn(Report) -> bool + Send + Sync>;

pub struct File {
    state: Mutex<State>,
    changed: Condvar,
    pub source: Arc<MediaSource>,
}

#[derive(Default)]
struct State {
    /// What has arrived, by where it starts.
    chunks: BTreeMap<u64, Bytes>,
    /// Where the next pushed bytes go.
    write_at: u64,
    fetching: bool,
    size: Option<u64>,
    /// Whether the server can send any part of the file.
    seekable: bool,
    read_at: u64,
    /// Where what is being waited for ends.
    read_to: u64,
    /// More has arrived than can be kept.
    too_large: bool,
    playing: bool,
    seek: Option<Micros>,
    closed: bool,
}

#[derive(Debug)]
enum Stop {
    /// The player is gone, or it should go somewhere else.
    Interrupted,
    Invalid(&'static str),
}

impl From<Invalid> for Stop {
    fn from(Invalid(reason): Invalid) -> Self {
        Stop::Invalid(reason)
    }
}

impl State {
    fn keeps_all(&self) -> bool {
        !self.seekable || self.size.is_some_and(|size| size <= SMALL_FILE)
    }

    /// The bytes from here on that are there, up to so many.
    fn get(&self, from: u64, count: usize) -> Bytes {
        let mut parts: Vec<Bytes> = Vec::new();
        let mut at = from;
        let end = from.saturating_add(count as u64);
        let start = self.chunks.range(..=from).next_back().map_or(from, |(start, _)| *start);
        for (&start, chunk) in self.chunks.range(start..end) {
            let chunk_end = start + chunk.len() as u64;
            if chunk_end <= at {
                continue;
            }
            if start > at {
                break;
            }
            let to = end.min(chunk_end);
            parts.push(chunk.slice((at - start) as usize..(to - start) as usize));
            at = to;
        }
        if parts.len() == 1 {
            return parts.remove(0);
        }
        let mut joined = BytesMut::with_capacity((at - from) as usize);
        parts.iter().for_each(|part| joined.extend_from_slice(part));
        joined.freeze()
    }

    fn forget_old(&mut self) {
        if self.keeps_all() {
            return;
        }
        let from = self.read_at.saturating_sub(BYTES_BEHIND);
        let to = self.read_at.saturating_add(2 * BYTES_AHEAD).max(self.read_to);
        self.chunks
            .retain(|start, chunk| start + chunk.len() as u64 > from && *start < to);
    }
}

impl File {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State { fetching: true, ..State::default() }),
            changed: Condvar::new(),
            source: Arc::new(MediaSource::new()),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let result = change(&mut self.state());
        self.changed.notify_all();
        self.source.wake();
        result
    }

    /// Returns whether this is enough for now. It is kept anyway.
    pub fn push(&self, data: Bytes) -> bool {
        self.change(|state| {
            let start = state.write_at;
            state.write_at += data.len() as u64;
            if !data.is_empty() {
                state.chunks.insert(start, data);
            }
            if state.keeps_all() && state.write_at > MOST_KEPT {
                state.too_large = true;
                state.chunks.clear();
            }
            let ahead = state.read_at.saturating_add(BYTES_AHEAD).max(state.read_to);
            let enough = state.too_large || !state.keeps_all() && state.write_at > ahead;
            if enough {
                state.fetching = false;
            }
            enough
        })
    }

    pub fn end(&self) {
        self.change(|state| {
            state.fetching = false;
            state.size.get_or_insert(state.write_at);
        });
    }

    pub fn set_size(&self, size: u64) {
        self.change(|state| state.size = Some(size));
    }

    pub fn set_seekable(&self, seekable: bool) {
        self.change(|state| state.seekable = seekable);
    }

    /// The element has started to fetch from here.
    pub fn fetch_from(&self, position: u64) {
        self.change(|state| {
            state.write_at = position;
            state.fetching = true;
        });
    }

    pub fn play(&self) {
        self.change(|state| state.playing = true);
    }

    pub fn seek(&self, time: Micros) {
        self.source.set_position(time);
        self.change(|state| state.seek = Some(time));
    }

    pub fn close(&self) {
        self.source.close();
        self.change(|state| {
            state.closed = true;
            state.chunks.clear();
        });
    }

    #[cfg(test)]
    pub fn held(&self) -> usize {
        self.state().chunks.values().map(Bytes::len).sum()
    }

    /// Up to so many bytes, fewer only at the end of the file. If `partly`, as many as there are.
    fn read(
        &self,
        report: &Reporter,
        from: u64,
        count: usize,
        partly: bool,
    ) -> Result<Bytes, Stop> {
        let mut state = self.state();
        loop {
            if state.closed || state.seek.is_some() {
                return Err(Stop::Interrupted);
            }
            if state.too_large {
                return Err(Stop::Invalid("the file is too large for a server that sends only all of it"));
            }
            state.read_at = from;
            let count = match state.size {
                Some(size) => (size.saturating_sub(from)).min(count as u64) as usize,
                None => count,
            };
            state.read_to = from.saturating_add(count as u64);
            state.forget_old();
            let data = state.get(from, count);
            if data.len() == count || (partly && !data.is_empty()) {
                return Ok(data);
            }
            let missing = from + data.len() as u64;
            let coming =
                state.fetching && state.write_at <= missing && missing - state.write_at <= NEAR;
            // If the server sends only the whole file, waiting is all there is to do.
            if !coming && !(state.fetching && !state.seekable && state.write_at <= missing) {
                drop(state);
                if !report(Report::Fetch(missing)) {
                    return Err(Stop::Interrupted);
                }
                state = self.state();
                continue;
            }
            state = self.changed.wait(state).unwrap_or_else(|error| error.into_inner());
        }
    }

    /// Runs until the player is closed.
    pub fn feed(self: Arc<Self>, report: Reporter) {
        let mut feeder = Feeder { file: &self, report: report.clone(), buffer: None, has_samples: false };
        match feeder.run() {
            Ok(()) | Err(Stop::Interrupted) => {},
            Err(Stop::Invalid(reason)) => {
                report(Report::Failed(reason));
            },
        }
    }
}

struct Feeder<'a> {
    file: &'a Arc<File>,
    report: Reporter,
    buffer: Option<u64>,
    has_samples: bool,
}

impl Feeder<'_> {
    fn run(&mut self) -> Result<(), Stop> {
        let start = self.read(0, 16, false)?;
        if start.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
            return self.webm();
        }
        if let Some(kind) = start.get(4..8)
            && [b"ftyp", b"styp", b"moov", b"moof", b"free", b"skip", b"wide", b"mdat", b"sidx"]
                .iter()
                .any(|known| kind == *known)
        {
            return self.mp4();
        }
        if start.is_empty() {
            return Err(Stop::Invalid("the file is empty"));
        }
        self.sound()
    }

    fn read(&self, from: u64, count: usize, partly: bool) -> Result<Bytes, Stop> {
        self.file.read(&self.report, from, count, partly)
    }

    /// Whether to go on, after waiting until more samples are wanted.
    fn wait_for_need(&self) -> Result<(), Stop> {
        let source = &self.file.source;
        loop {
            let version = source.version();
            let ahead = {
                let state = self.file.state();
                if state.closed || state.seek.is_some() {
                    return Err(Stop::Interrupted);
                }
                if state.playing { TIME_AHEAD } else { TIME_AHEAD_BEFORE_PLAYING }
            };
            let used = self.buffer.map_or(0, |buffer| source.trim(buffer, SAMPLE_BYTES));
            let (time, _) = source.ahead(source.position());
            // Before playing too, a decoder may need more until it gives the first picture.
            let ahead = if source.is_drained() { TIME_AHEAD } else { ahead };
            // The last two let playback go on if samples are very large or have wrong times.
            if time < ahead && (used < SAMPLE_BYTES || (time < SECOND && used < MOST_SAMPLE_BYTES)) {
                return Ok(());
            }
            if time < ahead && used >= MOST_SAMPLE_BYTES {
                return Err(Stop::Invalid("the samples are too large"));
            }
            source.wait(version, Duration::from_secs(60));
        }
    }

    /// After an interruption: where to go, or `None` if the player is gone.
    fn seek_target(&self) -> Option<Micros> {
        let mut state = self.file.state();
        if state.closed { None } else { state.seek.take().or(Some(self.file.source.position())) }
    }

    /// Everything has been read. Returns where to go when something else is wanted.
    fn at_end(&self) -> Result<Option<Micros>, Stop> {
        if !self.has_samples {
            // Otherwise the page would wait for the first picture for ever.
            return Err(Stop::Invalid("nothing in the file can be played"));
        }
        let source = &self.file.source;
        if source.duration().is_none() {
            let end = source.highest_end();
            source.set_duration(end);
            (self.report)(Report::Length(micros(end)));
        }
        source.set_ended(true);
        let mut state = self.file.state();
        loop {
            if state.closed {
                return Ok(None);
            }
            if let Some(time) = state.seek.take() {
                return Ok(Some(time));
            }
            state = self.file.changed.wait(state).unwrap_or_else(|error| error.into_inner());
        }
    }

    fn start(&mut self, tracks: Vec<Track>, duration: Option<Micros>) -> Result<(), Stop> {
        let source = &self.file.source;
        let buffer = *self.buffer.get_or_insert_with(|| {
            source.add_buffer(StreamParser::Mp4(Default::default()))
        });
        source.set_duration(duration.map_or(f64::INFINITY, crate::format::seconds));
        source.feed(buffer, Piece::Start { tracks, duration })?;
        (self.report)(Report::Started);
        Ok(())
    }

    fn add(&mut self, pieces: &mut Vec<Piece>) -> Result<(), Stop> {
        if let Some(buffer) = self.buffer {
            for piece in pieces.drain(..) {
                if matches!(piece, Piece::Sample(..)) {
                    self.has_samples = true;
                    self.file.source.feed(buffer, piece)?;
                }
            }
        }
        Ok(())
    }

    /// Whether what is played at this time is there already.
    fn has(&self, time: Micros) -> bool {
        self.file.source.ahead(time).0 > 0
    }

    /// Where the samples from this time on end, if they are there.
    fn jump(&self) {
        if let Some(buffer) = self.buffer {
            // What follows does not belong to what was added last.
            self.file.source.abort(buffer);
        }
        self.file.source.set_ended(false);
    }

    fn mp4(&mut self) -> Result<(), Stop> {
        let mut at = 0;
        let movie = loop {
            let start = self.read(at, 16, false)?;
            let Some(header) = mp4::box_header(&start)? else {
                return Err(Stop::Invalid("no index in the file"));
            };
            let size = header.size.unwrap_or(u64::MAX);
            if &header.kind == b"moov" {
                if size > 256 << 20 {
                    return Err(Stop::Invalid("the index is too large"));
                }
                let data = self.read(at, size as usize, false)?;
                break mp4::movie(data.get(header.header as usize..).unwrap_or_default())?;
            }
            if &header.kind == b"moof" {
                return Err(Stop::Invalid("fragments without a start"));
            }
            at = at.checked_add(size).ok_or(Stop::Invalid("no index in the file"))?;
        };
        let has_index = movie.tracks.iter().any(|track| !track.index.is_empty());
        if movie.fragmented && !has_index {
            return self.stream(StreamParser::Mp4(mp4::Stream::file()), movie.duration);
        }
        let mut tracks = movie.tracks;
        // One of each kind is played.
        for kind in [Kind::Audio, Kind::Video] {
            let mut found = false;
            tracks.retain(|track| {
                let this = track.track.codec.kind() == kind;
                !this || (!track.index.is_empty() && !std::mem::replace(&mut found, true))
            });
        }
        if tracks.is_empty() {
            return Err(Stop::Invalid("no track that can be played"));
        }
        self.start(tracks.iter().map(|track| track.track.clone()).collect(), movie.duration)?;
        let mut next = vec![0; tracks.len()];
        loop {
            let target = match self.indexed(&tracks, &mut next) {
                Ok(()) => self.at_end()?,
                Err(Stop::Interrupted) => self.seek_target(),
                Err(error) => return Err(error),
            };
            let Some(target) = target else {
                return Ok(());
            };
            self.jump();
            // After what is there already, if there is something.
            let from = target + self.file.source.ahead(target).0;
            let video = tracks.iter().position(|track| track.track.codec.kind() == Kind::Video);
            let key = |track: &MovieTrack, time: Micros| {
                let end = track.index.partition_point(|entry| entry.pts <= time);
                track.index[..end].iter().rposition(|entry| entry.key).unwrap_or(0)
            };
            let mut from = from;
            if let Some(video) = video {
                next[video] = key(&tracks[video], from);
                from = from.min(tracks[video].index[next[video]].pts);
            }
            for (track, next) in tracks.iter().zip(&mut next) {
                if track.track.codec.kind() == Kind::Audio {
                    *next = key(track, from);
                }
            }
        }
    }

    fn indexed(&mut self, tracks: &[MovieTrack], next: &mut [usize]) -> Result<(), Stop> {
        loop {
            // The one that is behind, so that both kinds go on together.
            let candidate = tracks
                .iter()
                .enumerate()
                .filter_map(|(number, track)| Some((number, track.index.get(next[number])?)))
                .min_by_key(|(_, entry)| entry.pts);
            let Some((number, entry)) = candidate else {
                return Ok(());
            };
            if entry.size > LARGEST_SAMPLE {
                return Err(Stop::Invalid("a sample is too large"));
            }
            self.wait_for_need()?;
            let data = self.read(entry.offset, entry.size as usize, false)?;
            if data.len() < entry.size as usize {
                // The file is shorter than it says.
                return Ok(());
            }
            next[number] += 1;
            self.add(&mut vec![Piece::Sample(tracks[number].track.id, Sample {
                pts: entry.pts,
                duration: entry.duration,
                key: entry.key,
                data,
                alpha: None,
            })])?;
        }
    }

    fn webm(&mut self) -> Result<(), Stop> {
        self.stream(StreamParser::WebM(Default::default()), None)
    }

    /// Files whose samples are found by reading from the start.
    fn stream(&mut self, mut parser: StreamParser, known: Option<Micros>) -> Result<(), Stop> {
        let mut at = 0;
        let mut pieces = Vec::new();
        let mut asked_for_cues = false;
        loop {
            let result = (|| {
                loop {
                    if self.buffer.is_some() {
                        self.wait_for_need()?;
                    }
                    let data = self.read(at, 64 << 10, true)?;
                    if data.is_empty() {
                        if let StreamParser::WebM(stream) = &mut parser {
                            stream.finish(&mut pieces);
                        }
                        self.add(&mut pieces)?;
                        return if self.buffer.is_some() {
                            Ok(())
                        } else {
                            Err(Stop::Invalid("no track that can be played"))
                        };
                    }
                    at += data.len() as u64;
                    let parsed = parser.push(data, &mut pieces);
                    if let Some(position) =
                        pieces.iter().position(|piece| matches!(piece, Piece::Start { .. }))
                        && self.buffer.is_none()
                        && let Piece::Start { tracks, duration } = pieces.remove(position)
                    {
                        let duration = duration.or(known);
                        self.start(tracks, duration)?;
                    }
                    self.add(&mut pieces)?;
                    if parsed.is_err() {
                        // Plays what came before, as other browsers do.
                        return if self.buffer.is_some() { Ok(()) } else { Err(parsed.unwrap_err().into()) };
                    }
                }
            })();
            let target = match result {
                Ok(()) => self.at_end()?,
                Err(Stop::Interrupted) => self.seek_target(),
                Err(error) => return Err(error),
            };
            let Some(target) = target else {
                return Ok(());
            };
            if self.has(target) {
                self.file.source.set_ended(false);
                if !matches!(parser, StreamParser::WebM(_)) {
                    continue;
                }
            }
            pieces.clear();
            let from = target + self.file.source.ahead(target).0;
            self.jump();
            match &mut parser {
                StreamParser::WebM(stream) => {
                    if stream.cues.is_empty() && !asked_for_cues && let Some(cues) = stream.cues_at {
                        asked_for_cues = true;
                        self.cues(stream, cues)?;
                    }
                    let end = stream.cues.partition_point(|(time, _)| *time <= from);
                    let position = match end.checked_sub(1) {
                        Some(cue) => stream.cues[cue].1,
                        None => stream.segment_start,
                    };
                    stream.go_to(position);
                    at = position;
                },
                StreamParser::Mp4(stream) => {
                    // From the start, unless the target is still to come.
                    if micros(self.file.source.highest_end()) > target {
                        stream.reset();
                        at = 0;
                    }
                },
            }
        }
    }

    fn cues(&self, stream: &mut webm::Stream, at: u64) -> Result<(), Stop> {
        let data = match self.read(at, 4 << 20, false) {
            Ok(data) => data,
            // Another seek has come. Without cues it goes the long way.
            Err(Stop::Interrupted) => return Ok(()),
            Err(error) => return Err(error),
        };
        stream.read_cues_element(&data);
        Ok(())
    }

    /// MP3, Ogg, FLAC and WAV.
    fn sound(&mut self) -> Result<(), Stop> {
        const FAILED: Stop = Stop::Invalid("not a kind of file that can be played");
        let reader = ByteReader { file: self.file.clone(), report: self.report.clone(), at: 0 };
        let stream = MediaSourceStream::new(Box::new(reader), Default::default());
        let mut format = symphonia::default::get_probe()
            .probe(&Hint::new(), stream, FormatOptions::default(), MetadataOptions::default())
            .map_err(|_| FAILED)?;
        let track = format.default_track(TrackType::Audio).ok_or(FAILED)?;
        let id = track.id;
        let base = track.time_base.ok_or(FAILED)?;
        let time = move |ticks: i64| -> Micros {
            base.calc_time(Timestamp::from(ticks))
                .map_or(0, |time| (time.as_nanos() / 1000) as Micros)
        };
        let duration = track
            .duration
            .and_then(|duration| base.calc_duration(duration))
            .map(|time| (time.as_nanos() / 1000) as Micros);
        let parameters = track.codec_params.as_ref().and_then(|codec| codec.audio()).ok_or(FAILED)?;
        let mut description = Track {
            id: 1,
            codec: Codec::Pcm,
            config: Bytes::new(),
            width: 0,
            height: 0,
            sample_rate: parameters.sample_rate.unwrap_or(48_000),
            channels: parameters.channels.as_ref().map_or(2, |channels| channels.count() as u32),
            alpha: false,
            live: false,
        };
        // Symphonia knows Opus only by name. The system's decoder takes it.
        let head = parameters.extra_data.as_deref().filter(|data| data.starts_with(b"OpusHead"));
        if !decode::RATES.contains(&description.sample_rate) {
            return Err(FAILED);
        }
        let mut decoder = match head {
            Some(head) => {
                description.codec = Codec::Opus;
                description.config = Bytes::copy_from_slice(head);
                None
            },
            None => Some(
                symphonia::default::get_codecs()
                    .make_audio_decoder(parameters, &AudioDecoderOptions::default())
                    .map_err(|_| FAILED)?,
            ),
        };
        let mut started = false;
        let mut interleaved: Vec<f32> = Vec::new();
        loop {
            let result = (|| {
                loop {
                    if started {
                        self.wait_for_need()?;
                    }
                    let packet = match format.next_packet() {
                        Ok(Some(packet)) => packet,
                        // Files are often cut short or have something else at the end.
                        Ok(None) | Err(_) => return Ok(()),
                    };
                    if packet.track_id != id {
                        continue;
                    }
                    let pts = time(packet.pts.get());
                    let (length, data) = match &mut decoder {
                        None => (webm::opus_duration(&packet.data), Bytes::from(packet.data)),
                        Some(decoder) => {
                            let Ok(decoded) = decoder.decode(&packet) else {
                                continue;
                            };
                            if !decode::RATES.contains(&decoded.spec().rate()) {
                                continue;
                            }
                            description.sample_rate = decoded.spec().rate();
                            description.channels = decoded.spec().channels().count() as u32;
                            decoded.copy_to_vec_interleaved(&mut interleaved);
                            let frames = interleaved.len() as u64 / u64::from(description.channels.max(1));
                            if frames == 0 {
                                continue;
                            }
                            let rate = u64::from(description.sample_rate.max(1));
                            let bytes = interleaved.iter().flat_map(|sample| sample.to_ne_bytes());
                            ((frames * SECOND as u64 / rate) as Micros, bytes.collect())
                        },
                    };
                    if !started {
                        started = true;
                        self.start(vec![description.clone()], duration)?;
                    }
                    self.add(&mut vec![Piece::Sample(1, Sample {
                        pts,
                        duration: length,
                        key: true,
                        data,
                        alpha: None,
                    })])?;
                }
            })();
            if !started && !matches!(result, Err(Stop::Interrupted)) {
                return Err(FAILED);
            }
            let target = match result {
                Ok(()) => {
                    if self.file.state().seek.is_some() { self.seek_target() } else { self.at_end()? }
                },
                Err(Stop::Interrupted) => self.seek_target(),
                Err(error) => return Err(error),
            };
            let Some(target) = target else {
                return Ok(());
            };
            let from = target + self.file.source.ahead(target).0;
            self.jump();
            let to = SeekTo::Time {
                time: Time::try_from_secs_f64(crate::format::seconds(from)).unwrap_or_default(),
                track_id: Some(id),
            };
            if format.seek(SeekMode::Accurate, to).is_err() && self.file.state().closed {
                return Ok(());
            }
            if let Some(decoder) = &mut decoder {
                decoder.reset();
            }
        }
    }
}

/// For Symphonia, which reads as from a file on disk.
struct ByteReader {
    file: Arc<File>,
    report: Reporter,
    at: u64,
}

impl Read for ByteReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let data = self
            .file
            .read(&self.report, self.at, buffer.len(), true)
            .map_err(|_| io::Error::other("interrupted"))?;
        buffer[..data.len()].copy_from_slice(&data);
        self.at += data.len() as u64;
        Ok(data.len())
    }
}

impl Seek for ByteReader {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => self.at.checked_add_signed(offset),
            SeekFrom::End(offset) => {
                self.byte_len().and_then(|size| size.checked_add_signed(offset))
            },
        };
        self.at = position.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

impl SymphoniaSource for ByteReader {
    fn is_seekable(&self) -> bool {
        self.byte_len().is_some()
    }

    fn byte_len(&self) -> Option<u64> {
        self.file.state().size
    }
}
