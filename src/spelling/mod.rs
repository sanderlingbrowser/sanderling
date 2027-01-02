//! Checks the spelling of what the user writes in pages, on this computer: no word goes anywhere.
//!
//! Pages run in processes of their own and ask the browser about words, see `spelling.rs` in
//! engine/servo-script. A thread here has the dictionary, which is read when somebody writes for the
//! first time and let go when nobody has for a while.

mod dictionary;

use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use parking_lot::Mutex;
use servo::GenericCallback;
use servo::spelling::SpellingAnswer;

pub use dictionary::Language;
use dictionary::{Dictionary, is_own};

/// The user's own words.
const FILE: &str = "dictionary.json";
const LONGEST_OWN_WORD: usize = 60;
/// How long the dictionary stays in memory without a question.
const REST_AFTER: Duration = Duration::from_secs(5 * 60);
/// A menu does not wait longer for suggestions.
const PATIENCE: Duration = Duration::from_millis(150);
/// How many words keep their suggestions.
const MOST_KEPT: usize = 32;

static STATE: Mutex<State> = Mutex::new(State {
    language: None,
    own: BTreeSet::new(),
    file: None,
    thread: None,
});

struct State {
    /// None if nothing is checked.
    language: Option<Language>,
    own: BTreeSet<String>,
    /// None if nothing is to be kept, as in private windows.
    file: Option<PathBuf>,
    thread: Option<Sender<Job>>,
}

enum Job {
    Check(Vec<String>, GenericCallback<SpellingAnswer>),
    Suggest(String, Sender<Vec<String>>),
    /// The language has changed.
    Forget,
}

/// Call this before the first page opens. `folder` is that of the browser.
pub fn start(folder: Option<PathBuf>, keeps: bool, language: Option<Language>) {
    let file = folder.map(|folder| folder.join(FILE));
    let own = file.as_deref().and_then(sanderling_vault::read_json);
    let mut state = STATE.lock();
    state.language = language;
    state.own = own.unwrap_or_default();
    state.file = file.filter(|_| keeps);
}

/// Tell the engine afterwards, with `Servo::spelling_changed`.
pub fn set_language(language: Option<Language>) {
    let mut state = STATE.lock();
    state.language = language;
    if let Some(thread) = &state.thread {
        let _ = thread.send(Job::Forget);
    }
}

pub fn own_words() -> Vec<String> {
    STATE.lock().own.iter().cloned().collect()
}

/// Adds a word to the user's own. Tell the engine afterwards. False if this is no word.
pub fn add(word: &str) -> bool {
    let word = word.trim().replace('’', "'");
    let is_word = !word.is_empty()
        && word.len() <= LONGEST_OWN_WORD
        && word.chars().any(char::is_alphabetic)
        && !word.contains(char::is_whitespace);
    if is_word {
        change_own(|own| own.insert(word));
    }
    is_word
}

pub fn remove(word: &str) {
    change_own(|own| own.remove(word));
}

fn change_own(change: impl FnOnce(&mut BTreeSet<String>) -> bool) {
    let mut state = STATE.lock();
    if change(&mut state.own)
        && let Some(file) = &state.file
    {
        sanderling_vault::write_json(file, &state.own);
    }
}

/// Answers a page, from another thread.
pub fn check(words: Vec<String>, answer: GenericCallback<SpellingAnswer>) {
    if STATE.lock().language.is_none() {
        let _ = answer.send(SpellingAnswer::Off);
        return;
    }
    send(Job::Check(words, answer));
}

/// What may have been meant by a misspelled word.
pub fn suggest(word: &str) -> Vec<String> {
    let (sender, receiver) = mpsc::channel();
    send(Job::Suggest(word.replace('’', "'"), sender));
    receiver.recv_timeout(PATIENCE).unwrap_or_default()
}

fn send(job: Job) {
    let mut state = STATE.lock();
    // If the thread has panicked, another one takes its place.
    let job = match &state.thread {
        Some(thread) => match thread.send(job) {
            Ok(()) => return,
            Err(mpsc::SendError(job)) => job,
        },
        None => job,
    };
    let (sender, receiver) = mpsc::channel();
    let run = move || Speller::default().run(&receiver);
    match thread::Builder::new().name("Spelling".into()).spawn(run) {
        Ok(_) => {
            let _ = sender.send(job);
            state.thread = Some(sender);
        }
        Err(error) => eprintln!("sanderling: could not check the spelling: {error}"),
    }
}

#[derive(Default)]
struct Speller {
    dictionary: Option<Dictionary>,
    /// The newest last.
    suggestions: VecDeque<(String, Vec<String>)>,
}

impl Speller {
    fn run(mut self, jobs: &Receiver<Job>) {
        // What the user may click on next.
        let mut expected: Vec<String> = Vec::new();
        loop {
            let patience = if expected.is_empty() {
                REST_AFTER
            } else {
                Duration::ZERO
            };
            match jobs.recv_timeout(patience) {
                Ok(Job::Check(words, answer)) => {
                    let wrong = self.misspelled(&words);
                    let found = words.iter().zip(&wrong).filter(|(_, is_wrong)| **is_wrong);
                    // More than one or two come from a text that was there before.
                    expected = found.map(|(word, _)| word.clone()).take(3).collect();
                    if expected.len() > 2 {
                        expected.clear();
                    }
                    let _ = answer.send(SpellingAnswer::Misspelled(wrong));
                }
                Ok(Job::Suggest(word, answer)) => {
                    let _ = answer.send(self.suggest(&word));
                }
                Ok(Job::Forget) => {
                    self = Self::default();
                    expected.clear();
                }
                Err(RecvTimeoutError::Timeout) => match expected.pop() {
                    Some(word) => {
                        self.suggest(&word);
                    }
                    None => self = Self::default(),
                },
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn dictionary(&mut self) -> Option<&Dictionary> {
        if self.dictionary.is_none() {
            let language = STATE.lock().language?;
            match Dictionary::new(language) {
                Ok(dictionary) => self.dictionary = Some(dictionary),
                Err(error) => eprintln!("sanderling: could not read the dictionary: {error}"),
            }
        }
        self.dictionary.as_ref()
    }

    fn misspelled(&mut self, words: &[String]) -> Vec<bool> {
        let own = STATE.lock().own.clone();
        let Some(dictionary) = self.dictionary() else {
            return vec![false; words.len()];
        };
        let is_wrong = |word: &String| !dictionary.has(word) && !is_own(&own, word);
        words.iter().map(is_wrong).collect()
    }

    fn suggest(&mut self, word: &str) -> Vec<String> {
        if let Some((_, found)) = self.suggestions.iter().find(|(other, _)| other == word) {
            return found.clone();
        }
        let found = match self.dictionary() {
            Some(dictionary) => dictionary.suggest(word),
            None => Vec::new(),
        };
        if self.suggestions.len() >= MOST_KEPT {
            self.suggestions.pop_front();
        }
        self.suggestions.push_back((word.to_owned(), found.clone()));
        found
    }
}
