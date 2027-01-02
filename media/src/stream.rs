//! Plays a `MediaStream`: what a camera, a call or a canvas gives, as soon as it is there. Only the
//! newest picture is kept, and a little sound, as [`Jitter`] says.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use servo_base::generic_channel::GenericCallback;
use servo_base::id::PipelineId;
use servo_malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use servo_media::MediaInstanceError;
use servo_media::audio::sink::Speaker as Wanted;
use servo_media::traits::MediaInstance;
use servo_media_player::metadata::Metadata;
use servo_media_player::video::VideoFrame;
use servo_media_player::{PlaybackState, Player, PlayerError, PlayerEvent};
use servo_media_streams::MediaStreamType;
use servo_media_streams::registry::MediaStreamId;

use crate::jitter::{Jitter, RATE};
use crate::output::Choice;
use crate::player::{KEPT_IN_HIDDEN_TAB, LONGEST_WAIT_FOR_PICTURE, Planes, Renderer, new_id};
use crate::track::{Frame, Listener, Live, StreamTrack, Tracks};
use crate::web_audio;

/// How long it goes on without any track.
const BETWEEN_TRACKS: Duration = Duration::from_millis(50);
/// How often the page hears where playback is.
const TICK: Duration = Duration::from_millis(200);

#[derive(Default)]
struct State {
    /// Whether something below has changed since the thread looked.
    changed: bool,
    playing: bool,
    muted: bool,
    volume: f64,
    closed: bool,
    out_of_sight: bool,
    hidden_since: Option<Instant>,
    /// The newest picture, until it is shown.
    picture: Option<Arc<Frame>>,
    /// For how long it has played, and since when it does now.
    before: Duration,
    since: Option<Instant>,
    /// How many pictures came, and how many of them were not shown because the next was there.
    frames: u32,
    late: u32,
    shown: u32,
    /// Whether pictures were left out, and none was shown since.
    outdated: bool,
}

impl State {
    fn position(&self) -> Duration {
        self.before + self.since.map_or(Duration::ZERO, |since| since.elapsed())
    }

    fn run(&mut self, runs: bool) {
        if runs != self.since.is_some() {
            self.before = self.position();
            self.since = runs.then(Instant::now);
        }
    }

    fn is_unseen(&self) -> bool {
        self.out_of_sight
            || self.hidden_since.is_some_and(|since| since.elapsed() >= KEPT_IN_HIDDEN_TAB)
    }
}

struct Shared {
    state: Mutex<State>,
    condition: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.state();
        change(&mut state);
        state.changed = true;
        self.condition.notify_all();
    }
}

/// The sound of one track.
struct Voice {
    track: StreamTrack,
    sound: Arc<Mutex<Jitter>>,
    _listener: Listener,
}

type Voices = Arc<Mutex<Vec<Arc<Mutex<Jitter>>>>>;

