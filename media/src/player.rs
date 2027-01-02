//! Plays what is in a [`MediaSource`]: one thread for sound, one for pictures, and one that
//! decides when they run and tells the page about it.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;
use servo_base::generic_channel::{self, GenericCallback, GenericSharedMemory};
use servo_base::id::PipelineId;
use servo_malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use servo_media::MediaInstanceError;
use servo_media::audio::sink::Speaker;
use servo_media::traits::MediaInstance;
use servo_media_player::metadata::Metadata;
use servo_media_player::video::{
    Buffer, VideoColor, VideoFrame, VideoFrameData, VideoFrameRenderer, planes_to_bgra,
};
use servo_media_player::{PlaybackState, Player, PlayerError, PlayerEvent, SeekLock};
use servo_media_streams::registry::MediaStreamId;

use crate::decode::{self, AudioDecoder, Picture, Sound, VideoDecoder};
use crate::file::{File, Report, Reporter};
use crate::format::{Kind, Micros, SECOND, Track, micros, seconds};
use crate::output::{self, Choice, Output};
use crate::source::{Cursor, MediaSource, Next};
use crate::stretch::{Frame, Stretch};
use crate::tap::Tap;
use crate::timer::Precise;

/// How much has to be there before playing starts, or goes on after it had to stop.
const ENOUGH: Micros = SECOND / 3;
/// With less than this it stops.
const TOO_LITTLE: Micros = SECOND / 50;
/// How often the page hears where playback is.
const TICK: Duration = Duration::from_millis(50);
/// A decoder with its pictures takes tens of megabytes, also on the graphics card, and so does
/// the connection to the card. After these times without playing, it goes: many pages have
/// videos that nobody starts, or that stop early. Starting again takes a few tenths of a second.
const KEPT_BEFORE_PLAYING: Duration = Duration::from_secs(1);
const KEPT_AT_END: Duration = Duration::from_secs(2);
const KEPT_IN_PAUSE: Duration = Duration::from_secs(15);
/// The same for the pictures of a video that plays in a hidden tab. Its sound goes on. Many people
/// only look into another tab for a moment, and coming back later takes those tenths of a second.
pub const KEPT_IN_HIDDEN_TAB: Duration =
    if cfg!(test) { Duration::from_millis(500) } else { Duration::from_secs(10) };
/// How long a script waits that reads the picture of a video nobody saw. This happens once a video.
pub const LONGEST_WAIT_FOR_PICTURE: Duration = Duration::from_millis(500);

pub type Renderer = Arc<Mutex<dyn VideoFrameRenderer>>;

struct Shared {
    /// Whose sound it is.
    page: Option<PipelineId>,
    speaker: Choice,
    source: Arc<MediaSource>,
    file: Option<Arc<File>>,
    control: Mutex<Control>,
    events: Mutex<GenericCallback<PlayerEvent>>,
    renderer: Option<Renderer>,
    tap: Tap,
    frames: AtomicU32,
    late: AtomicU32,
    /// How many pictures were shown, and the time of the last one in the film.
    shown: Mutex<(u32, Micros)>,
    #[cfg(test)]
    faults: tests::Faults,
}

struct Control {
    /// What the page wants.
    playing: bool,
    speed: f64,
    volume: f64,
    muted: bool,
    closed: bool,
    /// Counts the seeks.
    generation: u64,
    clock: Clock,
    /// The seek for which each kind has something to show, if there is that kind.
    audio: Option<u64>,
    video: Option<u64>,
    /// Whether sound can be heard at once, or there is none. Opening the device can take a
    /// third of a second, and pictures should not run ahead meanwhile.
    audible: bool,
    /// Whether there are pictures to go on with, or none are needed.
    visible: bool,
    /// Whether nobody can see the pictures: they are left out while it plays.
    out_of_sight: bool,
    /// Since when the tab is hidden. After [`KEPT_IN_HIDDEN_TAB`], this is the same.
    hidden_since: Option<Instant>,
    /// Whether pictures were left out, and none was shown since.
    outdated: bool,
}

impl Control {
    fn is_unseen(&self) -> bool {
        self.playing
            && (self.out_of_sight
                || self.hidden_since.is_some_and(|since| since.elapsed() >= KEPT_IN_HIDDEN_TAB))
    }

    /// The time stops at once, and not when `watch` gets to it. Otherwise a page that asks right
    /// after pausing gets a time that is not the last one.
    fn pause(&mut self) {
        self.playing = false;
        self.clock.change(false, self.clock.speed);
    }
}

/// Where playback is. Sound sets it right while there is some.
#[derive(Clone, Copy)]
struct Clock {
    position: Micros,
    at: Instant,
    running: bool,
    speed: f64,
}

impl Clock {
    fn now(&self) -> Micros {
        if !self.running {
            return self.position;
        }
        self.position + (self.at.elapsed().as_secs_f64() * self.speed * SECOND as f64) as Micros
    }

    fn set(&mut self, position: Micros) {
        self.position = position;
        self.at = Instant::now();
    }

    fn change(&mut self, running: bool, speed: f64) {
        self.set(self.now());
        self.running = running;
        self.speed = speed;
    }
}

impl Shared {
    fn control(&self) -> MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn change(&self, change: impl FnOnce(&mut Control)) {
        change(&mut self.control());
        self.source.wake();
    }

    fn send(&self, event: PlayerEvent) {
        let events = self.events.lock().unwrap_or_else(|error| error.into_inner());
        let _ = events.send(event);
    }

    fn fail(&self, reason: String) {
        self.send(PlayerEvent::Error(reason));
    }

    /// For the file's thread. Asks the element for bytes and waits until it fetches them.
    fn reporter(self: &Arc<Self>) -> Reporter {
        let shared = self.clone();
        Arc::new(move |report| {
            match report {
                Report::Started => {},
                Report::Length(length) => {
                    let length = Duration::from_micros(length.max(0) as u64);
                    shared.send(PlayerEvent::DurationChanged(Some(length)));
                },
                Report::Failed(reason) => shared.fail(reason.into()),
                Report::Fetch(position) => {
                    let Some((sender, receiver)) = generic_channel::channel() else {
                        return false;
                    };
                    shared.send(PlayerEvent::SeekData(position, SeekLock { lock_channel: sender }));
                    let Ok((successful, answered)) = receiver.recv() else {
                        return false;
                    };
                    if let Some(file) = &shared.file {
                        file.fetch_from(position);
                    }
                    let _ = answered.send(());
                    return successful;
                },
            }
            true
        })
    }

    /// Starts everything once it is known what there is, then keeps watch.
    fn run(self: Arc<Self>) {
        let tracks = loop {
            let version = self.source.version();
            if self.control().closed {
                return;
            }
            if let Some(tracks) = self.source.tracks() {
                break tracks;
            }
            self.source.wait(version, Duration::from_secs(60));
        };
        let find = |kind| tracks.iter().find(|track| track.codec.kind() == kind);
        let audio = find(Kind::Audio).filter(|track| decode::supports(track.codec));
        let video = find(Kind::Video)
            .filter(|track| decode::supports(track.codec) && self.renderer.is_some());
        if audio.is_none() && video.is_none() {
            return self.fail("no decoder for this file".into());
        }
        {
            let mut control = self.control();
            control.audio = audio.map(|_| u64::MAX);
            control.video = video.map(|_| u64::MAX);
            control.audible = audio.is_none();
        }
        self.send(PlayerEvent::MetadataUpdated(Metadata {
            duration: self
                .source
                .duration()
                .map(|duration| Duration::from_micros(duration.max(0) as u64)),
            width: video.map_or(0, |track| track.width),
            height: video.map_or(0, |track| track.height),
            format: String::new(),
            is_seekable: true,
            video_tracks: video.iter().map(|track| format!("{:?}", track.codec)).collect(),
            audio_tracks: audio.iter().map(|track| format!("{:?}", track.codec)).collect(),
            is_live: false,
            title: None,
        }));
        if audio.is_some() {
            let shared = self.clone();
            start("Sound", move || AudioThread::new(shared).run());
        }
        if video.is_some() {
            let shared = self.clone();
            start("Video", move || VideoThread::new(shared).run());
        }
        self.watch();
    }

