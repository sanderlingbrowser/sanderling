//! Turns packets of sound, which come early, late, twice or never, into sound without gaps. It
//! waits as long as the network makes necessary, plays a little faster or slower to change that,
//! and guesses what is missing.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use bytes::Bytes;

use crate::decode::{Failed, Sound};
use crate::format::{Micros, SECOND};
use crate::stretch::{Frame, Stretch};

const RATE: usize = 48_000;
/// What is asked for at a time: 10 ms.
pub const PIECE: usize = RATE / 100;
const fn milliseconds(time: usize) -> usize {
    RATE / 1000 * time
}

/// 5 s, usually.
const MOST_ARRIVALS: usize = 250;
const MOST_PACKETS: usize = 500;
const LEAST_WAIT: usize = milliseconds(40);
const MOST_WAIT: usize = milliseconds(600);
/// After that a guess sounds like a machine.
const LONGEST_GUESS: usize = milliseconds(100);
/// Decoders make guesses only in multiples of this.
const SHORTEST_GUESS: usize = RATE / 400;
/// A longer gap is another recording, or something that nobody wants to wait for.
const LONGEST_GAP: u64 = milliseconds(1000) as u64;

/// What the decoder does. See [`crate::LiveAudio`].
pub trait Decode {
    fn decode(&mut self, data: &Bytes, out: &mut Sound) -> Result<(), Failed>;
    fn conceal(
        &mut self,
        missing: Micros,
        next: Option<&Bytes>,
        out: &mut Sound,
    ) -> Result<(), Failed>;
}

impl Decode for crate::LiveAudio {
    fn decode(&mut self, data: &Bytes, out: &mut Sound) -> Result<(), Failed> {
        self.decode(data, out)
    }

    fn conceal(
        &mut self,
        missing: Micros,
        next: Option<&Bytes>,
        out: &mut Sound,
    ) -> Result<(), Failed> {
        self.conceal(missing, next, out)
    }
}

/// For `getStats()`, in samples.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BufferStats {
    pub given: u64,
    pub concealed: u64,
    /// Of those, the ones that were nothing at all.
    pub silent: u64,
    pub concealments: u64,
    pub discarded: u64,
    pub inserted: u64,
    pub removed: u64,
    /// The time that all samples have waited together, in seconds.
    pub delay: f64,
    pub target_delay: f64,
}

pub struct Buffer {
    packets: BTreeMap<u64, (Bytes, Option<Duration>)>,
    /// Which time is decoded next.
    next: Option<u64>,
    ready: VecDeque<Frame>,
    stretch: Stretch,
    speed: f64,
    /// Since something was added.
    pieces: u32,
    /// How long a packet is.
    length: usize,
    /// Filled up before it goes on.
    waits: bool,
    /// How much was guessed because nothing had come.
    guessed: usize,
    /// When each packet came, less when it should have, in samples since the first one.
    arrivals: VecDeque<i64>,
    start: Option<(Instant, u64)>,
    /// How much more is wanted, for pictures that come later.
    pub extra: usize,
    /// How much waits, on average.
    level: f64,
    /// The time of a packet, and when the other side made it.
    captured: Option<(u64, Duration)>,
    pub stats: BufferStats,
    sound: Sound,
}

impl Buffer {
    pub fn new() -> Self {
        Self {
            packets: BTreeMap::new(),
            next: None,
            ready: VecDeque::new(),
            stretch: Stretch::quick(RATE as u32),
            speed: 1.0,
            pieces: 0,
            length: milliseconds(20),
            waits: true,
            guessed: 0,
            arrivals: VecDeque::new(),
            start: None,
            extra: 0,
            level: 0.0,
            captured: None,
            stats: BufferStats::default(),
            sound: Sound { samples: Vec::new(), channels: 2, rate: RATE as u32 },
        }
    }

    pub fn push(&mut self, now: Instant, time: u64, data: Bytes, captured: Option<Duration>) {
        let (start, first) = *self.start.get_or_insert((now, time));
        let should = time.wrapping_sub(first) as i64;
        let came = (now.saturating_duration_since(start).as_secs_f64() * RATE as f64) as i64;
        // Another recording goes on elsewhere.
        if (self.arrivals.back()).is_some_and(|last| (came - should - last).unsigned_abs() > LONGEST_GAP) {
            self.arrivals.clear();
        }
        self.arrivals.push_back(came.saturating_sub(should));
        if self.arrivals.len() > MOST_ARRIVALS {
            self.arrivals.pop_front();
        }
        if self.packets.len() >= MOST_PACKETS {
            self.packets.pop_first();
            self.stats.discarded += self.length as u64;
        }
        self.packets.insert(time, (data, captured));
    }

