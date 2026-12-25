//! Media Source Extensions without the JavaScript side: what a page appended, sorted by time.
//!
//! Each track is kept as groups of samples that start with one at which decoding can begin.
//! New groups replace what they overlap, as when a page switches to another quality.

use std::ops::Range;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use servo_malloc_size_of::{MallocSizeOf, MallocSizeOfOps};

use crate::demux::{Piece, StreamParser};
use crate::format::{Invalid, Kind, Micros, SECOND, Sample, Track, micros, seconds};

/// Pages are told to remove something if they append more than this. They then do, and ask for
/// less. Other browsers allow about 150 MB of video.
const VIDEO_BYTES: usize = 100 << 20;
const AUDIO_BYTES: usize = 12 << 20;

/// How much before the current position is kept when room is needed.
const KEEP_BEHIND: Micros = 5 * SECOND;

/// A gap this long does not stop playback. Tracks rarely fit together to the microsecond.
const SMALL_GAP: Micros = 100_000;

pub struct MediaSource {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    buffers: Vec<Buffer>,
    next_buffer: u64,
    duration: Option<Micros>,
    ended: bool,
    closed: bool,
    position: Micros,
    /// The position when the others were last woken because of it.
    told: Micros,
    /// Grows with every change, so that none is missed.
    version: u64,
}

struct Buffer {
    id: u64,
    parser: StreamParser,
    started: bool,
    /// The tracks of this buffer, by their ids in the stream.
    tracks: Vec<TrackBuffer>,
    offset: Micros,
    window: Range<Micros>,
    /// In `sequence` mode, where the next group of samples goes.
    sequence: Option<Option<Micros>>,
    /// Where the samples of the current segment end.
    group_end: Micros,
}

struct TrackBuffer {
    id: u32,
    track: Arc<Track>,
    groups: Vec<Group>,
    next_group: u64,
    bytes: usize,
    /// No sample ends after this.
    highest_end: Micros,
    /// The group that is being appended to.
    open: Option<u64>,
}

struct Group {
    id: u64,
    start: Micros,
    end: Micros,
    track: Arc<Track>,
    samples: Vec<Sample>,
}

/// What a sample takes. Without what is around the data, tiny samples would seem to take nothing.
fn size(sample: &Sample) -> usize {
    sample.data.len() + size_of::<Sample>()
}

impl Group {
    fn bytes(&self) -> usize {
        self.samples.iter().map(size).sum()
    }
}

#[derive(Debug, PartialEq)]
pub enum AppendError {
    /// What was appended is not what it says it is.
    Decode,
    /// There is no room, and nothing that could go.
    Full,
}

/// What became known by appending.
#[derive(Debug, Default)]
pub struct Appended {
    /// The first start of this buffer: whether it has sound, and pictures.
    pub started: Option<(bool, bool)>,
    /// The duration that the stream gives.
    pub duration: Option<f64>,
}

/// Where a decoder is in a track.
#[derive(Clone, Debug, Default)]
pub struct Cursor {
    group: Option<(u64, usize)>,
    /// The end of the last sample that was read.
    end: Micros,
}

impl Cursor {
    pub fn end(&self) -> Micros {
        self.end
    }

    /// Which group it reads.
    pub fn group(&self) -> Option<u64> {
        self.group.map(|(id, _)| id)
    }

    /// Goes on with the group after this one.
    pub fn skip_group(&mut self) {
        if let Some((_, position)) = &mut self.group {
            *position = usize::MAX;
        }
    }
}

pub enum Next {
    Sample(Arc<Track>, Sample),
    /// It has not been appended yet.
    Missing,
    /// There is nothing after this.
    End,
}

/// Only what was appended, which is by far the most.
impl MallocSizeOf for MediaSource {
    fn size_of(&self, _: &mut MallocSizeOfOps) -> usize {
        self.bytes()
    }
}

