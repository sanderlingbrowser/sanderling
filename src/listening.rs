//! Turns what the user says into text, for the browser's own pages: the focus page asks what they work
//! on. It begins only when the user presses the button for it, and ends with a pause, when that page
//! is no longer looking, or after half a minute.
//!
//! The sound stays in memory and is gone once it is text. A speech model makes that here, on this
//! computer. It is downloaded when the user agrees to that.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use sanderling_capture::{Access, Effects, Microphone, Problem, Sound, ask};
use sanderling_focus::hearing::{Hearing, LONGEST, RATE};
use sanderling_media::Resampler;
use serde::Serialize;
use servo::Downloader;

use crate::model_files::ModelFile;

/// Moonshine Base (MIT), made small by `Hearing::pack` from
/// https://huggingface.co/UsefulSensors/moonshine-base at 7a73d8d55ac0ba2ef3ae761593f6784b51f96dcf.
const MODEL: ModelFile = ModelFile {
    name: "speech-moonshine-base-1.bin",
    size: 62_596_719,
    sha256: "66a02c658d2997d64bb10d228dd8782f6a2b56153b70c1a961b4330446a2ec6f",
};

/// The microphone closes if the page has not asked for so long, as when its tab is closed.
const PATIENCE: Duration = Duration::from_secs(2);
/// So long a pause means that the user has finished.
const PAUSE: Duration = Duration::from_millis(1800);
/// How long the user can take to begin.
const BEGINNING: Duration = Duration::from_secs(8);
/// So many tenths of a second stay around what was said. With a second of silence before it, the model
/// often hears nothing at all: in 16 of 30 recordings, and in none of them without.
const AROUND: usize = 3;
/// Samples in a tenth of a second, for which the loudness is worked out.
const PIECE: usize = RATE / 10;
/// Nothing that is quieter is speech.
const QUIET: f32 = 0.006;
/// The sound is cleaned, so that no room is louder.
const LOUD_ROOM: f32 = 0.02;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The model is not there.
    Missing,
    /// It is on its way, in percent.
    Coming(u8),
    Ready,
    /// The microphone is being opened.
    Starting,
    /// How loud it is, from 0 to 1.
    Listening(f32),
    /// The sound is being turned into text.
    Thinking,
    Heard(String),
    Failed(Failure),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    /// The model did not arrive.
    Download,
    NoMicrophone,
    /// The system's settings forbid it.
    Denied,
    Microphone,
    /// Nobody has said anything.
    Nothing,
}

struct Shared {
    state: State,
    /// Changes when a run is over, so that its thread has nothing more to say.
    run: u64,
    /// Whether the user has pressed the button again.
    is_finished: bool,
    /// When the page last asked.
    asked: Instant,
}

impl Shared {
    /// Whether no page waits for the answer any more.
    fn is_left(&self) -> bool {
        self.asked.elapsed() > PATIENCE
    }
}

/// The ear of the browser.
pub struct Ear {
    /// Where the model is. None if nothing is kept, and then it cannot hear.
    model: Option<PathBuf>,
    shared: Arc<Mutex<Shared>>,
}

impl Ear {
    /// `folder` is the one that all profiles share.
    pub fn new(folder: Option<PathBuf>) -> Self {
        let model = folder.map(|folder| folder.join(MODEL.name));
        let shared = Shared { state: State::Ready, run: 0, is_finished: false, asked: Instant::now() };
        let ear = Self { model, shared: Arc::new(Mutex::new(shared)) };
        ear.shared().state = ear.resting();
        ear
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        lock(&self.shared)
    }

    fn resting(&self) -> State {
        match self.model.as_ref().is_some_and(|model| model.exists()) {
            true => State::Ready,
            false => State::Missing,
        }
    }

    /// For the page that the user looks at. What was heard, or has gone wrong, is told once.
    pub fn state(&self) -> State {
        let mut shared = self.shared();
        // The page that it was for has gone, and somebody else may look at this one.
        if shared.is_left() && matches!(shared.state, State::Heard(_) | State::Failed(Failure::Nothing)) {
            shared.state = self.resting();
        }
        shared.asked = Instant::now();
        match shared.state {
            State::Heard(_) | State::Failed(_) => {
                let resting = self.resting();
                std::mem::replace(&mut shared.state, resting)
            }
            _ => shared.state.clone(),
        }
    }

    /// Gets the model. The user begins to speak only after that.
    pub fn fetch(&self, downloader: Downloader) {
        let Some(path) = self.model.clone() else { return };
        let Some(run) = self.begin(State::Missing, State::Coming(0)) else { return };
        self.spawn(move || {
            let progress = |percent| {
                run.say(State::Coming(percent));
                true
            };
            let state = match MODEL.fetch(&downloader, &path, &progress) {
                Some(()) => State::Ready,
                None => State::Failed(Failure::Download),
            };
            run.say(state);
        });
    }

