//! Plays what is read: asks the process that speaks for one sentence after the other, a little
//! ahead, and keeps track of the one that is heard.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use ipc_channel::ipc;
use sanderling_media::{Output, Stretch, open_output};

use crate::process::{self, Speaker};
use crate::speaker::{Answer, Job};
use crate::{Phase, Piece, Shared, voices};

/// What the voice makes.
const RATE: u32 = 24_000;
/// How many sentences are made ahead. They are made much faster than they are heard.
const AHEAD: usize = 3;
/// How long the process is kept when it has nothing to do. Starting it takes a tenth of a second,
/// and it needs about 150 MB.
const KEPT: Duration = Duration::from_secs(30);
const STEP: Duration = Duration::from_millis(15);
/// After a heading or a paragraph. The voice itself leaves a little after each sentence.
const PARAGRAPH_PAUSE: Duration = Duration::from_millis(350);
/// Something is wrong with a process that says nothing for so long.
const LONGEST_SILENCE: Duration = Duration::from_secs(30);
const LONGEST_END: Duration = Duration::from_secs(1);
/// No sentence takes so long, in samples. A process that sends more has gone wrong.
const LONGEST_SENTENCE: usize = 300 * RATE as usize;
const NO_VOICE: &str = "The voice has stopped working.";

/// Starts the thread, if it does not run.
pub(crate) fn start(shared: &Arc<Shared>) {
    let mut is_needed = false;
    shared.change(|inner| is_needed = !std::mem::replace(&mut inner.has_player, true));
    if !is_needed {
        return;
    }
    let own = shared.clone();
    let thread = thread::Builder::new().name("VoicePlayer".into()).spawn(move || {
        let _over = Over(&own);
        Player::new(&own).run();
    });
    if let Err(error) = thread {
        shared.change(|inner| {
            inner.has_player = false;
            inner.state.phase = Phase::Failed(error.to_string());
        });
    }
}

/// So that another one can start, even after a panic.
struct Over<'a>(&'a Shared);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.change(|inner| {
                inner.has_player = false;
                inner.state.phase = Phase::Failed(NO_VOICE.into());
            });
        }
    }
}

struct Connection {
    speaker: Speaker,
    answers: Receiver<Answer>,
    /// The voices that it has.
    voices: Vec<&'static str>,
}

/// A sentence that was asked for.
struct Part {
    number: u64,
    index: usize,
    samples: VecDeque<f32>,
    /// How many samples have come in all.
    received: usize,
    is_done: bool,
    has_begun: bool,
}

struct Player<'a> {
    shared: &'a Shared,
    connection: Option<Connection>,
    output: Option<Box<dyn Output>>,
    pieces: Arc<Vec<Piece>>,
    /// The next piece to ask for.
    next: usize,
    number: u64,
    parts: VecDeque<Part>,
    stretch: Stretch,
    /// What goes to the output next, at the chosen speed.
    ready: VecDeque<[f32; 2]>,
    written: u64,
    last_write: Instant,
    /// Where pieces begin in what is written.
    marks: VecDeque<(u64, usize)>,
    last_answer: Instant,
    /// The process has ended since the last sound.
    has_failed: bool,
}

enum Next {
    /// Goes to this piece.
    Go(usize),
    On,
    Stop,
    Over,
}

impl<'a> Player<'a> {
    fn new(shared: &'a Shared) -> Self {
        Self {
            shared,
            connection: None,
            output: None,
            pieces: Arc::default(),
            next: 0,
            number: 0,
            parts: VecDeque::new(),
            stretch: Stretch::new(RATE),
            ready: VecDeque::new(),
            written: 0,
            last_write: Instant::now(),
            marks: VecDeque::new(),
            last_answer: Instant::now(),
            has_failed: false,
        }
    }

    fn run(&mut self) {
        loop {
            match self.wait() {
                Next::Go(index) => self.go(index),
                Next::On => {}
                Next::Stop => {
                    self.clear();
                    continue;
                }
                Next::Over => return,
            }
            if let Err(error) = self.step() {
                log::warn!("reading aloud: {error}");
                self.connection = None;
                if std::mem::replace(&mut self.has_failed, true) {
                    self.shared.change(|inner| {
                        if inner.wish.is_none() {
                            inner.pieces = Arc::default();
                            inner.state.place = None;
                            inner.state.phase = Phase::Failed(NO_VOICE.into());
                        }
                    });
                } else {
                    // Once more, from the sentence that was being read.
                    let index = self.current();
                    self.go(index);
                }
            }
        }
    }

    /// The piece that is heard, or comes next.
    fn current(&self) -> usize {
        let heard = self.marks.front().map(|(_, index)| *index);
        heard.or(self.parts.front().map(|part| part.index)).unwrap_or(self.next)
    }