/// Brings the sound of all tracks to the device, until it is dropped.
struct Speaker {
    running: Arc<AtomicBool>,
    voices: Voices,
    /// As the bits of an `f32`.
    volume: Arc<AtomicUsize>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Speaker {
    fn new(page: Option<PipelineId>, choice: Choice) -> Self {
        let speaker = Self {
            running: Arc::new(AtomicBool::new(true)),
            voices: Voices::default(),
            volume: Arc::default(),
        };
        let (running, voices, volume) =
            (speaker.running.clone(), speaker.voices.clone(), speaker.volume.clone());
        start("Stream sound", move || {
            let mut pieces = Vec::new();
            let fill = |waiting: &mut std::collections::VecDeque<_>, wanted: usize| {
                pieces.clear();
                pieces.resize(wanted.saturating_sub(waiting.len()), [0.0; 2]);
                lock(&voices).iter().for_each(|voice| lock(voice).mix(&mut pieces));
                let volume = f32::from_bits(volume.load(Ordering::Relaxed) as u32);
                waiting.extend(pieces.iter().map(|frame| {
                    frame.map(|value: f32| (value * volume).clamp(-1.0, 1.0))
                }));
            };
            web_audio::Shared::default().play(RATE, page, &choice, &running, fill, || true);
        });
        speaker
    }

    fn set_volume(&self, volume: f64) {
        self.volume.store((volume as f32).to_bits() as usize, Ordering::Relaxed);
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

fn start(name: &str, run: impl FnOnce() + Send + 'static) {
    if let Err(error) = thread::Builder::new().name(name.into()).spawn(run) {
        log::error!("Could not start a thread for {name}: {error}");
    }
}

struct StreamThread {
    /// Whose sound it is.
    page: Option<PipelineId>,
    choice: Choice,
    shared: Arc<Shared>,
    tracks: Tracks,
    events: GenericCallback<PlayerEvent>,
    renderer: Option<Renderer>,
    video: Option<(StreamTrack, Option<Listener>)>,
    voices: Vec<Voice>,
    speaker: Option<Speaker>,
    /// Whether the page knows what there is.
    told: bool,
    /// What it was told last about whether it plays.
    playing: bool,
    ended: bool,
    /// Since when there is no track at all. The page may be about to put in another one.
    empty: Option<Instant>,
    shown: bool,
}

impl StreamThread {
    fn send(&self, event: PlayerEvent) {
        let _ = self.events.send(event);
    }

    fn run(mut self) {
        let mut ticked = Instant::now();
        loop {
            let (picture, playing, silent, volume, unseen) = {
                let mut state = self.shared.state();
                if !state.changed && !state.closed {
                    let time = match (state.since, state.hidden_since) {
                        _ if self.told && self.empty.is_some() && !self.ended => BETWEEN_TRACKS,
                        (Some(_), _) => TICK,
                        (None, Some(_)) => KEPT_IN_HIDDEN_TAB,
                        _ => Duration::from_secs(60),
                    };
                    let waited = self.shared.condition.wait_timeout(state, time);
                    state = waited.unwrap_or_else(PoisonError::into_inner).0;
                }
                if state.closed {
                    return;
                }
                state.changed = false;
                let silent = state.muted || state.volume <= 0.0;
                (state.picture.take(), state.playing, silent, state.volume, state.is_unseen())
            };
            // Listeners come and go without the lock, as they take it.
            let tracks = self.tracks.get();
            self.empty = tracks.is_empty().then(|| self.empty.unwrap_or_else(Instant::now));
            let is_between = self.empty.is_some_and(|since| since.elapsed() < BETWEEN_TRACKS);
            let tracks: Vec<_> =
                tracks.into_iter().filter(|track| !track.has_ended()).collect();
            let of = |kind| tracks.iter().filter(move |track| track.kind() == kind);
            let sounds: Vec<_> = of(MediaStreamType::Audio).cloned().collect();
            let video = of(MediaStreamType::Video).next().filter(|_| self.renderer.is_some());
            self.follow_video(video.cloned(), playing, unseen);
            self.follow_sound(&sounds, playing && !silent, volume);

            if let Some(picture) = picture
                && (playing || !self.shown)
                && self.video.is_some()
            {
                self.show(&picture);
            }
            let there_is = self.shown || self.video.is_none() && !sounds.is_empty();
            if there_is && !self.told {
                self.told = true;
                self.playing = !playing;
                let size = (self.video.as_ref()).and_then(|(track, _)| track.size());
                let (width, height) = size.unwrap_or_default();
                self.send(PlayerEvent::MetadataUpdated(Metadata {
                    duration: None,
                    width,
                    height,
                    format: String::new(),
                    is_seekable: false,
                    video_tracks: self.video.iter().map(|_| String::new()).collect(),
                    audio_tracks: sounds.iter().map(|_| String::new()).collect(),
                    is_live: true,
                    title: None,
                }));
                if self.shown {
                    self.send(PlayerEvent::VideoFrameUpdated);
                }
            }
            if !self.told {
                continue;
            }
            if tracks.is_empty() != self.ended && !(is_between && !self.ended) {
                self.ended = tracks.is_empty();
                self.shared.state().run(false);
                if self.ended {
                    // Exactly the same, or it would not be at the end.
                    let position = self.shared.state().position().as_micros() as u64;
                    self.send(PlayerEvent::PositionChanged(position as f64 / 1e6));
                    let duration = Duration::from_micros(position);
                    self.send(PlayerEvent::DurationChanged(Some(duration)));
                    self.send(PlayerEvent::EndOfStream);
                } else {
                    // The page has put new tracks in.
                    self.send(PlayerEvent::DurationChanged(None));
                    self.playing = !playing;
                }
            }
            if self.ended {
                continue;
            }
            if playing != self.playing {
                self.playing = playing;
                let state = if playing { PlaybackState::Playing } else { PlaybackState::Paused };
                self.send(PlayerEvent::StateChanged(state));
            }
            let position = {
                let mut state = self.shared.state();
                // It may have changed just now, and stays as `pause` left it.
                let runs = playing && state.playing;
                state.run(runs);
                runs.then(|| state.position())
            };
            if let Some(position) = position
                && ticked.elapsed() >= TICK
            {
                ticked = Instant::now();
                self.send(PlayerEvent::PositionChanged(position.as_secs_f64()));
            }
        }
    }

    fn follow_video(&mut self, track: Option<StreamTrack>, playing: bool, unseen: bool) {
        let same = |(one, _): &(StreamTrack, _)| {
            track.as_ref().is_some_and(|track| track.id() == one.id())
        };
        if !self.video.as_ref().is_some_and(same) {
            // The last picture stays, as of a call that is over.
            // The first picture of another one is shown also while it is paused.
            self.shown &= track.is_none();
            self.video = track.map(|track| (track, None));
        }
        let Some((track, listener)) = &mut self.video else {
            return;
        };
        let wanted = !self.shown || playing && !unseen;
        if !wanted {
            if listener.take().is_some() {
                self.shared.state().outdated = playing;
            }
        } else if listener.is_none() {
            let shared = self.shared.clone();
            *listener = Some(track.listen(move |live| {
                shared.change(|state| {
                    if let Live::Picture(picture) = live {
                        state.frames = state.frames.wrapping_add(1);
                        if state.picture.replace(picture).is_some() {
                            state.late = state.late.wrapping_add(1);
                        }
                    }
                });
            }));
        }
    }

    fn follow_sound(&mut self, tracks: &[StreamTrack], audible: bool, volume: f64) {
        if !audible || tracks.is_empty() {
            self.voices.clear();
            self.speaker = None;
            return;
        }
        let (page, choice) = (self.page, &self.choice);
        let speaker = self.speaker.get_or_insert_with(|| Speaker::new(page, choice.clone()));
        speaker.set_volume(volume);
        let is_there = |voice: &Voice, track: &StreamTrack| voice.track.id() == track.id();
        let count = self.voices.len();
        self.voices.retain(|voice| tracks.iter().any(|track| is_there(voice, track)));
        let mut changed = self.voices.len() != count;
        for track in tracks {
            if self.voices.iter().any(|voice| is_there(voice, track)) {
                continue;
            }
            changed = true;
            let sound = Arc::new(Mutex::new(Jitter::new(RATE)));
            let (own, shared) = (sound.clone(), self.shared.clone());
            let listener = track.listen(move |live| match live {
                Live::Sound(new) => lock(&own).push(&new.samples),
                // The thread sees that the track has ended.
                Live::Ended => shared.change(|_| {}),
                Live::Picture(_) => {},
            });
            self.voices.push(Voice { track: track.clone(), sound, _listener: listener });
        }
        if changed {
            *lock(&speaker.voices) = self.voices.iter().map(|voice| voice.sound.clone()).collect();
        }
    }

    fn show(&mut self, picture: &Frame) {
        let Some(renderer) = &self.renderer else {
            return;
        };
        let (width, height) = picture.size();
        let (width, height) = (width as i32, height as i32);
        let planes = Planes::new(width, picture.upright(), picture.picture.color);
        if let Some(frame) = VideoFrame::new(width, height, Arc::new(planes)) {
            renderer.lock().unwrap_or_else(PoisonError::into_inner).render(frame);
            self.shown = true;
            let mut state = self.shared.state();
            state.outdated = false;
            state.shown = state.shown.wrapping_add(1);
            drop(state);
            if self.told {
                self.send(PlayerEvent::VideoFrameUpdated);
            }
        }
    }
}

/// What an element has whose `srcObject` is a `MediaStream`. Everything ends when it is dropped.
pub struct StreamPlayer {
    id: usize,
    choice: Choice,
    shared: Arc<Shared>,
    tracks: Tracks,
    _changed: Arc<dyn Fn() + Send + Sync>,
}

impl StreamPlayer {
    /// `tracks` can change while it plays.
    pub fn new(
        page: Option<PipelineId>,
        tracks: Tracks,
        events: GenericCallback<PlayerEvent>,
        renderer: Option<Renderer>,
    ) -> Self {
        let state = State { changed: true, volume: 1.0, ..State::default() };
        let shared = Arc::new(Shared { state: Mutex::new(state), condition: Condvar::new() });
        let own = shared.clone();
        let changed: Arc<dyn Fn() + Send + Sync> = Arc::new(move || own.change(|_| {}));
        tracks.watch(&changed);
        let choice = Choice::default();
        let thread = StreamThread {
            page,
            choice: choice.clone(),
            shared: shared.clone(),
            tracks: tracks.clone(),
            events,
            renderer,
            video: None,
            voices: Vec::new(),
            speaker: None,
            told: false,
            playing: false,
            ended: false,
            empty: None,
            shown: false,
        };
        start("Stream", move || thread.run());
        Self { id: new_id(), choice, shared, tracks, _changed: changed }
    }
}

impl Drop for StreamPlayer {
    fn drop(&mut self) {
        self.shared.change(|state| state.closed = true);
    }
}

impl MallocSizeOf for StreamPlayer {
    fn size_of(&self, _: &mut MallocSizeOfOps) -> usize {
        0
    }
}

impl MediaInstance for StreamPlayer {
    fn get_id(&self) -> usize {
        self.id
    }

    fn mute(&self, muted: bool) -> Result<(), MediaInstanceError> {
        self.shared.change(|state| state.muted = muted);
        Ok(())
    }

    fn suspend(&self) -> Result<(), MediaInstanceError> {
        let _ = self.pause();
        Ok(())
    }

    fn resume(&self) -> Result<(), MediaInstanceError> {
        let _ = self.play();
        Ok(())
    }
}

type Done = Result<(), PlayerError>;

impl Player for StreamPlayer {
    fn play(&self) -> Done {
        self.shared.change(|state| state.playing = true);
        Ok(())
    }

    fn pause(&self) -> Done {
        self.shared.change(|state| {
            state.playing = false;
            state.run(false);
        });
        Ok(())
    }

    fn paused(&self) -> bool {
        !self.shared.state().playing
    }

    fn can_resume(&self) -> bool {
        true
    }

    fn stop(&self) -> Done {
        self.shared.change(|state| state.closed = true);
        Ok(())
    }

    fn seek(&self, _: f64) -> Done {
        Err(PlayerError::NonSeekableStream)
    }

    fn seekable(&self) -> Vec<Range<f64>> {
        Vec::new()
    }

    fn set_mute(&self, muted: bool) -> Done {
        self.shared.change(|state| state.muted = muted);
        Ok(())
    }

    fn muted(&self) -> bool {
        self.shared.state().muted
    }

    fn set_volume(&self, volume: f64) -> Done {
        self.shared.change(|state| state.volume = volume);
        Ok(())
    }

    fn volume(&self) -> f64 {
        self.shared.state().volume
    }

    fn set_input_size(&self, _: u64) -> Done {
        Ok(())
    }

    fn set_seekable(&self, _: bool) -> Done {
        Ok(())
    }

    fn set_download_buffering_enabled(&self, _: bool) -> Done {
        Ok(())
    }

    /// What is live has only one speed, as the standard says.
    fn set_playback_rate(&self, _: f64) -> Done {
        Ok(())
    }

    fn playback_rate(&self) -> f64 {
        1.0
    }

    fn push_data(&self, _: Vec<u8>) -> Done {
        Err(PlayerError::BufferPushFailed)
    }

    fn end_of_stream(&self) -> Done {
        Ok(())
    }

    fn buffered(&self) -> Vec<Range<f64>> {
        Vec::new()
    }

    /// Adds a track to those there are.
    fn set_stream(&self, id: &MediaStreamId, _: bool) -> Done {
        let track = StreamTrack::find(id).ok_or(PlayerError::SetStreamFailed)?;
        let mut tracks = self.tracks.get();
        if tracks.iter().all(|other| other.id() != *id) {
            tracks.push(track);
            self.tracks.set(tracks);
        }
        Ok(())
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
        Some(self.shared.state().position().as_secs_f64())
    }

    fn set_out_of_sight(&self, out_of_sight: bool) {
        if self.shared.state().out_of_sight != out_of_sight {
            self.shared.change(|state| state.out_of_sight = out_of_sight);
        }
    }

    fn set_speaker(&self, speaker: Option<String>) {
        self.choice.set(speaker.map_or(Wanted::Default, Wanted::Named));
    }

    fn set_in_hidden_tab(&self, is_hidden: bool) {
        if self.shared.state().hidden_since.is_some() != is_hidden {
            self.shared.change(|state| state.hidden_since = is_hidden.then(Instant::now));
        }
    }

    fn wait_for_picture(&self) {
        let start = Instant::now();
        while self.shared.state().outdated && start.elapsed() < LONGEST_WAIT_FOR_PICTURE {
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn shown(&self) -> (u32, f64) {
        let state = self.shared.state();
        (state.shown, state.position().as_secs_f64())
    }

    fn frame_counts(&self) -> (u32, u32) {
        let state = self.shared.state();
        (state.frames, state.late)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use servo_base::generic_channel::GenericSharedMemory;
    use servo_media::player::video::{VideoFrame, VideoFrameRenderer};

    use super::*;
    use crate::decode::{Picture, picture_size};
    use crate::track::Feed;

    /// The sizes and the brightness of what was shown.
    #[derive(Default)]
    struct Screen(Vec<(i32, i32, u8)>);

    impl MallocSizeOf for Screen {
        fn size_of(&self, _: &mut MallocSizeOfOps) -> usize {
            0
        }
    }

    impl VideoFrameRenderer for Screen {
        fn render(&mut self, frame: VideoFrame) {
            let brightness = frame.planes().unwrap().0[0];
            self.0.push((frame.get_width(), frame.get_height(), brightness));
        }
    }

    fn picture(feed: &Feed, brightness: u8, rotation: u16) {
        let mut pixels = vec![128; picture_size(4, 2)];
        pixels[..8].fill(brightness);
        let pixels = GenericSharedMemory::from_bytes(&pixels);
        let picture = Picture::new(0, 4, 2, pixels, Default::default()).unwrap();
        feed.picture(Frame { picture, rotation });
    }

    struct Playing {
        player: StreamPlayer,
        tracks: Tracks,
        screen: Arc<Mutex<Screen>>,
        events: Receiver<PlayerEvent>,
    }

    fn play(tracks: Vec<StreamTrack>) -> Playing {
        let own = Tracks::default();
        own.set(tracks);
        let (sender, events) = channel();
        let tell = GenericCallback::new(move |event: Result<PlayerEvent, _>| {
            let _ = sender.send(event.unwrap());
        });
        let screen = Arc::new(Mutex::new(Screen::default()));
        let player = StreamPlayer::new(None, own.clone(), tell.unwrap(), Some(screen.clone()));
        Playing { player, tracks: own, screen, events }
    }

    impl Playing {
        #[track_caller]
        fn until(&self, what: &str, is_it: impl Fn(&PlayerEvent) -> bool) {
            let end = Instant::now() + Duration::from_secs(5);
            while let Ok(event) =
                self.events.recv_timeout(end.saturating_duration_since(Instant::now()))
            {
                if is_it(&event) {
                    return;
                }
            }
            panic!("waited for {what}");
        }

        #[track_caller]
        fn until_shown(&self, picture: (i32, i32, u8)) {
            self.until("a picture", |event| {
                matches!(event, PlayerEvent::VideoFrameUpdated)
                    && lock(&self.screen).0.last() == Some(&picture)
            });
        }
    }

    #[test]
    fn shows_the_newest_picture() {
        let (track, feed) = StreamTrack::new(MediaStreamType::Video, || {});
        let playing = play(vec![track]);
        // It waits for a picture, and shows that also when it is paused.
        assert!(playing.events.recv_timeout(Duration::from_millis(100)).is_err());
        picture(&feed, 50, 90);
        playing.until("the size", |event| {
            matches!(event, PlayerEvent::MetadataUpdated(data)
                if (data.width, data.height, data.duration) == (2, 4, None))
        });
        playing.until_shown((2, 4, 50));
        picture(&feed, 60, 0);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(lock(&playing.screen).0.len(), 1, "it is paused");

        playing.player.play().unwrap();
        playing.until("playing", |event| {
            matches!(event, PlayerEvent::StateChanged(PlaybackState::Playing))
        });
        picture(&feed, 70, 0);
        playing.until_shown((4, 2, 70));
        thread::sleep(Duration::from_millis(100));
        playing.player.pause().unwrap();
        let position = playing.player.position().unwrap();
        assert!(position >= 0.1, "{position}");
        thread::sleep(Duration::from_millis(50));
        assert_eq!(playing.player.position().unwrap(), position);
        assert!(playing.player.shown().0 >= 2);
    }

    #[test]
    fn follows_its_stream() {
        let (track, feed) = StreamTrack::new(MediaStreamType::Video, || {});
        let playing = play(Vec::new());
        playing.player.play().unwrap();
        playing.tracks.set(vec![track.clone()]);
        picture(&feed, 50, 0);
        playing.until_shown((4, 2, 50));
        assert!(feed.is_heard());

        // Nobody has to make pictures that are not seen.
        playing.player.set_out_of_sight(true);
        let start = Instant::now();
        while feed.is_heard() {
            assert!(start.elapsed() < Duration::from_secs(2), "it still listens");
            thread::sleep(Duration::from_millis(5));
        }
        playing.player.set_out_of_sight(false);

        track.stop();
        playing.until("the end", |event| matches!(event, PlayerEvent::EndOfStream));
        let (track, feed) = StreamTrack::new(MediaStreamType::Video, || {});
        playing.tracks.set(vec![track]);
        picture(&feed, 80, 0);
        playing.until_shown((4, 2, 80));

        // One in place of the other is no end, and is seen while it is paused too.
        playing.player.pause().unwrap();
        thread::sleep(Duration::from_millis(20));
        while playing.events.try_recv().is_ok() {}
        let (track, feed) = StreamTrack::new(MediaStreamType::Video, || {});
        playing.tracks.set(Vec::new());
        thread::sleep(Duration::from_millis(10));
        playing.tracks.set(vec![track]);
        picture(&feed, 90, 0);
        playing.until("another picture", |event| {
            assert!(!matches!(event, PlayerEvent::EndOfStream));
            matches!(event, PlayerEvent::VideoFrameUpdated)
        });
        assert_eq!(lock(&playing.screen).0.last(), Some(&(4, 2, 90)));
    }
}