    /// Whether there is nothing to play for now.
    pub fn is_empty(&self) -> bool {
        self.packets.is_empty() && self.ready.is_empty() && self.waits
    }

    /// How long sound has to wait so that nearly all of it comes in time.
    fn target(&self) -> usize {
        let mut sorted: Vec<_> = self.arrivals.iter().copied().collect();
        sorted.sort_unstable();
        let late = match &*sorted {
            [] => 0,
            sorted => sorted[(sorted.len() - 1) * 97 / 100] - sorted[0],
        };
        // A packet is only there when all of it is.
        let wait = late.max(0) as usize + self.length + 2 * PIECE;
        (wait + self.extra).clamp(LEAST_WAIT, MOST_WAIT)
    }

    /// What has come and was not played.
    fn waiting(&self) -> usize {
        let first = self.packets.first_key_value().map(|(time, _)| *time);
        let last = self.packets.last_key_value().map(|(time, _)| *time);
        let packets = match (first, last) {
            (Some(first), Some(last)) => {
                let gap = first.saturating_sub(self.next.unwrap_or(first));
                let gap = if gap > LONGEST_GAP { 0 } else { gap.saturating_sub(self.guessed as u64) };
                (last - first).min(10 * LONGEST_GAP) as usize + gap as usize + self.length
            },
            _ => 0,
        };
        packets + self.ready.len() + self.stretch.waiting()
    }

    /// The moment of the other side, in seconds, that comes out next.
    pub fn moment(&self) -> Option<f64> {
        let (time, captured) = self.captured?;
        let playing = self.next? as i64 - (self.ready.len() + self.stretch.waiting()) as i64;
        Some(captured.as_secs_f64() + (playing - time as i64) as f64 / RATE as f64)
    }

    /// Puts the next 10 ms into `out`, whatever there is.
    pub fn pull(&mut self, decoder: &mut dyn Decode, out: &mut Vec<Frame>) {
        out.clear();
        let target = self.target();
        let waiting = self.waiting();
        self.level += (waiting as f64 - self.level) / 10.0;
        if self.waits && waiting >= target {
            self.waits = false;
            self.level = waiting as f64;
        }
        self.stats.given += PIECE as u64;
        self.stats.delay += waiting as f64 / RATE as f64 * PIECE as f64;
        self.stats.target_delay += target as f64 / RATE as f64 * PIECE as f64;
        if self.waits {
            out.extend(self.ready.drain(..));
            self.silence(PIECE - out.len().min(PIECE));
            out.resize(PIECE, [0.0; 2]);
            return;
        }
        // Much too much, as after the computer has slept.
        while self.waiting() > target + 2 * LONGEST_GAP as usize {
            let Some((time, _)) = self.packets.pop_first() else { break };
            self.stats.discarded += self.length as u64;
            self.next = Some(time + self.length as u64);
        }
        self.set_speed(target as f64);
        self.pieces += 1;
        // Too little is there to play it slower, so now and then something is added.
        if self.speed < 1.0 && self.waiting() < milliseconds(80) && !self.packets.is_empty() {
            self.speed = 1.0;
            if self.pieces >= 5 && self.ready.is_empty() && self.stretch.waiting() == 0 {
                self.pieces = 0;
                self.guess(decoder);
                // It stands for nothing that is missing.
                self.guessed = 0;
            }
        }
        // Every round takes a packet, or fills in at least 2.5 ms.
        while self.ready.len() < PIECE {
            if !self.more(decoder) {
                break;
            }
        }
        let count = self.ready.len().min(PIECE);
        out.extend(self.ready.drain(..count));
        self.silence(PIECE - count);
        out.resize(PIECE, [0.0; 2]);
    }

    fn silence(&mut self, count: usize) {
        self.stats.concealed += count as u64;
        self.stats.silent += count as u64;
        self.guessed += count;
    }