    /// Waits until there is something to do.
    fn wait(&mut self) -> Next {
        let mut inner = self.shared.lock();
        let mut since = None;
        loop {
            if inner.is_over {
                inner.has_player = false;
                return Next::Over;
            }
            let is_paused = inner.is_paused;
            if let Some(index) = inner.wish.take_if(|_| !is_paused) {
                self.pieces = inner.pieces.clone();
                return Next::Go(index);
            }
            let is_same = Arc::ptr_eq(&self.pieces, &inner.pieces);
            if !is_same
                && inner.wish.is_none()
                && !(self.pieces.is_empty() && inner.pieces.is_empty())
            {
                self.pieces = inner.pieces.clone();
                return Next::Stop;
            }
            let is_busy = matches!(inner.state.phase, Phase::Preparing | Phase::Speaking);
            if is_busy && !inner.is_paused && !self.pieces.is_empty() {
                return Next::On;
            }
            let Some(since) = since else {
                // What was written is not to be heard during a pause, but after it.
                if let Some(output) = &mut self.output {
                    output.stop();
                }
                since = Some(Instant::now());
                continue;
            };
            let Some(rest) = KEPT.checked_sub(Instant::elapsed(&since)) else {
                // A pause can be long. The next player begins with the same sentence.
                if inner.state.phase == Phase::Paused && inner.wish.is_none() {
                    inner.wish = Some(self.current()).filter(|index| *index < self.pieces.len());
                }
                inner.has_player = false;
                return Next::Over;
            };
            inner = (self.shared.news.wait_timeout(inner, rest))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }

    fn clear(&mut self) {
        self.number += 1;
        if let Some(connection) = &self.connection {
            connection.speaker.send(Job::Skip(self.number));
        }
        self.parts.clear();
        self.ready.clear();
        self.marks.clear();
        self.stretch.clear();
        if let Some(output) = &mut self.output {
            output.stop();
            output.clear();
        }
    }

    fn go(&mut self, index: usize) {
        self.clear();
        self.next = index;
        self.last_answer = Instant::now();
    }

    fn connect(&mut self) -> Result<&mut Connection, String> {
        if self.connection.is_none() {
            let speaker = process::start().map_err(|error| error.to_string())?;
            let model = self.shared.files.model().map_err(|error| error.to_string())?;
            let (sender, receiver) = ipc::channel().map_err(|error| error.to_string())?;
            speaker.send(Job::Load(model, sender));
            let (pass_on, answers) = mpsc::channel();
            thread::Builder::new()
                .name("VoiceAnswers".into())
                .spawn(move || {
                    while let Ok(answer) = receiver.recv() {
                        if pass_on.send(answer).is_err() {
                            return;
                        }
                    }
                })
                .map_err(|error| error.to_string())?;
            self.last_answer = Instant::now();
            self.connection = Some(Connection { speaker, answers, voices: Vec::new() });
        }
        self.connection.as_mut().ok_or_else(|| NO_VOICE.to_owned())
    }

    /// Does what there is to do now, and waits a moment.
    fn step(&mut self) -> Result<(), String> {
        self.ask()?;
        self.receive()?;
        self.play();
        self.show();
        Ok(())
    }

    fn ask(&mut self) -> Result<(), String> {
        while self.parts.len() < AHEAD && self.next < self.pieces.len() {
            let chosen = self.shared.lock().state.voice;
            let voice = voices().iter().find(|voice| voice.id == chosen).unwrap_or(&voices()[0]);
            let file = match &self.connection {
                Some(connection) if connection.voices.contains(&voice.id) => None,
                _ => Some(self.shared.files.voice(voice).map_err(|error| error.to_string())?),
            };
            let (index, number) = (self.next, self.number);
            let text = self.pieces[index].text.clone();
            let connection = self.connect()?;
            if let Some(file) = file {
                connection.speaker.send(Job::Voice(voice.id.into(), file));
                connection.voices.push(voice.id);
            }
            let job = Job::Speak { number, voice: voice.id.into(), text };
            if !connection.speaker.send(job) {
                return Err(NO_VOICE.into());
            }
            self.number += 1;
            self.next += 1;
            let samples = VecDeque::new();
            self.parts.push_back(Part {
                number,
                index,
                samples,
                received: 0,
                is_done: false,
                has_begun: false,
            });
        }
        Ok(())
    }

    /// Takes the answers that are there. This is also where the player waits.
    fn receive(&mut self) -> Result<(), String> {
        if self.parts.iter().all(|part| part.is_done) {
            self.last_answer = Instant::now();
        }
        let Some(connection) = &self.connection else {
            thread::sleep(STEP);
            return Ok(());
        };
        let until = Instant::now() + STEP;
        loop {
            match connection.answers.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Answer::Failed(error)) => return Err(error),
                Ok(Answer::Sound { number, samples }) => {
                    self.last_answer = Instant::now();
                    self.has_failed = false;
                    if let Some(part) = self.parts.iter_mut().find(|part| part.number == number) {
                        part.received = part.received.saturating_add(samples.len());
                        if part.received > LONGEST_SENTENCE {
                            return Err(NO_VOICE.into());
                        }
                        let is_first = part.samples.is_empty() && !part.has_begun;
                        // Nothing but numbers between -1 and 1 belongs into a loudspeaker.
                        part.samples.extend(samples.iter().map(
                            |sample| match sample.is_finite() {
                                true => sample.clamp(-1.0, 1.0),
                                false => 0.0,
                            },
                        ));
                        // The first sound should not wait.
                        if is_first {
                            return Ok(());
                        }
                    }
                }
                Ok(Answer::Done { number }) => {
                    self.last_answer = Instant::now();
                    if let Some(part) = self.parts.iter_mut().find(|part| part.number == number) {
                        part.is_done = true;
                        let paragraph = |index: usize| {
                            self.pieces.get(index).map(|piece| piece.place.paragraph)
                        };
                        if paragraph(part.index) != paragraph(part.index + 1) {
                            let pause = PARAGRAPH_PAUSE.as_secs_f64() * f64::from(RATE);
                            part.samples.extend(std::iter::repeat_n(0.0, pause as usize));
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) if self.last_answer.elapsed() > LONGEST_SILENCE => {
                    return Err("the process does not answer".into());
                }
                Err(RecvTimeoutError::Timeout) => return Ok(()),
                Err(RecvTimeoutError::Disconnected) => return Err("the process has ended".into()),
            }
        }
    }

    fn play(&mut self) {
        let speed = f64::from(self.shared.lock().state.speed);
        if self.parts.iter().all(|part| part.samples.is_empty()) && self.ready.is_empty() {
            self.parts.retain(|part| !part.is_done);
            // After a pause the rest is still there.
            if let Some(output) = &mut self.output {
                output.start();
            }
            return;
        }
        let output = self.output.get_or_insert_with(|| open_output(RATE, None));
        let Ok(room) = output.room() else {
            // Such as headphones that were unplugged. The next step finds what is there now.
            self.output = None;
            return;
        };
        while self.ready.len() < room {
            let Some(part) = self.parts.front_mut() else {
                break;
            };
            if part.samples.is_empty() {
                if !part.is_done {
                    break;
                }
                self.parts.pop_front();
                continue;
            }
            if !std::mem::replace(&mut part.has_begun, true) {
                self.marks.push_back((self.written + self.ready.len() as u64, part.index));
            }
            let count = part.samples.len().min(RATE as usize / 20);
            let frames: Vec<_> = part.samples.drain(..count).map(|sample| [sample; 2]).collect();
            self.stretch.push(&frames, speed, &mut self.ready);
        }
        let frames: Vec<_> = self.ready.drain(..room.min(self.ready.len())).collect();
        if !frames.is_empty() && output.write(&frames).is_err() {
            self.output = None;
            return;
        }
        if !frames.is_empty() {
            self.written += frames.len() as u64;
            self.last_write = Instant::now();
        }
        output.start();
    }

    /// Says which sentence is heard.
    fn show(&mut self) {
        let delay = self.output.as_mut().map_or(Duration::ZERO, |output| output.delay());
        let waiting = (delay.as_secs_f64() * f64::from(RATE)) as u64;
        let heard = self.written.saturating_sub(waiting);
        while self.marks.get(1).is_some_and(|(begin, _)| *begin <= heard) {
            self.marks.pop_front();
        }
        let current =
            self.marks.front().filter(|(begin, _)| *begin <= heard && self.written > *begin);
        let place = current.map(|(_, index)| self.pieces[*index].place.clone());
        let is_finished = self.next >= self.pieces.len()
            && self.parts.is_empty()
            && self.ready.is_empty()
            // Some devices never say that they are done.
            && (delay < STEP || self.last_write.elapsed() > LONGEST_END);
        let inner = self.shared.lock();
        // Whatever the user wants now comes first.
        let is_old = inner.wish.is_some()
            || inner.is_paused
            || !Arc::ptr_eq(&inner.pieces, &self.pieces)
            || !matches!(inner.state.phase, Phase::Preparing | Phase::Speaking);
        let is_same =
            place.is_none() || (inner.state.phase == Phase::Speaking && inner.state.place == place);
        drop(inner);
        if is_old || (is_same && !is_finished) {
            return;
        }
        self.shared.change(|inner| {
            if inner.wish.is_some() || inner.is_paused || !Arc::ptr_eq(&inner.pieces, &self.pieces)
            {
                return;
            }
            if is_finished {
                inner.state.place = None;
                inner.state.phase = Phase::Finished;
            } else {
                inner.state.place = place;
                inner.state.phase = Phase::Speaking;
            }
        });
    }
}