    pub fn listen(&self) {
        let Some(path) = self.model.clone() else { return };
        let Some(run) = self.begin(State::Ready, State::Starting) else { return };
        self.spawn(move || {
            let state = match listen(&run) {
                Ok(sound) => {
                    run.say(State::Thinking);
                    understand(&path, &sound, &run)
                }
                Err(failure) => State::Failed(failure),
            };
            run.say(state);
        });
    }

    /// The user has said everything.
    pub fn finish(&self) {
        self.shared().is_finished = true;
    }

    /// Closes the microphone and forgets what was said.
    pub fn stop(&self) {
        let mut shared = self.shared();
        if matches!(shared.state, State::Starting | State::Listening(_) | State::Thinking) {
            shared.run += 1;
            shared.state = State::Ready;
        }
    }

    fn begin(&self, from: State, to: State) -> Option<Run> {
        let mut shared = self.shared();
        if shared.state != from {
            return None;
        }
        shared.run += 1;
        shared.state = to;
        shared.is_finished = false;
        shared.asked = Instant::now();
        Some(Run { shared: self.shared.clone(), number: shared.run })
    }

    fn spawn(&self, work: impl FnOnce() + Send + 'static) {
        let thread = thread::Builder::new().name("Listening".into());
        if thread.spawn(work).is_err() {
            self.shared().state = State::Failed(Failure::Microphone);
        }
    }
}

/// What a thread does for one press of the button.
struct Run {
    shared: Arc<Mutex<Shared>>,
    number: u64,
}

impl Run {
    fn goes_on(&self) -> bool {
        lock(&self.shared).run == self.number
    }