    fn watch(&self) {
        #[derive(PartialEq)]
        enum Phase {
            Waiting,
            Ready { playing: bool },
            Ended,
        }
        let mut phase = Phase::Waiting;
        let mut generation = 0;
        let mut said_waiting = true;
        let mut told = Instant::now();
        loop {
            let version = self.source.version();
            let mut events = Vec::new();
            let (running, position) = {
                let mut control = self.control();
                if control.closed {
                    return;
                }
                let primed = [control.audio, control.video]
                    .iter()
                    .all(|kind| kind.is_none_or(|kind| kind == control.generation));
                let position = control.clock.now();
                let (ahead, last) = self.source.ahead(position);
                if control.generation != generation && primed {
                    generation = control.generation;
                    events.push(PlayerEvent::SeekDone(seconds(position)));
                    if phase == Phase::Ended {
                        phase = Phase::Waiting;
                    }
                }
                let current = control.generation == generation;
                if current && last && ahead <= TOO_LITTLE && primed {
                    if control.playing && phase != Phase::Ended {
                        // A little is left, which will have been played when the page hears this.
                        // Or it was over a moment ago, and the clock went on.
                        let end = self.source.end().unwrap_or(position + ahead);
                        control.clock.set(end);
                        control.clock.running = false;
                        self.source.wake();
                        phase = Phase::Ended;
                        events.push(PlayerEvent::PositionChanged(seconds(end)));
                        events.push(PlayerEvent::EndOfStream);
                    }
                } else if !matches!(phase, Phase::Ready { .. }) {
                    if phase != Phase::Ended
                        && current
                        && primed
                        && (last || ahead as f64 >= ENOUGH as f64 * control.speed.max(1.0))
                    {
                        phase = Phase::Ready { playing: control.playing };
                        said_waiting = false;
                        events.push(PlayerEvent::StateChanged(state(control.playing)));
                    }
                } else if !last && ahead < TOO_LITTLE {
                    phase = Phase::Waiting;
                }
                if phase == Phase::Waiting && !said_waiting {
                    said_waiting = true;
                    events.push(PlayerEvent::StateChanged(PlaybackState::Buffering));
                }
                if let Phase::Ready { playing } = &mut phase
                    && *playing != control.playing
                {
                    *playing = control.playing;
                    events.push(PlayerEvent::StateChanged(state(control.playing)));
                }
                let running =
                    current
                        && control.playing
                        && control.audible
                        && control.visible
                        && matches!(phase, Phase::Ready { .. });
                let speed = control.speed;
                if running != control.clock.running || speed != control.clock.speed {
                    control.clock.change(running, speed);
                    self.source.wake();
                }
                (running, control.clock.now())
            };
            self.source.set_position(position);
            if running && told.elapsed() >= TICK {
                told = Instant::now();
                events.push(PlayerEvent::PositionChanged(seconds(position)));
            }
            events.into_iter().for_each(|event| self.send(event));
            let time = if running { TICK } else { Duration::from_secs(60) };
            self.source.wait(version, time);
        }
    }

    /// Notes that sound can be heard, or that none is wanted.
    fn audible(&self) {
        let mut control = self.control();
        if !std::mem::replace(&mut control.audible, true) {
            drop(control);
            self.source.wake();
        }
    }

    fn set_visible(&self, visible: bool) {
        let mut control = self.control();
        if std::mem::replace(&mut control.visible, visible) != visible {
            drop(control);
            self.source.wake();
        }
    }

    /// Notes that there is something to show for this seek.
    fn primed(&self, kind: Kind, generation: u64) {
        let mut control = self.control();
        let field = match kind {
            Kind::Audio => &mut control.audio,
            Kind::Video => &mut control.video,
        };
        if *field != Some(generation) {
            *field = Some(generation);
            drop(control);
            self.source.wake();
        }
    }
}

fn state(playing: bool) -> PlaybackState {
    if playing { PlaybackState::Playing } else { PlaybackState::Paused }
}

fn start(name: &str, run: impl FnOnce() + Send + 'static) {
    if let Err(error) = thread::Builder::new().name(name.into()).spawn(run) {
        log::error!("Could not start a thread for {name}: {error}");
    }
}

struct VideoThread {
    shared: Arc<Shared>,
    generation: u64,
    cursor: Cursor,
    decoder: Option<(Arc<Track>, Box<dyn VideoDecoder>)>,
    pictures: VecDeque<Picture>,
    /// Pictures before this are only decoded because later ones need them.
    from: Micros,
    /// Whether the first picture after a seek has been shown.
    shown: bool,
    /// Whether it has ever played.
    played: bool,
    /// Since when it does not play.
    idle: Option<Instant>,
    /// Whether the decoder is gone until it plays again.
    parked: bool,
    /// Whether pictures are left out because nobody sees them.
    resting: bool,
    /// Whether there ever was a picture. The page needs one, also out of sight.
    began: bool,
    at_end: bool,
    failures: u32,
    /// The group that was decoded again after a failure, and how often.
    again: (Option<u64>, u32),
    /// The end of the last group that was given up. Decoding does not go back before it.
    given_up: Micros,
    /// Whether a decoder failed after a long wait. The chip does not answer then, and may not
    /// for a while, so the processor does it until something else is wanted.
    stuck: bool,
    haste: Haste,
    /// When it left out a part of the film to get to where playback is, if it has shown nothing
    /// since. Most decoders need several samples for their first picture. Neither another jump nor
    /// a pause may come before that, or there might never be a picture again.
    jumped: Option<Instant>,
}

/// Whether the computer is too slow for the pictures. Decoding would take all processors then, and
/// the page would stand still. Nobody hears that a silent film stumbles, so it leaves them time.
struct Haste {
    /// Since when it counts.
    since: Instant,
    /// How many samples were decoded since.
    samples: u32,
    /// How many pictures were due since, and how many of them too late.
    due: u32,
    late: u32,
    /// For how many more seconds it pauses between samples. Then it tries again without.
    pausing: u32,
    /// How long each sample takes then, with the pause. Not measured while decoding one: decoders
    /// with threads of their own go on with others meanwhile.
    pace: Duration,
    /// Until when it pauses for what was decoded.
    until: Instant,
}

impl Haste {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            samples: 0,
            due: 0,
            late: 0,
            pausing: 0,
            pace: Duration::ZERO,
            until: Instant::now(),
        }
    }

    fn count(&mut self, behind: Micros) {
        self.due += 1;
        self.late += u32::from(behind > SECOND / 10);
    }

    fn look(&mut self, may_pause: bool) {
        let elapsed = self.since.elapsed();
        if !may_pause {
            *self = Self::new();
        } else if elapsed >= Duration::from_secs(1) {
            let mut next = Self::new();
            if self.pausing > 0 {
                next.pausing = self.pausing - 1;
                next.pace = self.pace;
                next.until = self.until;
            } else if self.late * 2 > self.due {
                next.pausing = 5;
                // A third of what it can do.
                next.pace = (elapsed * 3 / self.samples.max(1)).min(Duration::from_secs(1));
            }
            *self = next;
        }
    }
}