impl Default for MediaSource {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaSource {
    pub fn new() -> Self {
        Self {
            state: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn with<T>(&self, buffer: u64, change: impl FnOnce(&mut Buffer) -> T) -> Option<T> {
        let mut state = self.state();
        let result = state
            .buffers
            .iter_mut()
            .find(|candidate| candidate.id == buffer)
            .map(change);
        state.version += 1;
        self.changed.notify_all();
        result
    }

    fn read<T>(&self, buffer: u64, read: impl FnOnce(&Buffer) -> T) -> Option<T> {
        let state = self.state();
        state.buffers.iter().find(|candidate| candidate.id == buffer).map(read)
    }

    pub fn add_buffer(&self, parser: StreamParser) -> u64 {
        let mut state = self.state();
        state.next_buffer += 1;
        let id = state.next_buffer;
        state.buffers.push(Buffer {
            id,
            parser,
            started: false,
            tracks: Vec::new(),
            offset: 0,
            window: 0..Micros::MAX,
            sequence: None,
            group_end: 0,
        });
        id
    }

    pub fn remove_buffer(&self, buffer: u64) {
        self.state().buffers.retain(|candidate| candidate.id != buffer);
        self.wake();
    }

    pub fn set_offset(&self, buffer: u64, offset: f64) {
        self.with(buffer, |buffer| {
            buffer.offset = micros(offset);
            if let Some(start) = &mut buffer.sequence {
                *start = Some(micros(offset));
            }
        });
    }

    /// The offset, which `sequence` mode changes by itself.
    pub fn offset(&self, buffer: u64) -> f64 {
        self.read(buffer, |buffer| seconds(buffer.offset)).unwrap_or(0.0)
    }

    pub fn set_window(&self, buffer: u64, start: f64, end: f64) {
        self.with(buffer, |buffer| buffer.window = micros(start)..micros(end));
    }

    pub fn set_sequence(&self, buffer: u64, sequence: bool) {
        self.with(buffer, |buffer| {
            buffer.sequence = sequence.then_some(Some(buffer.group_end));
        });
    }

    pub fn change_type(&self, buffer: u64, parser: StreamParser) {
        self.with(buffer, |buffer| buffer.parser = parser);
    }

    pub fn in_segment(&self, buffer: u64) -> bool {
        self.read(buffer, |buffer| buffer.parser.in_segment()).unwrap_or(false)
    }

    pub fn abort(&self, buffer: u64) {
        self.with(buffer, |buffer| {
            buffer.parser.reset();
            buffer.tracks.iter_mut().for_each(|track| track.open = None);
        });
    }

    /// Makes room for this many bytes, if there is need to and if it can be done.
    pub fn make_room(&self, buffer: u64, bytes: usize) -> Result<(), AppendError> {
        let mut state = self.state();
        let keep_from = state.position - KEEP_BEHIND;
        let Some(buffer) = state.buffers.iter_mut().find(|candidate| candidate.id == buffer) else {
            return Ok(());
        };
        let video = buffer.tracks.iter().any(|track| track.track.codec.kind() == Kind::Video);
        let limit = if video { VIDEO_BYTES } else { AUDIO_BYTES };
        let used = |buffer: &Buffer| buffer.tracks.iter().map(|track| track.bytes).sum::<usize>();
        // A single large piece must be possible, whatever the limit is.
        if used(buffer) == 0 || used(buffer) + bytes <= limit {
            return Ok(());
        }
        for track in &mut buffer.tracks {
            track.remove(Micros::MIN..keep_from, false);
        }
        if used(buffer) + bytes <= limit {
            Ok(())
        } else {
            Err(AppendError::Full)
        }
    }

    pub fn append(&self, id: u64, data: Bytes) -> Result<Appended, AppendError> {
        let mut state = self.state();
        let state = &mut *state;
        let mut appended = Appended::default();
        let Some(buffer) = state.buffers.iter_mut().find(|candidate| candidate.id == id) else {
            return Ok(appended);
        };
        let mut pieces = Vec::new();
        let parsed = buffer.parser.push(data, &mut pieces);
        for piece in pieces {
            match piece {
                Piece::Start { tracks, duration } => {
                    buffer.start(tracks).map_err(|_| AppendError::Decode)?;
                    if !buffer.started {
                        buffer.started = true;
                        let has = |kind| buffer.tracks.iter().any(|t| t.track.codec.kind() == kind);
                        appended.started = Some((has(Kind::Audio), has(Kind::Video)));
                        appended.duration = Some(duration.map_or(f64::INFINITY, seconds));
                    }
                },
                Piece::Sample(track, sample) => buffer.add(track, sample),
            }
        }
        state.version += 1;
        self.changed.notify_all();
        parsed.map(|()| appended).map_err(|_| AppendError::Decode)
    }

    pub fn remove(&self, buffer: u64, range: Range<f64>) {
        self.with(buffer, |buffer| {
            for track in &mut buffer.tracks {
                track.remove(micros(range.start)..micros(range.end), true);
            }
        });
    }

    pub fn set_duration(&self, duration: f64) {
        self.state().duration = duration.is_finite().then(|| micros(duration));
        self.wake();
    }

    pub fn duration(&self) -> Option<Micros> {
        self.state().duration
    }

    pub fn set_ended(&self, ended: bool) {
        self.state().ended = ended;
        self.wake();
    }

    /// The end of the last sample of all.
    pub fn highest_end(&self) -> f64 {
        let state = self.state();
        let ends = state.buffers.iter().flat_map(|buffer| &buffer.tracks);
        seconds(ends.filter_map(|track| Some(track.groups.last()?.end)).max().unwrap_or(0))
    }

    /// Where it ends once everything is there. This is the duration, unless a lot is missing.
    pub fn end(&self) -> Option<Micros> {
        let last = micros(self.highest_end());
        match self.duration() {
            Some(duration) if last > duration - SECOND / 2 => Some(duration),
            _ => Some(last),
        }
        .filter(|end| *end > 0)
    }

    pub fn buffered(&self, buffer: u64) -> Vec<Range<f64>> {
        let state = self.state();
        let Some(buffer) = state.buffers.iter().find(|candidate| candidate.id == buffer) else {
            return Vec::new();
        };
        to_seconds(buffer.buffered(state.ended))
    }

    /// Where all buffers have something.
    pub fn buffered_by_all(&self) -> Vec<Range<f64>> {
        to_seconds(self.state().buffered())
    }

    // What the player uses.

    /// To be asked before looking at anything that [`MediaSource::wait`] waits for.
    pub fn version(&self) -> u64 {
        self.state().version
    }

    /// Waits until something has changed since that version, or [`MediaSource::wake`] was called.
    pub fn wait(&self, version: u64, time: Duration) {
        let state = self.state();
        let _ = self
            .changed
            .wait_timeout_while(state, time, |state| state.version == version);
    }

    pub fn wake(&self) {
        self.state().version += 1;
        self.changed.notify_all();
    }

    pub fn close(&self) {
        self.state().closed = true;
        self.wake();
    }

    pub fn set_position(&self, position: Micros) {
        let mut state = self.state();
        state.position = position;
        // Only who puts samples in cares, and not about every step. But small ones add up.
        let far = state.told.abs_diff(position) > SECOND as u64 / 4;
        if far {
            state.told = position;
        }
        drop(state);
        if far {
            self.wake();
        }
    }

    pub fn position(&self) -> Micros {
        self.state().position
    }

    pub fn is_closed(&self) -> bool {
        self.state().closed
    }

    /// Puts tracks and samples in directly, for files.
    pub fn feed(&self, buffer: u64, piece: Piece) -> Result<(), Invalid> {
        self.with(buffer, |buffer| {
            match piece {
                Piece::Start { tracks, .. } => {
                    buffer.start(tracks)?;
                    buffer.started = true;
                },
                Piece::Sample(track, sample) => buffer.add(track, sample),
            }
            Ok(())
        })
        .unwrap_or(Ok(()))
    }

    /// For files: how many bytes are kept, after dropping what was shown a while ago if there
    /// are more than this.
    pub fn trim(&self, buffer: u64, limit: usize) -> usize {
        let mut state = self.state();
        let from = state.position - KEEP_BEHIND;
        let Some(buffer) = state.buffers.iter_mut().find(|candidate| candidate.id == buffer) else {
            return 0;
        };
        let used = |buffer: &Buffer| buffer.tracks.iter().map(|track| track.bytes).sum();
        if used(buffer) > limit {
            for track in &mut buffer.tracks {
                track.remove(Micros::MIN..from, false);
            }
        }
        used(buffer)
    }

    /// The first track with sound and the first with pictures, once every buffer has started.
    pub fn tracks(&self) -> Option<Vec<Arc<Track>>> {
        let state = self.state();
        if state.buffers.is_empty() || !state.buffers.iter().all(|buffer| buffer.started) {
            return None;
        }
        Some(
            [Kind::Audio, Kind::Video]
                .into_iter()
                .filter_map(|kind| Some(state.track(kind)?.track.clone()))
                .collect(),
        )
    }

    /// Goes to where decoding has to start to show what is at this time.
    pub fn seek(&self, time: Micros) -> Cursor {
        Cursor { group: None, end: time }
    }

    /// This time, or if everything ends before it, the time of the last sample.
    pub fn last_before(&self, kind: Kind, time: Micros) -> Micros {
        let state = self.state();
        let last = state.track(kind).and_then(|track| track.groups.last());
        match last {
            Some(group) if state.ended && group.end <= time => {
                group.samples.iter().map(|sample| sample.pts).max().unwrap_or(time)
            },
            _ => time,
        }
    }

    /// Whether there is a later start for a decoder than where it is, for this time.
    pub fn can_skip(&self, kind: Kind, cursor: &Cursor, time: Micros) -> bool {
        self.state().track(kind).is_some_and(|track| {
            track
                .groups
                .iter()
                .rev()
                .find(|group| group.start <= time)
                .is_some_and(|group| group.start > cursor.end && group.end > time)
        })
    }

    pub fn bytes(&self) -> usize {
        let state = self.state();
        state.buffers.iter().flat_map(|buffer| &buffer.tracks).map(|track| track.bytes).sum()
    }

    pub fn next(&self, kind: Kind, cursor: &mut Cursor) -> Next {
        let state = self.state();
        if state.closed {
            return Next::End;
        }
        let Some(track) = state.track(kind) else {
            return if state.ended { Next::End } else { Next::Missing };
        };
        if let Some((id, position)) = &mut cursor.group
            && let Some(group) = track.groups.iter().find(|group| group.id == *id)
        {
            if *position == usize::MAX {
                // Skipped. It may have grown since the last time.
                cursor.end = cursor.end.max(group.end);
            }
            if let Some(sample) = group.samples.get(*position) {
                *position += 1;
                cursor.end = cursor.end.max(sample.end());
                return Next::Sample(group.track.clone(), sample.clone());
            }
            if track.open == Some(group.id) && !track.follows(group.end) && !state.ended {
                return Next::Missing;
            }
        }
        // The group ended, was replaced, or there has been none yet.
        let after = track.groups.partition_point(|group| group.end <= cursor.end);
        let group = track.groups.get(after).filter(|group| {
            group.start <= cursor.end + SMALL_GAP.max(state.gap_at(cursor.end))
                && cursor.group.is_none_or(|(id, position)| group.id != id || position == 0)
        });
        match group {
            Some(group) => {
                let sample = group.samples[0].clone();
                cursor.group = Some((group.id, 1));
                cursor.end = cursor.end.max(sample.end());
                Next::Sample(group.track.clone(), sample)
            },
            None if state.ended && after >= track.groups.len() => Next::End,
            None => Next::Missing,
        }
    }

    /// Where the group ends that is being read.
    pub fn end_of(&self, kind: Kind, cursor: &Cursor) -> Option<Micros> {
        let state = self.state();
        let groups = &state.track(kind)?.groups;
        groups.iter().find(|group| Some(group.id) == cursor.group()).map(|group| group.end)
    }

    /// How much there is from here on without a gap in all tracks, and whether that is all
    /// there will be.
    pub fn ahead(&self, time: Micros) -> (Micros, bool) {
        let state = self.state();
        let range = state
            .buffered()
            .into_iter()
            .find(|range| {
                range.start <= time + SMALL_GAP.max(state.gap_at(time)) && range.end > time
            });
        let last = state.ended && range.as_ref().is_none_or(|range| Some(range) == state.buffered().last());
        (range.map_or(0, |range| range.end - time), last)
    }
}

impl State {
    fn track(&self, kind: Kind) -> Option<&TrackBuffer> {
        self.buffers
            .iter()
            .flat_map(|buffer| &buffer.tracks)
            .find(|track| track.track.codec.kind() == kind)
    }

    /// At the very start, a stream may begin a little later than zero.
    fn gap_at(&self, time: Micros) -> Micros {
        if time < SMALL_GAP { SECOND / 2 } else { 0 }
    }

    fn buffered(&self) -> Vec<Range<Micros>> {
        let mut buffers = self.buffers.iter().filter(|buffer| buffer.started);
        let Some(first) = buffers.next() else {
            return Vec::new();
        };
        let end = |ranges: &[Range<Micros>]| ranges.last().map_or(0, |range| range.end);
        let mut all = first.buffered(self.ended);
        for buffer in buffers {
            let mut ranges = buffer.buffered(self.ended);
            if self.ended {
                // The shorter one is taken to go on to the end.
                let last = end(&all).max(end(&ranges));
                for ranges in [&mut all, &mut ranges] {
                    if let Some(range) = ranges.last_mut() {
                        range.end = last;
                    }
                }
            }
            all = both(&all, &ranges);
        }
        all
    }
}

impl Buffer {
    fn start(&mut self, tracks: Vec<Track>) -> Result<(), Invalid> {
        if tracks.is_empty() {
            return Err(Invalid("no track that can be played"));
        }
        if self.tracks.is_empty() {
            self.tracks = tracks.into_iter().map(TrackBuffer::new).collect();
            return Ok(());
        }
        // The same tracks as before, perhaps in another size or codec.
        let single = tracks.len() == 1;
        for track in tracks {
            let Some(own) = self.tracks.iter_mut().find(|own| {
                own.track.codec.kind() == track.codec.kind() && (single || own.id == track.id)
            }) else {
                return Err(Invalid("other tracks than before"));
            };
            own.id = track.id;
            own.open = None;
            if *own.track != track {
                own.track = Arc::new(track);
            }
        }
        Ok(())
    }

    fn add(&mut self, id: u32, mut sample: Sample) {
        if let Some(start @ Some(_)) = &mut self.sequence {
            self.offset = start.take().unwrap().saturating_sub(sample.pts);
        }
        sample.pts = sample.pts.saturating_add(self.offset);
        self.group_end = self.group_end.max(sample.end());
        let Some(track) = self.tracks.iter_mut().find(|track| track.id == id) else {
            return;
        };
        // The offset of streams is often a little off, which must not cost the first sample.
        let outside = sample.pts + SMALL_GAP < self.window.start
            || (self.window.start > 0 && sample.pts < self.window.start)
            || sample.end() > self.window.end;
        if outside {
            track.open = None;
            return;
        }
        track.add(sample);
    }

    fn buffered(&self, ended: bool) -> Vec<Range<Micros>> {
        let mut tracks = self.tracks.iter().map(TrackBuffer::buffered);
        let Some(first) = tracks.next() else {
            return Vec::new();
        };
        tracks.fold(first, |mut all, mut ranges| {
            if ended && let (Some(one), Some(other)) = (all.last_mut(), ranges.last_mut()) {
                one.end = one.end.max(other.end);
                other.end = one.end;
            }
            both(&all, &ranges)
        })
    }
}

impl TrackBuffer {
    fn new(track: Track) -> Self {
        Self {
            id: track.id,
            track: Arc::new(track),
            groups: Vec::new(),
            next_group: 0,
            bytes: 0,
            highest_end: Micros::MIN,
            open: None,
        }
    }

    fn position(&self, id: Option<u64>) -> Option<usize> {
        // It is nearly always the last one.
        self.groups.iter().rposition(|group| Some(group.id) == id)
    }

    /// Whether a group starts where this one ends.
    fn follows(&self, end: Micros) -> bool {
        self.groups
            .iter()
            .rev()
            .take_while(|group| group.start + SMALL_GAP >= end)
            .any(|group| group.start <= end + SMALL_GAP && group.end > end)
    }

    fn add(&mut self, sample: Sample) {
        let open = self.position(self.open);
        // Decoding cannot start here, and what comes before is not there.
        if !sample.key && open.is_none() {
            return;
        }
        let (start, end) = (sample.pts, sample.end());
        // Another segment than the one before may follow without a start.
        if let Some(open) = open
            && !sample.key
            && (start > self.groups[open].end + SECOND || end < self.groups[open].start)
        {
            self.open = None;
            return;
        }
        let group = match open {
            Some(open) if !sample.key => open,
            _ => {
                self.next_group += 1;
                let id = self.next_group;
                self.open = Some(id);
                self.make_way(start..end, id);
                let position = self.groups.partition_point(|group| group.start < start);
                self.groups.insert(position, Group {
                    id,
                    start,
                    end: start,
                    track: self.track.clone(),
                    samples: Vec::new(),
                });
                position
            },
        };
        let id = self.groups[group].id;
        if end > self.groups[group].end && group + 1 < self.groups.len() {
            self.make_way(self.groups[group].end..end, id);
        }
        let Some(group) = self.position(Some(id)) else {
            return;
        };
        self.bytes += size(&sample);
        self.highest_end = self.highest_end.max(end);
        let group = &mut self.groups[group];
        group.end = group.end.max(end);
        group.samples.push(sample);
    }

    /// Drops what is in this range, except in one group.
    fn make_way(&mut self, range: Range<Micros>, except: u64) {
        // Nearly always, what is added goes after everything. There can be very many groups.
        if self.highest_end <= range.start.saturating_add(1_000) {
            return;
        }
        let mut freed = 0;
        self.groups.retain_mut(|group| {
            // Rounding makes samples overlap by a microsecond or so.
            if group.id == except
                || group.end <= range.start + 1_000
                || group.start + 1_000 >= range.end
            {
                return true;
            }
            let before = group.bytes();
            if group.start < range.start {
                group.cut(range.start + 1_000);
            } else {
                group.samples.clear();
            }
            freed += before - group.bytes();
            !group.samples.is_empty()
        });
        self.bytes -= freed;
    }

    /// `exact` cuts groups in two. Otherwise, only whole ones go.
    fn remove(&mut self, range: Range<Micros>, exact: bool) {
        let mut freed = 0;
        let open = self.open;
        self.groups.retain_mut(|group| {
            if group.end <= range.start || group.start >= range.end {
                return true;
            }
            let before = group.bytes();
            if group.start < range.start {
                if exact {
                    group.cut(range.start);
                }
            } else if exact || (group.end <= range.end && open != Some(group.id)) {
                group.samples.clear();
            }
            freed += before - group.bytes();
            !group.samples.is_empty()
        });
        self.bytes -= freed;
        if exact && self.position(open).is_none() {
            self.open = None;
        }
    }

    fn buffered(&self) -> Vec<Range<Micros>> {
        let mut ranges: Vec<Range<Micros>> = Vec::new();
        for group in &self.groups {
            match ranges.last_mut() {
                Some(last) if group.start <= last.end + SMALL_GAP => {
                    last.end = last.end.max(group.end);
                },
                _ => ranges.push(group.start..group.end),
            }
        }
        // As if the first sample was at zero, as pages expect.
        if let Some(first) = ranges.first_mut()
            && (1..SMALL_GAP).contains(&first.start)
        {
            first.start = 0;
        }
        ranges
    }
}

impl Group {
    /// Keeps what can be decoded without the samples that are shown from this time on.
    fn cut(&mut self, from: Micros) {
        let keep = self
            .samples
            .iter()
            .position(|sample| sample.end() > from)
            .unwrap_or(self.samples.len());
        self.samples.truncate(keep);
        self.end = self.samples.iter().map(Sample::end).max().unwrap_or(self.start);
    }
}

fn both(one: &[Range<Micros>], other: &[Range<Micros>]) -> Vec<Range<Micros>> {
    one.iter()
        .flat_map(|one| {
            other
                .iter()
                .map(|other| one.start.max(other.start)..one.end.min(other.end))
        })
        .filter(|range| range.start < range.end)
        .collect()
}

fn to_seconds(ranges: Vec<Range<Micros>>) -> Vec<Range<f64>> {
    ranges
        .into_iter()
        .map(|range| seconds(range.start)..seconds(range.end))
        .collect()
}

/// The parser for a stream of this kind, or `None` if it is not one that can be appended.
pub fn parser(container: &str) -> Option<StreamParser> {
    match container {
        "video/mp4" | "audio/mp4" => Some(StreamParser::Mp4(Default::default())),
        "video/webm" | "audio/webm" => Some(StreamParser::WebM(Default::default())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A decoder that failed goes on with the group after the damaged one, also if that one was
    /// still being appended to at the time.
    #[test]
    fn skips_a_group() {
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/files/video.frag.mp4");
        let data = std::fs::read(file).unwrap();
        // Only the first group is in 10,000 bytes, and can still grow.
        for first in [data.len(), 10_000] {
            let source = MediaSource::new();
            let buffer = source.add_buffer(parser("video/mp4").unwrap());
            source.append(buffer, data[..first].to_vec().into()).unwrap();
            let mut cursor = source.seek(0);
            for _ in 0..3 {
                assert!(matches!(source.next(Kind::Video, &mut cursor), Next::Sample(..)));
            }
            cursor.skip_group();
            if first < data.len() {
                assert!(matches!(source.next(Kind::Video, &mut cursor), Next::Missing));
                source.append(buffer, data[first..].to_vec().into()).unwrap();
            }
            // Groups start at 0.08, 1.08, 2.08 and so on.
            match source.next(Kind::Video, &mut cursor) {
                Next::Sample(_, sample) => {
                    assert!(sample.key && (1_000_000..1_200_000).contains(&sample.pts), "{}", sample.pts);
                },
                Next::Missing => panic!("missing, with {first} bytes at first"),
                Next::End => panic!("the end"),
            }
        }
    }
}
