//! Where the pictures and the sound of a film go besides the screen and the speakers, for
//! `captureStream()` of an element.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use servo_base::generic_channel::GenericSharedMemory;
use servo_media::player::video::VideoColor;
use servo_media::streams::MediaStreamType;

use crate::decode::Picture;
use crate::format::{Micros, SECOND};
use crate::jitter::{RATE, Resampler};
use crate::stretch;
use crate::track::{Feed, Frame, LiveSound, StreamTrack};

/// Belongs to an element, whatever it plays. Does nothing until somebody asks for a track.
#[derive(Clone, Default)]
pub struct Tap(Arc<Inner>);

#[derive(Default)]
struct Inner {
    video: Mutex<Option<(StreamTrack, Feed)>>,
    audio: Mutex<Option<(StreamTrack, Feed, Sounds)>>,
    /// Lets the player look whether somebody listens.
    wake: Arc<Mutex<Option<Wake>>>,
}

type Wake = Box<dyn Fn() + Send>;

/// Sound that has gone to the device, but that nobody has heard yet.
struct Sounds {
    rate: u32,
    resampler: Resampler,
    waiting: VecDeque<(Instant, Vec<stretch::Frame>)>,
    before: Micros,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 10 ms.
const PIECE: usize = RATE as usize / 100;
/// No device holds more than this back.
const LONGEST: Duration = Duration::from_secs(1);

impl Tap {
    /// A new track of what is played until [`Self::end`].
    pub fn track(&self, kind: MediaStreamType) -> StreamTrack {
        let new = || {
            let (track, feed) = StreamTrack::new(kind, || {});
            let wake = self.0.wake.clone();
            feed.on_heard(move || {
                if let Some(wake) = &*lock(&wake) {
                    wake();
                }
            });
            (track, feed)
        };
        match kind {
            MediaStreamType::Video => lock(&self.0.video).get_or_insert_with(new).0.another(),
            MediaStreamType::Audio => {
                let with_sounds = || {
                    let (track, feed) = new();
                    let resampler = Resampler::new(RATE, RATE);
                    let waiting = VecDeque::new();
                    (track, feed, Sounds { rate: RATE, resampler, waiting, before: 0 })
                };
                lock(&self.0.audio).get_or_insert_with(with_sounds).0.another()
            }
        }
    }

    /// The film is over, or another one follows. The tracks end.
    pub fn end(&self) {
        // The page hears of it without the lock.
        let old = (lock(&self.0.video).take(), lock(&self.0.audio).take());
        drop(old);
    }

    pub fn is_seen(&self) -> bool {
        lock(&self.0.video).as_ref().is_some_and(|(_, feed)| feed.is_heard())
    }

    pub fn is_heard(&self) -> bool {
        lock(&self.0.audio).as_ref().is_some_and(|(_, feed, _)| feed.is_heard())
    }

    pub fn picture(
        &self,
        width: u32,
        height: u32,
        pixels: &GenericSharedMemory,
        color: VideoColor,
    ) {
        if let Some((_, feed)) = &*lock(&self.0.video)
            && let Some(picture) = Picture::new(0, width, height, pixels.clone(), color)
        {
            feed.picture(Frame { picture, rotation: 0 });
        }
    }

    pub(crate) fn on_wanted(&self, wake: impl Fn() + Send + 'static) {
        *lock(&self.0.wake) = Some(Box::new(wake));
    }

    /// Takes sound that is heard after `delay`, and gives what is heard now. The tracks would be
    /// ahead of the pictures otherwise.
    pub(crate) fn sound(&self, rate: u32, frames: &[stretch::Frame], delay: Duration) {
        let mut audio = lock(&self.0.audio);
        let Some((_, feed, sounds)) = &mut *audio else {
            return;
        };
        if !feed.is_heard() {
            sounds.waiting.clear();
            return;
        }
        if sounds.rate != rate {
            sounds.rate = rate;
            sounds.resampler = Resampler::new(rate, RATE);
        }
        let now = Instant::now();
        sounds.resampler.push(frames);
        let mut due = now + delay.min(LONGEST);
        let mut piece = Vec::with_capacity(PIECE);
        while let Some(frame) = sounds.resampler.next(1.0) {
            piece.push(frame);
            if piece.len() == PIECE {
                due += Duration::from_millis(10);
                sounds.waiting.push_back((due, std::mem::take(&mut piece)));
            }
        }
        if !piece.is_empty() {
            sounds.waiting.push_back((due + Duration::from_millis(10), piece));
        }
        while sounds.waiting.front().is_some_and(|(due, _)| *due <= now)
            && let Some((_, samples)) = sounds.waiting.pop_front()
        {
            let time = sounds.before * SECOND / Micros::from(RATE);
            sounds.before += samples.len() as Micros;
            feed.sound(LiveSound { time, samples });
        }
    }

    /// Playback goes on elsewhere, and what waits is not heard any more.
    pub(crate) fn clear(&self) {
        if let Some((_, _, sounds)) = &mut *lock(&self.0.audio) {
            sounds.waiting.clear();
            sounds.resampler.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::channel;
    use std::thread;

    use super::*;
    use crate::track::Live;

    #[test]
    fn sound_comes_when_it_is_heard() {
        let tap = Tap::default();
        let woken = Arc::new(AtomicUsize::new(0));
        let count = woken.clone();
        tap.on_wanted(move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let track = tap.track(MediaStreamType::Audio);
        let silence = [[0.0; 2]; 4410];
        let loud = [[0.5; 2]; 4410];
        assert!(!tap.is_heard());
        tap.sound(44_100, &loud, Duration::ZERO);

        let (sender, heard) = channel();
        let listener = track.listen(move |live| {
            let _ = sender.send(match live {
                Live::Sound(sound) => Some(sound.samples.clone()),
                _ => None,
            });
        });
        assert!(tap.is_heard());
        assert_eq!(woken.load(Ordering::Relaxed), 1);
        tap.sound(44_100, &loud, Duration::from_millis(100));
        assert!(heard.try_recv().is_err(), "too early");
        thread::sleep(Duration::from_millis(250));
        tap.sound(44_100, &silence, Duration::from_millis(100));
        let samples: Vec<_> = heard.try_iter().flatten().flatten().collect();
        // A tenth of a second, but for what the filter holds back.
        assert!((4300..=4800).contains(&samples.len()), "{} samples", samples.len());
        assert!((samples[2000][0] - 0.5).abs() < 0.01, "{}", samples[2000][0]);

        tap.end();
        assert_eq!(heard.try_iter().last(), Some(None));
        assert!(track.has_ended());
        assert!(!tap.track(MediaStreamType::Audio).has_ended());
        drop(listener);
    }
}