impl VideoThread {
    fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            generation: u64::MAX,
            cursor: Cursor::default(),
            decoder: None,
            pictures: VecDeque::new(),
            from: 0,
            shown: false,
            played: false,
            idle: None,
            parked: false,
            resting: false,
            began: false,
            at_end: false,
            failures: 0,
            again: (None, 0),
            given_up: 0,
            stuck: false,
            haste: Haste::new(),
            jumped: None,
        }
    }

    fn go_to(&mut self, time: Micros) {
        self.from = time;
        let time = self.shared.source.last_before(Kind::Video, time);
        self.cursor = self.shared.source.seek(time);
        self.from = self.from.min(time);
        self.pictures.clear();
        self.at_end = false;
        self.jumped = None;
        if let Some((_, decoder)) = &mut self.decoder {
            decoder.flush();
        }
    }

    fn run(mut self) {
        let mut precise = None;
        loop {
            let version = self.shared.source.version();
            let (closed, generation, clock, playing, unseen, silent) = {
                let control = self.shared.control();
                let unseen = control.is_unseen() && !self.shared.tap.is_seen();
                let silent = control.muted || control.volume <= 0.0;
                (control.closed, control.generation, control.clock, control.playing, unseen, silent)
            };
            if closed {
                return;
            }
            if generation != self.generation {
                self.generation = generation;
                self.shown = false;
                self.idle = None;
                self.parked = false;
                // Another try for everything.
                self.again = (None, 0);
                self.given_up = 0;
                self.stuck = false;
                self.haste.until = Instant::now();
                self.go_to(clock.position);
            }
            if unseen && self.began {
                if !std::mem::replace(&mut self.resting, true) {
                    self.decoder = None;
                    self.pictures = VecDeque::new();
                    self.at_end = false;
                    self.parked = false;
                    self.shared.control().outdated = true;
                }
                // Playback waits neither for pictures nor, after a seek, for the first one.
                self.shared.set_visible(true);
                self.shared.primed(Kind::Video, self.generation);
                self.shared.source.wait(version, Duration::from_secs(60));
                continue;
            }
            if std::mem::take(&mut self.resting) {
                // Shows where playback is now, also if it stands still.
                self.shown = false;
                self.idle = None;
                self.go_to(clock.now());
            }
            if self.parked {
                if !playing || self.at_end {
                    self.shared.source.wait(version, Duration::from_secs(60));
                    continue;
                }
                self.parked = false;
                self.go_to(clock.position);
            }
            let now = clock.now();
            // The next picture would come more than a second late: goes on where playback is.
            #[cfg(test)]
            let now = if self.shared.faults.patient.load(Ordering::Relaxed) {
                now.min(self.cursor.end())
            } else {
                now
            };
            if clock.running
                && self.shown
                && self.jumped.is_none_or(|time| time.elapsed() > Duration::from_secs(5))
                && now - self.cursor.end() > SECOND
                && self.shared.source.can_skip(Kind::Video, &self.cursor, now)
            {
                self.go_to(now);
                self.jumped = Some(Instant::now());
            }
            self.haste.look(clock.running && silent);
            let missing = match self.fill() {
                Ok(missing) => missing,
                Err(reason) => return self.shared.fail(reason),
            };
            if !self.pictures.is_empty() || self.at_end {
                self.shared.set_visible(true);
            }
            if !self.shown {
                if let Some(picture) = self.pictures.pop_front() {
                    #[cfg(test)]
                    self.shared.faults.took(&picture);
                    self.show(picture);
                } else if !self.at_end && missing {
                    self.shared.source.wait(version, Duration::from_secs(60));
                    continue;
                } else if !self.at_end {
                    continue;
                }
                self.shown = true;
                self.began = true;
                self.shared.control().outdated = false;
                self.shared.primed(Kind::Video, self.generation);
                continue;
            }
            // Also when time stands still: at the end, the last pictures may not have been shown.
            let mut due = None;
            while self.pictures.front().is_some_and(|picture| picture.pts <= now) {
                self.shared.frames.fetch_add(1, Ordering::Relaxed);
                self.haste.count(now - self.pictures[0].pts);
                #[cfg(test)]
                self.shared.faults.took(&self.pictures[0]);
                if due.replace(self.pictures.pop_front().unwrap()).is_some() {
                    self.shared.late.fetch_add(1, Ordering::Relaxed);
                }
            }
            if let Some(picture) = due {
                self.show(picture);
                // Decodes the next one before waiting.
                continue;
            }
            if clock.running && !self.pictures.is_empty() {
                precise.get_or_insert_with(Precise::new);
            } else {
                precise = None;
            }
            if clock.running {
                self.played = true;
                self.idle = None;
            } else if self.decoder.is_some() && (!playing || self.at_end) {
                let ended = self.at_end && self.pictures.is_empty();
                let kept = match (self.played, ended) {
                    (false, _) => KEPT_BEFORE_PLAYING,
                    (true, true) => KEPT_AT_END,
                    (true, false) => KEPT_IN_PAUSE,
                };
                let idle = self.idle.get_or_insert_with(Instant::now).elapsed();
                if idle < kept {
                    self.shared.source.wait(version, kept - idle);
                    continue;
                }
                self.parked = true;
                self.decoder = None;
                self.pictures = VecDeque::new();
                if !ended {
                    // The last pictures may still have been waiting.
                    self.at_end = false;
                    self.shared.set_visible(false);
                }
                continue;
            }
            let time = match self.pictures.front() {
                Some(picture) if clock.running => {
                    let time = seconds(picture.pts - now) / clock.speed.max(0.01);
                    Duration::from_secs_f64(time.clamp(0.0005, 1.0))
                },
                _ => Duration::from_secs(60),
            };
            self.shared.source.wait(version, time);
        }
    }

    /// Waits, unless the page wants something else. New samples alone don't end it.
    fn rest(&self, time: Duration) {
        let end = Instant::now() + time;
        loop {
            let version = self.shared.source.version();
            let left = end.saturating_duration_since(Instant::now());
            let control = self.shared.control();
            let changed = control.closed || !control.playing || control.generation != self.generation;
            drop(control);
            if left.is_zero() || changed {
                return;
            }
            self.shared.source.wait(version, left);
        }
    }

    /// Decodes until there are some pictures. Returns whether it has to wait for samples.
    fn fill(&mut self) -> Result<bool, String> {
        let wanted = match self.pictures.front() {
            // One after the other, to pause in between.
            _ if self.haste.pausing > 0 => 1,
            Some(picture) if picture.pixels.len() > 4 << 20 => 3,
            _ => 5,
        };
        let mut decoded = Vec::new();
        while self.pictures.len() < wanted && !self.at_end {
            if self.haste.pausing > 0 && self.shown && self.jumped.is_none() {
                self.rest(self.haste.until.saturating_duration_since(Instant::now()));
            }
            let mut begin = Instant::now();
            let result = match self.shared.source.next(Kind::Video, &mut self.cursor) {
                Next::Missing => return Ok(true),
                Next::End => {
                    self.at_end = true;
                    match &mut self.decoder {
                        Some((_, decoder)) => decoder.finish(&mut decoded),
                        None => Ok(()),
                    }
                },
                Next::Sample(track, sample) => {
                    let same = matches!(&self.decoder, Some((own, _)) if Arc::ptr_eq(own, &track));
                    let opened = if same { Ok(()) } else { self.open(track, &mut decoded) };
                    match opened {
                        Ok(()) => {
                            // Opening may take long without anything being wrong.
                            begin = Instant::now();
                            let (_, decoder) = self.decoder.as_mut().unwrap();
                            #[cfg(test)]
                            self.shared.faults.dawdle();
                            #[cfg(test)]
                            let decoder: &mut dyn VideoDecoder =
                                if self.shared.faults.hit(sample.pts) {
                                    thread::sleep(*self.shared.faults.wait.lock().unwrap());
                                    &mut tests::Broken
                                } else {
                                    &mut **decoder
                                };
                            decoder.decode(&sample, &mut decoded)
                        },
                        // There may be none at all, and other groups do not change that.
                        Err(error) if self.is_last_try() => return Err(error.0),
                        Err(error) => Err(error),
                    }
                },
            };
            if begin.elapsed() > Duration::from_millis(500) {
                log::warn!("Decoding one picture took {:?}", begin.elapsed());
            }
            self.haste.samples += 1;
            if self.haste.pausing > 0 {
                // Before the next one, so that this picture shows at once.
                let until = self.haste.until.max(begin) + self.haste.pace;
                self.haste.until = until.min(Instant::now() + Duration::from_secs(2));
            }
            // It won't catch up anyway: the first picture that can be decoded will do.
            if self.jumped.is_some_and(|time| {
                self.haste.pausing > 0 || time.elapsed() > Duration::from_secs(1)
            }) {
                self.from = 0;
            }
            let start = self.from;
            self.pictures.extend(decoded.drain(..).filter(|picture| picture.pts >= start - 1_000));
            if let Err(error) = result {
                log::warn!("Could not decode a picture: {}", error.0);
                self.stuck |= begin.elapsed() > Duration::from_secs(1);
                // The graphics card may have been reset, or have too much to do for a moment.
                self.decoder = None;
                let group = self.cursor.group();
                if !self.is_last_try() {
                    let tries = if self.again.0 == group { self.again.1 } else { 0 };
                    self.again = (group, tries + 1);
                    // Goes on after the last picture that was shown.
                    let shown = if self.shown { 2_000 } else { 0 };
                    self.go_to((self.from + shown).max(self.given_up));
                } else {
                    // It is damaged. Starts again at the next key picture.
                    self.failures += 1;
                    if self.failures > 5 {
                        return Err(error.0);
                    }
                    if let Some(end) = self.shared.source.end_of(Kind::Video, &self.cursor) {
                        self.given_up = end;
                    }
                    self.cursor.skip_group();
                }
            } else if !self.pictures.is_empty() {
                self.failures = 0;
            }
            // Someone may want something else by now.
            if !self.shown && self.shared.control().generation != self.generation {
                break;
            }
        }
        // For a seek between two pictures, the one before is right, not the one after.
        Ok(false)
    }

    /// Whether this group was already tried again, also on the processor.
    fn is_last_try(&self) -> bool {
        self.again == (self.cursor.group(), 2)
    }

    fn open(&mut self, track: Arc<Track>, decoded: &mut Vec<Picture>) -> Result<(), decode::Failed> {
        if let Some((_, decoder)) = &mut self.decoder {
            let _ = decoder.finish(decoded);
        }
        // The old one goes first, to have the memory of only one at a time.
        self.decoder = None;
        #[cfg(test)]
        if tests::less(&self.shared.faults.opening) {
            return Err(decode::Failed("not opened on purpose".into()));
        }
        // The graphics card may not be able to, although it said it was.
        let by_processor = self.failures > 1 || self.again.1 > 1 || self.stuck;
        #[cfg(test)]
        self.shared.faults.opened.lock().unwrap().push(by_processor);
        let decoder = decode::video(&track, by_processor)?;
        self.decoder = Some((track, decoder));
        Ok(())
    }

    fn show(&mut self, picture: Picture) {
        let Some(renderer) = &self.shared.renderer else {
            return;
        };
        self.from = picture.pts;
        self.jumped = None;
        self.shared.tap.picture(picture.width, picture.height, &picture.pixels, picture.color);
        let (width, height) = (picture.width as i32, picture.height as i32);
        let time = picture.pts;
        let mut planes = Planes::new(width, picture.pixels, picture.color);
        planes.alpha = picture.alpha;
        let planes = Arc::new(planes);
        if let Some(frame) = VideoFrame::new(width, height, planes) {
            renderer.lock().unwrap_or_else(|error| error.into_inner()).render(frame);
            let mut shown = self.shared.shown.lock().unwrap_or_else(|error| error.into_inner());
            *shown = (shown.0.wrapping_add(1), time);
            drop(shown);
            self.shared.send(PlayerEvent::VideoFrameUpdated);
        }
    }
}