    fn set_speed(&mut self, target: f64) {
        let margin = (target / 4.0).max(milliseconds(20) as f64);
        self.speed = if self.level > target + margin * 6.0 {
            1.3
        } else if self.level > target + margin || (self.speed > 1.0 && self.level > target) {
            1.08
        } else if self.level < target - milliseconds(15) as f64
            || (self.speed < 1.0 && self.level < target)
        {
            0.92
        } else {
            1.0
        };
    }

    /// Makes `ready` longer. False if there is nothing left to make it from.
    fn more(&mut self, decoder: &mut dyn Decode) -> bool {
        let Some(&time) = self.packets.keys().next() else {
            return self.guess(decoder);
        };
        let next = *self.next.get_or_insert(time);
        if time < next {
            // Its place was filled in already.
            self.packets.pop_first();
            if next - time > LONGEST_GAP {
                // Another recording has begun.
                self.next = None;
            } else {
                self.stats.discarded += self.length as u64;
            }
            return true;
        }
        // Nothing was sent, and for that time a guess was heard already.
        let mut gap = time - next;
        let heard = gap.min(self.guessed as u64);
        self.guessed = 0;
        self.next = Some(next + heard);
        gap -= heard;
        if gap > LONGEST_GAP {
            gap = 0;
        }
        // At most 120 ms, in steps of 2.5 ms. Nobody hears a shorter gap, and what is longer than
        // the gap would take the place of the packet behind it, and then of each one after that.
        if gap >= SHORTEST_GUESS as u64 {
            let length = (gap as usize).min(5760) / SHORTEST_GUESS * SHORTEST_GUESS;
            let data = &self.packets[&time].0;
            let data = (length <= self.length).then_some(data);
            let result = decoder.conceal(length as i64 * SECOND / RATE as i64, data, &mut self.sound);
            self.stats.concealed += length as u64;
            self.stats.concealments += 1;
            if result.is_err() {
                self.sound.samples.clear();
            }
            self.sound.samples.resize(length * self.sound.channels as usize, 0.0);
            self.give(1.0);
            self.next = Some(next + heard + length as u64);
            return true;
        }
        let (_, (data, captured)) = self.packets.pop_first().expect("looked at above");
        if let Some(captured) = captured {
            self.captured = Some((time, captured));
        }
        let length = match decoder.decode(&data, &mut self.sound) {
            Ok(()) => self.sound.samples.len() / self.sound.channels.max(1) as usize,
            Err(error) => {
                log::debug!("Sound of a call could not be decoded: {}", error.0);
                self.sound.samples.clear();
                self.sound.samples.resize(self.length * self.sound.channels as usize, 0.0);
                self.length
            },
        };
        if length > 0 {
            self.length = length;
        }
        self.next = Some(time + self.length as u64);
        self.give(self.speed);
        true
    }

    /// Nothing has come. It may still do so, so time stands still.
    fn guess(&mut self, decoder: &mut dyn Decode) -> bool {
        if self.stretch.waiting() > 0 {
            self.stretch.push(&[], 1.0, &mut self.ready);
            return true;
        }
        if self.guessed >= LONGEST_GUESS {
            self.waits = true;
            return false;
        }
        let missing = PIECE as i64 * SECOND / RATE as i64;
        if self.guessed == 0 {
            self.stats.concealments += 1;
        }
        self.guessed += PIECE;
        self.stats.concealed += PIECE as u64;
        if decoder.conceal(missing, None, &mut self.sound).is_err() {
            self.sound.samples.clear();
        }
        self.sound.samples.resize(PIECE * self.sound.channels as usize, 0.0);
        self.give(1.0);
        true
    }

    /// Adds what was decoded, faster or slower.
    fn give(&mut self, speed: f64) {
        let before = self.ready.len() + self.stretch.waiting();
        let mut frames: Vec<Frame> = match self.sound.channels {
            1 => self.sound.samples.iter().map(|sample| [*sample; 2]).collect(),
            channels => {
                let frames = self.sound.samples.chunks_exact(channels.max(1) as usize);
                frames.map(|frame| [frame[0], frame[1]]).collect()
            },
        };
        for sample in frames.iter_mut().flatten() {
            *sample = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
        }
        self.stretch.push(&frames, speed, &mut self.ready);
        let after = self.ready.len() + self.stretch.waiting();
        let usual = before + frames.len();
        self.stats.inserted += after.saturating_sub(usual) as u64;
        self.stats.removed += usual.saturating_sub(after) as u64;
    }
}