    fn say(&self, state: State) {
        let mut shared = lock(&self.shared);
        if shared.run == self.number {
            shared.state = state;
        }
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What comes from the microphone until the user has finished, on one channel.
fn listen(run: &Run) -> Result<Vec<f32>, Failure> {
    let (answer, answers) = channel();
    ask(Access::Microphone, move |is_allowed| {
        let _ = answer.send(is_allowed);
    });
    loop {
        match answers.recv_timeout(Duration::from_millis(200)) {
            Ok(true) => break,
            Ok(false) => return Err(Failure::Denied),
            Err(RecvTimeoutError::Timeout) if run.goes_on() => {}
            Err(_) => return Err(Failure::Microphone),
        }
    }
    let (sender, sounds) = channel();
    let effects = Effects { echo_cancellation: false, noise_suppression: true, auto_gain: true };
    let on_sound = move |sound: Sound| {
        let _ = sender.send(sound);
    };
    let microphone = Microphone::open(None, effects, on_sound, |_| {});
    // It is open until this function is over.
    let _microphone = microphone.map_err(|problem| match problem {
        Problem::NotFound => Failure::NoMicrophone,
        Problem::Denied => Failure::Denied,
        Problem::Busy | Problem::Failed(_) => Failure::Microphone,
    })?;
    hear(run, &sounds)
}

fn hear(run: &Run, sounds: &Receiver<Sound>) -> Result<Vec<f32>, Failure> {
    let mut resampler = Resampler::new(sanderling_capture::RATE, RATE as u32);
    let mut heard: Vec<f32> = Vec::new();
    let mut speech = Speech::default();
    let mut last = Instant::now();
    run.say(State::Listening(0.0));
    loop {
        {
            let shared = lock(&run.shared);
            if shared.run != run.number || shared.is_left() {
                return Err(Failure::Nothing);
            }
            if shared.is_finished {
                break;
            }
        }
        let sound = match sounds.recv_timeout(Duration::from_millis(100)) {
            Ok(sound) => sound,
            Err(RecvTimeoutError::Timeout) if last.elapsed() < PATIENCE => continue,
            Err(_) => return Err(Failure::Microphone),
        };
        last = Instant::now();
        let channels = usize::from(sound.channels.max(1));
        let frames: Vec<[f32; 2]> = (sound.data.chunks_exact(channels))
            .map(|frame| [frame.iter().sum::<f32>() / channels as f32; 2])
            .collect();
        resampler.push(&frames);
        while let Some([sample, _]) = resampler.next(1.0) {
            heard.push(sample);
            if heard.len() % PIECE == 0 {
                speech.add(&heard[heard.len() - PIECE..]);
                run.say(State::Listening(speech.level()));
            }
        }
        if speech.is_over() || heard.len() >= LONGEST * RATE {
            break;
        }
    }
    let spoken = speech.spoken().ok_or(Failure::Nothing)?;
    heard.truncate(spoken.end * PIECE);
    heard.drain(..spoken.start * PIECE);
    Ok(heard)
}

/// Finds out from the loudness when somebody speaks.
#[derive(Default)]
struct Speech {
    /// How loud the room is without anybody speaking.
    room: Option<f32>,
    loudness: f32,
    has_begun: bool,
    /// How many pieces in a row were loud, and how many were not.
    loud: usize,
    quiet: usize,
    /// How loud every piece was.
    all: Vec<f32>,
}

impl Speech {
    fn add(&mut self, piece: &[f32]) {
        let loudness = (piece.iter().map(|one| one * one).sum::<f32>() / piece.len() as f32).sqrt();
        self.loudness = loudness;
        // Many people speak at once, and that is no loud room.
        let room = self.room.unwrap_or(loudness.min(LOUD_ROOM));
        // It falls at once and rises slowly, so that speaking does not count as the room.
        self.room = Some(if loudness < room { loudness } else { room + (loudness - room) * 0.01 });
        if loudness > QUIET.max(room * 2.5) {
            self.loud += 1;
            self.quiet = 0;
        } else {
            self.quiet += 1;
            self.loud = 0;
        }
        self.all.push(loudness);
        // A click or a knock is shorter.
        self.has_begun |= self.loud >= 2;
    }

    /// The pieces with what was said, and a little around it. By now all of it is known, so that this
    /// is surer than what `add` finds out.
    fn spoken(&self) -> Option<Range<usize>> {
        if !self.has_begun {
            return None;
        }
        let mut sorted = self.all.clone();
        sorted.sort_by(f32::total_cmp);
        let at = |tenth: usize| sorted[(sorted.len() - 1) * tenth / 10];
        // Somebody who never pauses leaves no silence to compare with.
        let least = (at(1) * 2.5).min(at(9) * 0.3).max(QUIET);
        let begin = self.all.windows(2).position(|two| two.iter().all(|one| *one > least))?;
        let end = self.all.iter().rposition(|one| *one > least)? + 1;
        Some(begin.saturating_sub(AROUND)..(end + AROUND).min(self.all.len()))
    }

    fn is_over(&self) -> bool {
        let quiet = Duration::from_millis(100) * self.quiet as u32;
        quiet >= if self.has_begun { PAUSE } else { BEGINNING }
    }

    /// From 0 to 1, as it looks right.
    fn level(&self) -> f32 {
        (self.loudness * 6.0).sqrt().min(1.0)
    }
}

fn understand(path: &PathBuf, sound: &[f32], run: &Run) -> State {
    let hearing = std::fs::read(path).ok().and_then(|file| Hearing::from_packed(&file));
    let Some(hearing) = hearing else {
        // It is fetched again.
        let _ = std::fs::remove_file(path);
        return State::Failed(Failure::Download);
    };
    match hearing.words(sound, || run.goes_on() && !lock(&run.shared).is_left()) {
        Some(words) if words.chars().any(char::is_alphanumeric) => State::Heard(words),
        _ => State::Failed(Failure::Nothing),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sound(loudness: f32) -> Vec<f32> {
        (0..PIECE).map(|at| if at % 2 == 0 { loudness } else { -loudness }).collect()
    }

    #[test]
    fn speech_ends_with_a_pause() {
        let mut speech = Speech::default();
        let mut add = |loudness: f32, pieces: usize| {
            (0..pieces).for_each(|_| speech.add(&sound(loudness)));
            (speech.has_begun, speech.is_over())
        };
        // A room with some noise, a knock, and then somebody who stops to think.
        assert_eq!(add(0.01, 20), (false, false));
        assert_eq!(add(0.3, 1), (false, false));
        assert_eq!(add(0.01, 5), (false, false));
        assert_eq!(add(0.1, 30), (true, false));
        assert_eq!(add(0.01, 10), (true, false));
        assert_eq!(add(0.1, 30), (true, false));
        assert_eq!(add(0.01, 18), (true, true));
        // Without the knock, and with little of the silence.
        assert_eq!(speech.spoken(), Some(23..99));
        // Somebody who speaks at once, and presses the button before there is a pause.
        let mut quick = Speech::default();
        (0..8).for_each(|_| quick.add(&sound(0.15)));
        assert_eq!(quick.spoken(), Some(0..8));
        (0..18).for_each(|_| quick.add(&sound(0.001)));
        assert!(quick.is_over());
        assert_eq!(quick.spoken(), Some(0..11));
        let mut silence = Speech::default();
        (0..79).for_each(|_| silence.add(&sound(0.0)));
        assert!(!silence.is_over());
        silence.add(&sound(0.0));
        assert!(silence.is_over() && silence.spoken().is_none());
    }

    #[test]
    fn says_things_once_and_only_in_its_own_run() {
        let ear = Ear::new(None);
        assert_eq!(ear.state(), State::Missing);
        let run = ear.begin(State::Missing, State::Starting).unwrap();
        assert!(ear.begin(State::Missing, State::Starting).is_none());
        run.say(State::Heard("a".into()));
        assert_eq!(ear.state(), State::Heard("a".into()));
        assert_eq!(ear.state(), State::Missing);
        let run = ear.begin(State::Missing, State::Thinking).unwrap();
        run.say(State::Heard("for a page that is closed now".into()));
        ear.shared().asked = Instant::now().checked_sub(PATIENCE * 2).unwrap();
        assert_eq!(ear.state(), State::Missing);
        let run = ear.begin(State::Missing, State::Listening(0.0)).unwrap();
        ear.stop();
        run.say(State::Heard("b".into()));
        assert_eq!(ear.state(), State::Ready);
    }
}