/// A picture for the page.
pub struct Planes {
    width: i32,
    pixels: Arc<GenericSharedMemory>,
    color: VideoColor,
    alpha: Option<Vec<u8>>,
}

impl Planes {
    pub fn new(width: i32, pixels: GenericSharedMemory, color: VideoColor) -> Self {
        Self { width, pixels: Arc::new(pixels), color, alpha: None }
    }
}

impl Buffer for Planes {
    fn to_vec(&self) -> Option<VideoFrameData> {
        let Some(alpha) = &self.alpha else {
            return Some(VideoFrameData::Planes(self.pixels.clone(), self.color));
        };
        let mut pixels = planes_to_bgra(self.width as usize, &self.pixels, alpha.len(), self.color);
        for (pixel, alpha) in pixels.chunks_exact_mut(4).zip(alpha) {
            for color in &mut pixel[..3] {
                *color = ((u32::from(*color) * u32::from(*alpha) + 127) / 255) as u8;
            }
            pixel[3] = *alpha;
        }
        Some(VideoFrameData::Raw(Arc::new(pixels)))
    }
}

impl MallocSizeOf for Planes {
    fn size_of(&self, _: &mut MallocSizeOfOps) -> usize {
        self.pixels.len()
    }
}

struct AudioThread {
    shared: Arc<Shared>,
    generation: u64,
    cursor: Cursor,
    decoder: Option<(Arc<Track>, Box<dyn AudioDecoder>)>,
    sound: Sound,
    stretch: Stretch,
    /// What can be written to the device.
    ready: VecDeque<Frame>,
    /// Which time the end of `ready` and what waits in `stretch` has, once known.
    end: Option<Micros>,
    from: Micros,
    rate: u32,
    output: Option<(u32, Box<dyn Output>)>,
    started: bool,
    at_end: bool,
    failures: u32,
    speed: f64,
}

impl AudioThread {
    fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            generation: u64::MAX,
            cursor: Cursor::default(),
            decoder: None,
            sound: Sound::default(),
            stretch: Stretch::new(48_000),
            ready: VecDeque::new(),
            end: None,
            from: 0,
            rate: 0,
            output: None,
            started: false,
            at_end: false,
            failures: 0,
            speed: 1.0,
        }
    }

    fn go_to(&mut self, time: Micros) {
        self.cursor = self.shared.source.seek(time);
        self.from = time;
        self.end = None;
        self.at_end = false;
        self.ready.clear();
        self.stretch.clear();
        if let Some((_, decoder)) = &mut self.decoder {
            decoder.flush();
        }
        if let Some((_, output)) = &mut self.output {
            output.stop();
            output.clear();
        }
        self.shared.tap.clear();
        self.started = false;
    }

    fn run(mut self) {
        let mut silent = false;
        loop {
            let version = self.shared.source.version();
            let (closed, generation, clock, playing, muted, volume) = {
                let control = self.shared.control();
                let muted = control.muted || control.volume <= 0.0;
                let volume = if muted { 0.0 } else { control.volume };
                (
                    control.closed,
                    control.generation,
                    control.clock,
                    control.playing,
                    // A recording hears it all the same.
                    muted && !self.shared.tap.is_heard(),
                    volume,
                )
            };
            if closed {
                return;
            }
            self.speed = clock.speed;
            // Without sound there is nothing to do, and no need for a device or a decoder.
            if muted {
                if !silent {
                    silent = true;
                    self.go_to(clock.now());
                    self.output = None;
                    self.decoder = None;
                }
                self.generation = generation;
                self.shared.primed(Kind::Audio, generation);
                self.shared.audible();
                self.shared.source.wait(version, Duration::from_secs(60));
                continue;
            }
            if generation != self.generation || std::mem::take(&mut silent) {
                self.generation = generation;
                self.go_to(clock.now());
            }
            let missing = match self.fill() {
                Ok(missing) => missing,
                Err(reason) => return self.shared.fail(reason),
            };
            if playing && self.output.is_none() && self.rate != 0 {
                self.output = Some((self.rate, output::open(self.rate, self.shared.page, &self.shared.speaker)));
                self.started = false;
                if clock.running {
                    // The pictures went on in the meantime.
                    let now = self.shared.control().clock.now();
                    self.go_to(now);
                    continue;
                }
            }
            if self.output.is_some() || self.at_end {
                self.shared.audible();
            }
            if !self.ready.is_empty() || self.at_end {
                self.shared.primed(Kind::Audio, generation);
            }
            if clock.running {
                self.write(volume);
                let time = if missing { 10 } else { 30 };
                self.shared.source.wait(version, Duration::from_millis(time));
            } else {
                if std::mem::take(&mut self.started)
                    && let Some((_, output)) = &mut self.output
                {
                    output.stop();
                }
                self.shared.source.wait(version, Duration::from_secs(60));
            }
        }
    }

    /// Decodes until there is enough to write next. Returns whether it has to wait for samples.
    fn fill(&mut self) -> Result<bool, String> {
        while self.ready.len() < (self.rate / 8) as usize || (self.ready.is_empty() && self.rate == 0) {
            if self.at_end {
                return Ok(false);
            }
            let sample = match self.shared.source.next(Kind::Audio, &mut self.cursor) {
                Next::Missing => return Ok(true),
                Next::End => {
                    self.at_end = true;
                    return Ok(false);
                },
                Next::Sample(track, sample) => {
                    if !matches!(&self.decoder, Some((own, _)) if Arc::ptr_eq(own, &track)) {
                        let decoder = decode::audio(&track).map_err(|error| error.0)?;
                        self.decoder = Some((track, decoder));
                    }
                    sample
                },
            };
            let (_, decoder) = self.decoder.as_mut().unwrap();
            if let Err(error) = decoder.decode(&sample, &mut self.sound) {
                log::warn!("Could not decode sound: {}", error.0);
                self.failures += 1;
                if self.failures > 50 {
                    return Err(error.0);
                }
                continue;
            }
            // Some decoders give the sound of a sample only with the next one.
            let end = *self.end.get_or_insert(sample.pts);
            if self.sound.samples.is_empty() || self.sound.rate == 0 || self.sound.channels == 0 {
                continue;
            }
            if !decode::RATES.contains(&self.sound.rate) {
                return Err(format!("sound with a rate of {}", self.sound.rate));
            }
            self.failures = 0;
            if self.sound.rate != self.rate {
                self.rate = self.sound.rate;
                self.ready.clear();
                self.stretch = Stretch::new(self.rate);
            }
            let rate = Micros::from(self.rate);
            let gap = sample.pts.saturating_sub(end);
            let mut end = end;
            let mut frames = to_stereo(&self.sound);
            if gap > SECOND / 8 {
                // Silence where there is nothing, so that the pictures stay with the sound.
                let silence = vec![[0.0; 2]; (gap.min(SECOND) * rate / SECOND) as usize];
                frames.splice(0..0, silence);
                end = sample.pts - gap.min(SECOND);
            } else if gap < -SECOND / 8 {
                end = sample.pts;
            }
            let start = end;
            end += frames.len() as Micros * SECOND / rate;
            self.end = Some(end);
            let skip = self.from.saturating_sub(start).max(0).saturating_mul(rate) / SECOND;
            let skip = skip as usize;
            if skip < frames.len() {
                self.stretch.push(&frames[skip..], self.speed, &mut self.ready);
            }
        }
        Ok(false)
    }

    fn write(&mut self, volume: f64) {
        if self.rate == 0 {
            return;
        }
        if !matches!(&self.output, Some((rate, _)) if *rate == self.rate) {
            self.output = Some((self.rate, output::open(self.rate, self.shared.page, &self.shared.speaker)));
            self.started = false;
        }
        let Some((_, output)) = &mut self.output else {
            return;
        };
        let result = output.room().and_then(|room| {
            // Louder than half is louder to the ear by less than half.
            let volume = volume as f32;
            let count = room.min(self.ready.len());
            let mut frames: Vec<Frame> = self.ready.drain(..count).collect();
            self.shared.tap.sound(self.rate, &frames, output.delay());
            for frame in &mut frames {
                *frame = frame.map(|side| side * volume);
            }
            if frames.is_empty() { Ok(()) } else { output.write(&frames) }
        });
        if result.is_err() {
            // The next round opens the new default device.
            self.output = None;
            return;
        }
        if !self.started {
            self.started = true;
            output.start();
        }
        // Tells the clock what is heard now.
        let Some(end) = self.end else {
            return;
        };
        let rate = f64::from(self.rate);
        let unheard = (self.ready.len() as f64 / rate + output.delay().as_secs_f64()) * self.speed
            + self.stretch.waiting() as f64 / rate;
        let heard = end - micros(unheard);
        if output.delay().is_zero() {
            return;
        }
        let mut control = self.shared.control();
        if control.generation == self.generation && control.clock.running {
            let now = control.clock.now();
            let off = heard - now;
            // Small steps, so that the pictures do not jump.
            let step = if off.abs() > SECOND / 20 { off } else { off / 8 };
            control.clock.set(now + step);
        }
    }
}

/// Two channels from any number of them, for speakers in the usual order.
fn to_stereo(sound: &Sound) -> Vec<Frame> {
    let channels = sound.channels as usize;
    let frames = sound.samples.chunks_exact(channels);
    match channels {
        1 => frames.map(|frame| [frame[0]; 2]).collect(),
        2 => frames.map(|frame| [frame[0], frame[1]]).collect(),
        // Left, right, middle, bass, then those behind and beside. Quieter, so that the sum is
        // not too loud.
        _ => frames
            .map(|frame| {
                let middle = if channels == 4 { 0.0 } else { frame[2] * 0.7 };
                let others = &frame[if channels == 4 { 2 } else { channels.min(4) }..];
                let side = |side: usize| others.iter().skip(side).step_by(2).sum::<f32>() * 0.7;
                [(frame[0] + middle + side(0)) * 0.5, (frame[1] + middle + side(1)) * 0.5]
            })
            .collect(),
    }
}

/// Tells the players of a page apart.
pub fn new_id() -> usize {
    static IDS: AtomicUsize = AtomicUsize::new(1);
    IDS.fetch_add(1, Ordering::Relaxed)
}

/// What an element has. Everything ends when it is dropped.
pub struct MediaPlayer {
    id: usize,
    shared: Arc<Shared>,
}

impl MediaPlayer {
    /// Plays a file whose bytes are pushed, or what a page appends to a media source.
    pub fn new(
        page: Option<PipelineId>,
        source: Option<Arc<MediaSource>>,
        events: GenericCallback<PlayerEvent>,
        renderer: Option<Renderer>,
    ) -> Self {
        Self::with_tap(page, source, events, renderer, Tap::default())
    }

    /// The same, and `tap` gets what is seen and heard.
    pub fn with_tap(
        page: Option<PipelineId>,
        source: Option<Arc<MediaSource>>,
        events: GenericCallback<PlayerEvent>,
        renderer: Option<Renderer>,
        tap: Tap,
    ) -> Self {
        let file = source.is_none().then(File::new);
        let source = source.unwrap_or_else(|| file.as_ref().unwrap().source.clone());
        let wakes = source.clone();
        tap.on_wanted(move || wakes.wake());
        let shared = Arc::new(Shared {
            page,
            speaker: Choice::default(),
            source,
            file,
            control: Mutex::new(Control {
                playing: false,
                speed: 1.0,
                volume: 1.0,
                muted: false,
                closed: false,
                generation: 0,
                clock: Clock {
                    position: 0,
                    at: Instant::now(),
                    running: false,
                    speed: 1.0,
                },
                audio: None,
                video: None,
                audible: false,
                visible: true,
                out_of_sight: false,
                hidden_since: None,
                outdated: false,
            }),
            events: Mutex::new(events),
            renderer,
            tap,
            frames: AtomicU32::new(0),
            late: AtomicU32::new(0),
            shown: Mutex::default(),
            #[cfg(test)]
            faults: tests::Faults::default(),
        });
        if let Some(file) = shared.file.clone() {
            let reporter = shared.reporter();
            start("Media file", move || file.feed(reporter));
        }
        let watched = shared.clone();
        start("Media", move || watched.run());
        Self { id: new_id(), shared }
    }

    fn close(&self) {
        if let Some(file) = &self.shared.file {
            file.close();
        }
        self.shared.change(|control| control.closed = true);
    }
}

impl Drop for MediaPlayer {
    fn drop(&mut self) {
        self.close();
    }
}

impl MallocSizeOf for MediaPlayer {
    fn size_of(&self, _: &mut MallocSizeOfOps) -> usize {
        self.shared.source.bytes()
    }
}

impl MediaInstance for MediaPlayer {
    fn get_id(&self) -> usize {
        self.id
    }

    fn mute(&self, muted: bool) -> Result<(), MediaInstanceError> {
        self.shared.change(|control| control.muted = muted);
        Ok(())
    }

    fn suspend(&self) -> Result<(), MediaInstanceError> {
        self.shared.change(Control::pause);
        Ok(())
    }

    fn resume(&self) -> Result<(), MediaInstanceError> {
        self.shared.change(|control| control.playing = true);
        Ok(())
    }
}

type Done = Result<(), PlayerError>;

impl Player for MediaPlayer {
    fn play(&self) -> Done {
        if let Some(file) = &self.shared.file {
            file.play();
        }
        self.shared.change(|control| control.playing = true);
        Ok(())
    }

    fn pause(&self) -> Done {
        self.shared.change(Control::pause);
        Ok(())
    }

    fn paused(&self) -> bool {
        !self.shared.control().playing
    }

    fn can_resume(&self) -> bool {
        true
    }

    fn stop(&self) -> Done {
        self.close();
        Ok(())
    }

    fn seek(&self, time: f64) -> Done {
        let time = micros(time);
        self.shared.change(|control| {
            control.generation += 1;
            control.clock.set(time);
            control.clock.running = false;
        });
        match &self.shared.file {
            Some(file) => file.seek(time),
            None => self.shared.source.set_position(time),
        }
        Ok(())
    }

    fn seekable(&self) -> Vec<Range<f64>> {
        match self.shared.source.duration() {
            Some(duration) => vec![0.0..seconds(duration)],
            None => match self.shared.source.highest_end() {
                end if end > 0.0 => vec![0.0..end],
                _ => Vec::new(),
            },
        }
    }

    fn set_mute(&self, muted: bool) -> Done {
        self.shared.change(|control| control.muted = muted);
        Ok(())
    }

    fn muted(&self) -> bool {
        self.shared.control().muted
    }

    fn set_volume(&self, volume: f64) -> Done {
        self.shared.change(|control| control.volume = volume);
        Ok(())
    }

    fn volume(&self) -> f64 {
        self.shared.control().volume
    }

    fn set_input_size(&self, size: u64) -> Done {
        if let Some(file) = &self.shared.file {
            file.set_size(size);
        }
        Ok(())
    }

    fn set_seekable(&self, seekable: bool) -> Done {
        if let Some(file) = &self.shared.file {
            file.set_seekable(seekable);
        }
        Ok(())
    }

    fn set_download_buffering_enabled(&self, _: bool) -> Done {
        Ok(())
    }

    fn set_playback_rate(&self, speed: f64) -> Done {
        self.shared.change(|control| control.speed = speed.clamp(0.0625, 16.0));
        Ok(())
    }

    fn playback_rate(&self) -> f64 {
        self.shared.control().speed
    }

    fn push_data(&self, data: Vec<u8>) -> Done {
        match &self.shared.file {
            Some(file) if file.push(Bytes::from(data)) => Err(PlayerError::EnoughData),
            _ => Ok(()),
        }
    }

    fn end_of_stream(&self) -> Done {
        if let Some(file) = &self.shared.file {
            file.end();
        }
        Ok(())
    }

    fn buffered(&self) -> Vec<Range<f64>> {
        self.shared.source.buffered_by_all()
    }

    fn set_stream(&self, _: &MediaStreamId, _: bool) -> Done {
        Err(PlayerError::SetStreamFailed)
    }

    fn render_use_gl(&self) -> bool {
        false
    }

    fn set_audio_track(&self, _: i32, _: bool) -> Done {
        Ok(())
    }

    fn set_video_track(&self, _: i32, _: bool) -> Done {
        Ok(())
    }

    fn position(&self) -> Option<f64> {
        Some(seconds(self.shared.control().clock.now()))
    }

    fn set_out_of_sight(&self, out_of_sight: bool) {
        if self.shared.control().out_of_sight != out_of_sight {
            self.shared.change(|control| control.out_of_sight = out_of_sight);
        }
    }

    fn set_speaker(&self, speaker: Option<String>) {
        self.shared.speaker.set(speaker.map_or(Speaker::Default, Speaker::Named));
    }

    fn set_in_hidden_tab(&self, is_hidden: bool) {
        if self.shared.control().hidden_since.is_some() != is_hidden {
            self.shared.change(|control| control.hidden_since = is_hidden.then(Instant::now));
        }
    }

    fn wait_for_picture(&self) {
        let start = Instant::now();
        while self.shared.control().outdated && start.elapsed() < LONGEST_WAIT_FOR_PICTURE {
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn shown(&self) -> (u32, f64) {
        let shown = self.shared.shown.lock().unwrap_or_else(|error| error.into_inner());
        (shown.0, seconds(shown.1))
    }

    fn frame_counts(&self) -> (u32, u32) {
        (
            self.shared.frames.load(Ordering::Relaxed),
            self.shared.late.load(Ordering::Relaxed),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use servo_media::streams::MediaStreamType;
    use servo_media_player::video::VideoFrameRenderer;

    use super::*;
    use crate::format::Sample;

    #[derive(Default)]
    pub(super) struct Faults {
        /// How often no decoder can be opened from now on.
        pub opening: AtomicU32,
        /// How many samples cannot be decoded from now on.
        samples: AtomicU32,
        /// The first of them has at least this time.
        from: std::sync::atomic::AtomicI64,
        /// The times of samples that never can.
        damaged: Mutex<Vec<Range<Micros>>>,
        /// Whether to go through all pictures however late they are, instead of leaving some
        /// out. Then a test does not need a fast computer.
        pub patient: std::sync::atomic::AtomicBool,
        /// How long it takes until a sample turns out not to be decoded.
        pub wait: Mutex<Duration>,
        /// How long each sample takes on top, for a slow computer, and how long they took together.
        pub slow: Mutex<Duration>,
        pub spent: Mutex<Duration>,
        /// For each decoder, whether it was asked to use the processor.
        pub opened: Mutex<Vec<bool>>,
        /// The time and the width of each picture that was due, shown or too late.
        taken: Mutex<Vec<(Micros, u32)>>,
    }

    impl Faults {
        pub fn dawdle(&self) {
            let time = *self.slow.lock().unwrap();
            if !time.is_zero() {
                thread::sleep(time);
                *self.spent.lock().unwrap() += time;
            }
        }

        pub fn took(&self, picture: &Picture) {
            self.taken.lock().unwrap().push((picture.pts, picture.width));
        }

        pub fn hit(&self, time: Micros) -> bool {
            self.damaged.lock().unwrap().iter().any(|range| range.contains(&time))
                || (time >= self.from.load(Ordering::Relaxed) && less(&self.samples))
        }
    }

    /// Counts down, and says whether there was something left.
    pub(super) fn less(left: &AtomicU32) -> bool {
        let taken = left.load(Ordering::Relaxed).checked_sub(1);
        taken.is_some_and(|rest| {
            left.store(rest, Ordering::Relaxed);
            true
        })
    }

    pub(super) struct Broken;

    impl VideoDecoder for Broken {
        fn decode(&mut self, _: &Sample, _: &mut Vec<Picture>) -> Result<(), decode::Failed> {
            Err(decode::Failed("on purpose".into()))
        }

        fn finish(&mut self, _: &mut Vec<Picture>) -> Result<(), decode::Failed> {
            Ok(())
        }

        fn flush(&mut self) {}
    }

    struct Nowhere;

    impl MallocSizeOf for Nowhere {
        fn size_of(&self, _: &mut MallocSizeOfOps) -> usize {
            0
        }
    }

    impl VideoFrameRenderer for Nowhere {
        fn render(&mut self, _: VideoFrame) {}
    }

    struct Film {
        player: MediaPlayer,
        source: Arc<MediaSource>,
        events: std::sync::mpsc::Receiver<PlayerEvent>,
        buffer: u64,
    }

    /// Some decoders give the first picture only when they hear that there are no more samples, and
    /// a page plays nothing before it has that.
    #[test]
    fn short_file_is_read_to_its_end_before_it_plays() {
        let file = File::new();
        let film = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/files/second.webm");
        file.push(std::fs::read(film).unwrap().into());
        file.end();
        let feeder = file.clone();
        let feeding = thread::spawn(move || feeder.feed(Arc::new(|_| true)));
        let end = Instant::now() + Duration::from_secs(8);
        let mut cursor = file.source.seek(0);
        let mut samples = 0;
        loop {
            assert!(Instant::now() < end, "no end after {samples} samples");
            let version = file.source.version();
            match file.source.next(Kind::Video, &mut cursor) {
                Next::Sample(..) => samples += 1,
                Next::Missing => file.source.wait(version, Duration::from_millis(100)),
                Next::End => break,
            }
        }
        assert_eq!(samples, 5);
        file.close();
        feeding.join().unwrap();
    }

    /// Six groups of a second each, the first from 0.08 on.
    fn film(prepare: impl FnOnce(&Shared)) -> Film {
        let (sender, events) = channel();
        let events_to = GenericCallback::new(move |event: Result<PlayerEvent, _>| {
            let _ = sender.send(event.unwrap());
        })
        .unwrap();
        let source = Arc::new(MediaSource::default());
        let renderer: Renderer = Arc::new(Mutex::new(Nowhere));
        let player = MediaPlayer::new(None, Some(source.clone()), events_to, Some(renderer));
        prepare(&player.shared);
        let buffer = source.add_buffer(crate::source::parser("video/mp4").unwrap());
        let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/files/video.frag.mp4");
        source.append(buffer, std::fs::read(file).unwrap().into()).unwrap();
        Film { player, source, events, buffer }
    }

    impl Film {
        #[track_caller]
        fn until(&self, what: &str, is_it: impl Fn(&PlayerEvent) -> bool) {
            let end = Instant::now() + Duration::from_secs(8);
            while let Ok(event) =
                self.events.recv_timeout(end.saturating_duration_since(Instant::now()))
            {
                match event {
                    PlayerEvent::Error(reason) => panic!("{reason} before {what}"),
                    event if is_it(&event) => return,
                    _ => {},
                }
            }
            panic!("waited for {what}");
        }
    }

    #[test]
    fn starts_after_failures() {
        let _alone = decode::tests::alone();
        // After three, it goes on with the second group.
        for failures in 0..=4 {
            let film = film(|shared| shared.faults.samples.store(failures, Ordering::Relaxed));
            film.until("being ready", |event| matches!(event, PlayerEvent::StateChanged(_)));
        }
    }

    #[test]
    fn leaves_a_stuck_chip() {
        let _alone = decode::tests::alone();
        for (wait, by_processor) in [(0, false), (1_100, true)] {
            let film = film(|shared| {
                shared.faults.samples.store(1, Ordering::Relaxed);
                *shared.faults.wait.lock().unwrap() = Duration::from_millis(wait);
            });
            film.until("being ready", |event| matches!(event, PlayerEvent::StateChanged(_)));
            let opened = film.player.shared.faults.opened.lock().unwrap();
            assert_eq!(opened[..2], [false, by_processor], "after {wait} ms");
        }
    }

    #[test]
    fn opens_later() {
        let _alone = decode::tests::alone();
        let film = |times| film(|shared| shared.faults.opening.store(times, Ordering::Relaxed));
        film(2).until("being ready", |event| matches!(event, PlayerEvent::StateChanged(_)));
        // The page hears of it if there really is none.
        let film = film(u32::MAX);
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if let Ok(PlayerEvent::Error(_)) = film.events.recv_timeout(Duration::from_millis(100)) {
                return;
            }
        }
        panic!("no error");
    }

    /// Shows all pictures that are not in damaged groups.
    #[test]
    fn plays_past_damage() {
        let _alone = decode::tests::alone();
        const S: Micros = SECOND;
        // Whole groups or the ends of some, one alone or next to each other.
        for (damaged, least) in [
            (vec![0..S], 120),
            (vec![0..S, S + 80_000..2 * S], 95),
            (vec![2 * S + 500_000..3 * S, 3 * S + 500_000..4 * S], 95),
            (vec![S + 500_000..S + 560_000, 2 * S + 500_000..5 * S], 50),
            (vec![5 * S + 500_000..5 * S + 600_000], 120),
        ] {
            let film = film(|shared| *shared.faults.damaged.lock().unwrap() = damaged.clone());
            film.source.set_duration(6.08);
            film.source.set_ended(true);
            film.player.set_playback_rate(3.0).unwrap();
            film.player.play().unwrap();
            film.until(&format!("the end with {damaged:?}"), |event| {
                matches!(event, PlayerEvent::EndOfStream)
            });
            let (frames, _) = film.player.frame_counts();
            assert!((least..=150).contains(&frames), "{frames} pictures with {damaged:?}");
        }
    }

    /// What is captured needs neither eyes nor ears here.
    #[test]
    fn gives_tracks_of_what_it_plays() {
        let _alone = decode::tests::alone();
        let film = film(|_| {});
        film.source.set_duration(6.08);
        film.source.set_ended(true);
        film.player.set_out_of_sight(true);
        film.player.set_mute(true).unwrap();
        let tap = film.player.shared.tap.clone();
        let track = tap.track(MediaStreamType::Video);
        let pictures = Arc::new(AtomicU32::new(0));
        let count = pictures.clone();
        let listener = track.listen(move |live| {
            count.fetch_add(
                u32::from(matches!(live, crate::track::Live::Picture(_))),
                Ordering::Relaxed,
            );
        });
        film.player.play().unwrap();
        let start = Instant::now();
        while pictures.load(Ordering::Relaxed) < 20 {
            assert!(start.elapsed() < Duration::from_secs(8), "too few pictures");
            thread::sleep(Duration::from_millis(10));
        }
        drop(listener);
    }

    /// Out of sight, time goes on without pictures. Afterwards there are some at once.
    #[test]
    fn leaves_pictures_out() {
        let _alone = decode::tests::alone();
        let film = film(|_| {});
        film.source.set_duration(6.08);
        film.source.set_ended(true);
        film.player.set_out_of_sight(true);
        film.player.play().unwrap();
        film.until("being ready", |event| matches!(event, PlayerEvent::StateChanged(_)));
        while film.events.recv_timeout(Duration::from_millis(1_500)).is_ok()
            && film.player.position().unwrap() < 1.5
        {}
        let (frames, _) = film.player.frame_counts();
        assert!(film.player.position().unwrap() >= 1.0, "time stands still");
        assert!(frames < 10, "{frames} pictures that nobody saw");

        let is_picture = |event: &PlayerEvent| matches!(event, PlayerEvent::VideoFrameUpdated);
        film.player.set_out_of_sight(false);
        film.until("a picture", is_picture);
        thread::sleep(Duration::from_secs(1));
        let (seen, _) = film.player.frame_counts();
        assert!((frames + 10..frames + 60).contains(&seen), "{seen} pictures after {frames}");

        // A page that stops it, to draw it somewhere, gets the picture of that moment.
        film.player.set_out_of_sight(true);
        thread::sleep(Duration::from_millis(300));
        while film.events.try_recv().is_ok() {}
        film.player.pause().unwrap();
        film.until("the picture of the pause", is_picture);

        // One that is played to its end says so.
        film.player.set_playback_rate(4.0).unwrap();
        film.player.play().unwrap();
        film.until("the end", |event| matches!(event, PlayerEvent::EndOfStream));
        film.player.seek(1.0).unwrap();
        film.until("the seek", |event| matches!(event, PlayerEvent::SeekDone(_)));
    }

    /// In a hidden tab, pictures go on for a moment, and then only the time does.
    #[test]
    fn rests_in_a_hidden_tab() {
        let _alone = decode::tests::alone();
        let film = film(|_| {});
        film.source.set_duration(6.08);
        film.source.set_ended(true);
        film.player.play().unwrap();
        film.until("a picture", |event| matches!(event, PlayerEvent::VideoFrameUpdated));
        let counted = || film.player.frame_counts().0;

        // Only a short look into another tab.
        film.player.set_in_hidden_tab(true);
        thread::sleep(KEPT_IN_HIDDEN_TAB / 2);
        film.player.set_in_hidden_tab(false);
        assert!(!film.player.shared.control().outdated);

        film.player.set_in_hidden_tab(true);
        thread::sleep(KEPT_IN_HIDDEN_TAB * 2);
        assert!(film.player.shared.control().outdated, "still decodes");
        let (before, position) = (counted(), film.player.position().unwrap());
        thread::sleep(Duration::from_millis(700));
        assert_eq!(counted(), before);
        assert!(film.player.position().unwrap() > position + 0.4, "time stands still");

        while film.events.try_recv().is_ok() {}
        film.player.set_in_hidden_tab(false);
        film.until("a picture", |event| matches!(event, PlayerEvent::VideoFrameUpdated));
        thread::sleep(Duration::from_millis(700));
        assert!(counted() >= before + 8, "{} pictures after {before}", counted());
    }

    /// A silent film that the computer is too slow for leaves time for the page, but still moves.
    #[test]
    fn leaves_time_when_too_slow() {
        let _alone = decode::tests::alone();
        // GitHub's Macs wake a waiting thread up to 150 ms late, so the shares say nothing there, and
        // some seconds may go by between two pictures.
        let is_late = cfg!(target_os = "macos");
        let time = if is_late { 6.0 } else { 2.5 };
        // With 130 ms it jumps ahead just before it finds out.
        let kinds = [(true, 100, 0.0..0.5), (true, 130, 0.0..0.5), (false, 100, 0.8..1.1), (true, 5, 0.0..0.3)];
        for (muted, slow, share) in kinds {
            let film = film(|_| {});
            // Twice, to be long enough.
            film.source.set_offset(film.buffer, 6.0);
            let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/files/video.frag.mp4");
            film.source.append(film.buffer, std::fs::read(file).unwrap().into()).unwrap();
            film.source.set_duration(12.08);
            film.source.set_ended(true);
            film.player.set_mute(muted).unwrap();
            film.until("being ready", |event| matches!(event, PlayerEvent::StateChanged(_)));
            *film.player.shared.faults.slow.lock().unwrap() = Duration::from_millis(slow);
            film.player.play().unwrap();
            // It looks once a second, and may need the second look to see that it is too slow. With
            // sound it never pauses, and later it would jump ahead in the film, without pictures.
            thread::sleep(Duration::from_millis(if muted { 2_800 } else { 1_800 }));
            while film.events.try_recv().is_ok() {}
            let spent = *film.player.shared.faults.spent.lock().unwrap();
            thread::sleep(Duration::from_secs_f64(time));
            let spent = *film.player.shared.faults.spent.lock().unwrap() - spent;
            let part = spent.as_secs_f64() / time;
            assert!(is_late || share.contains(&part), "decoded {part} of the time, muted {muted}, {slow} ms");
            let shown = film.events.try_iter();
            let shown = shown.filter(|event| matches!(event, PlayerEvent::VideoFrameUpdated)).count();
            let least = match slow > 40 {
                _ if is_late => 1,
                true => 2,
                false => 40,
            };
            assert!(shown >= least, "{shown} pictures, muted {muted}, {slow} ms");
        }
    }

    /// One of the last pictures takes so long that time gets to the end before.
    #[test]
    fn shows_the_last_picture() {
        let _alone = decode::tests::alone();
        let film = film(|shared| {
            shared.faults.from.store(5_800_000, Ordering::Relaxed);
            shared.faults.samples.store(1, Ordering::Relaxed);
            *shared.faults.wait.lock().unwrap() = Duration::from_millis(300);
        });
        film.source.set_ended(true);
        film.player.set_playback_rate(4.0).unwrap();
        film.player.play().unwrap();
        film.until("the end", |event| matches!(event, PlayerEvent::EndOfStream));
        let last = film.source.last_before(Kind::Video, Micros::MAX / 2);
        let taken = || film.player.shared.faults.taken.lock().unwrap().last().unwrap().0;
        let end = Instant::now() + Duration::from_secs(10);
        while taken() < last {
            assert!(Instant::now() < end, "{} is the last picture instead of {last}", taken());
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// A failure just when the quality changes, before or after the first picture of the new one.
    /// This looks at which pictures come, not at when.
    #[test]
    fn changes_size_after_failures() {
        let _alone = decode::tests::alone();
        const CHANGE: Micros = 2_080_000;
        const LAST: Micros = 4_480_000;
        let change = |failures, from, complete_from: Micros| {
            let film = film(|shared| shared.faults.patient.store(true, Ordering::Relaxed));
            film.source.remove(film.buffer, 2.08..f64::INFINITY);
            let end = film.source.buffered(film.buffer)[0].end;
            film.source.set_window(film.buffer, end, f64::INFINITY);
            film.player.play().unwrap();
            film.until("0.4 s", |event| {
                matches!(event, PlayerEvent::PositionChanged(now) if *now > 0.4)
            });
            let faults = &film.player.shared.faults;
            faults.from.store(from, Ordering::Relaxed);
            faults.samples.store(failures, Ordering::Relaxed);
            let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/files/large.frag.mp4");
            film.source.append(film.buffer, std::fs::read(file).unwrap().into()).unwrap();
            film.player.set_playback_rate(2.0).unwrap();
            let end = Instant::now() + Duration::from_secs(60);
            while faults.taken.lock().unwrap().last().is_none_or(|(time, _)| *time < LAST) {
                assert!(Instant::now() < end, "still at {:?}", faults.taken.lock().unwrap().last());
                if let Ok(PlayerEvent::Error(reason)) =
                    film.events.recv_timeout(Duration::from_millis(20))
                {
                    panic!("{reason}");
                }
            }
            let what = format!("{failures} failures from {from}");
            assert_eq!(faults.samples.load(Ordering::Relaxed), 0, "{what}");
            let taken = faults.taken.lock().unwrap();
            assert!(taken.is_sorted_by(|one, next| one.0 < next.0), "{what}: {taken:?}");
            assert!(taken.iter().all(|(time, width)| (*width == 640) == (*time >= CHANGE)));
            let missing: Vec<Micros> = (complete_from..=LAST)
                .step_by(40_000)
                .filter(|time| !taken.iter().any(|(taken, _)| taken == time))
                .collect();
            assert!(missing.is_empty(), "{what}: without {missing:?}");
        };
        std::thread::scope(|scope| {
            for from in [1_900_000, CHANGE, 2_200_000] {
                // Once, nothing is lost. After three times, the rest of that second is.
                scope.spawn(move || change(1, from, CHANGE));
                let next = if from < CHANGE { CHANGE } else { CHANGE + SECOND };
                scope.spawn(move || change(3, from, next));
            }
        });
    }
}
