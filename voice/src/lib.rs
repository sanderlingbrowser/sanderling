//! Reads text aloud with a voice that runs on this computer. Nothing that is read leaves it; the
//! only thing that comes from the network is the voice itself, once, when the user has agreed.
//!
//! The voice is Phonon 31M by Gradium (Apache 2.0). A process of its own turns text into sound, see
//! `speaker.rs`, and this one plays it, see `player.rs`.

mod files;
mod player;
mod process;
mod sentences;
mod speaker;
mod tokenizer;

use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

pub use process::{PROCESS, run};

use files::Files;

/// Fetches an address, which has at most so many bytes, and says how many have come. It ends
/// when that returns false. None if it cannot be had.
pub type Fetch = Box<dyn Fn(&str, usize, &dyn Fn(usize) -> bool) -> Option<Vec<u8>> + Send + Sync>;

/// Is called on other threads, and should only wake the one that uses [`Voice::state`].
pub type Changed = Box<dyn Fn() + Send + Sync>;

/// A voice that the user can choose.
#[derive(Debug, PartialEq)]
pub struct VoiceInfo {
    /// For [`Voice::set_voice`] and for settings.
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    file: &'static str,
    sha256: &'static str,
}

/// The first one is used if the user has not chosen any.
pub fn voices() -> &'static [VoiceInfo] {
    &[
        VoiceInfo {
            id: "juniper",
            name: "Juniper",
            about: "American, cheerful",
            file: "NIWIOv5vTi5eRMj8.safetensors",
            sha256: "444378eb06b7c492b86e8fc7d13e4db1a3c0cf3e68891a960bf6f0a41a13ef35",
        },
        VoiceInfo {
            id: "harper",
            name: "Harper",
            about: "American, confident",
            file: "4SZHfMpw-p46Ywgs.safetensors",
            sha256: "6b3da6e2d796a20c51af892c482bd6509fb88267a221aff83c870843dee2a123",
        },
        VoiceInfo {
            id: "miles",
            name: "Miles",
            about: "American, resonant",
            file: "d9XCyhjo4JhkHF1d.safetensors",
            sha256: "eab20e4f159b48cfbc01b1885804e24f681f80e7a64f909182763a4e3361bee8",
        },
        VoiceInfo {
            id: "maeve",
            name: "Maeve",
            about: "British, lively",
            file: "6PWnV0Nq4wu7RVBT.safetensors",
            sha256: "56494ee67d533ad227ff0dfd0b1c13ff5aa91f1ad6e596e66c2986ba3005e844",
        },
        VoiceInfo {
            id: "hugh",
            name: "Hugh",
            about: "British, soft",
            file: "YyKcxPG7iIgS3jsK.safetensors",
            sha256: "3169d74b47a54d1eb15e4c243f56393abe9fe90c7e1c308ecf96ee67618b152a",
        },
    ]
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// Nothing is being read.
    Idle,
    /// There is something to read, but no voice. It begins after [`Voice::download`].
    NeedsDownload {
        bytes: u64,
    },
    Downloading {
        done: u64,
        total: u64,
    },
    /// It will speak in a moment.
    Preparing,
    Speaking,
    Paused,
    /// Everything has been read.
    Finished,
    /// For the user.
    Failed(String),
}

/// A sentence.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    /// Of those given to [`Voice::read`].
    pub paragraph: usize,
    /// Byte positions in the paragraph.
    pub sentence: Range<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub phase: Phase,
    /// What is heard right now.
    pub place: Option<Place>,
    pub speed: f32,
    /// The id of the voice.
    pub voice: &'static str,
}

/// What is read.
#[derive(Clone)]
struct Piece {
    place: Place,
    text: String,
}

struct Inner {
    state: State,
    pieces: Arc<Vec<Piece>>,
    /// Where to go, which is the index of a piece. The player takes it.
    wish: Option<usize>,
    is_paused: bool,
    has_player: bool,
    /// The number of the download that somebody waits for.
    download: Option<u64>,
    downloads: u64,
    /// The user of this is gone.
    is_over: bool,
}

struct Shared {
    inner: Mutex<Inner>,
    /// For the player.
    news: Condvar,
    changed: Changed,
    fetch: Fetch,
    files: Files,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes something, and tells everybody if there is a difference.
    fn change(&self, change: impl FnOnce(&mut Inner)) {
        let mut inner = self.lock();
        let before = inner.state.clone();
        change(&mut inner);
        let is_other = inner.state != before;
        drop(inner);
        self.news.notify_all();
        if is_other {
            (self.changed)();
        }
    }
}

/// Reads one thing at a time. Dropping it ends that.
pub struct Voice {
    shared: Arc<Shared>,
}

impl Voice {
    /// The voice is kept in `folder`. Nothing happens before [`Self::read`].
    pub fn new(folder: PathBuf, fetch: Fetch, changed: Changed) -> Self {
        let state = State { phase: Phase::Idle, place: None, speed: 1.0, voice: voices()[0].id };
        let inner = Inner {
            state,
            pieces: Arc::default(),
            wish: None,
            is_paused: false,
            has_player: false,
            download: None,
            downloads: 0,
            is_over: false,
        };
        let shared = Shared {
            inner: Mutex::new(inner),
            news: Condvar::new(),
            changed,
            fetch,
            files: Files::new(&folder),
        };
        Self { shared: Arc::new(shared) }
    }

    pub fn state(&self) -> State {
        self.shared.lock().state.clone()
    }

    pub fn installed(&self) -> bool {
        self.shared.files.are_there()
    }

    /// Reads these paragraphs from the one with this index on, in place of what is being read.
    /// Without a voice it waits for [`Self::download`].
    pub fn read(&self, paragraphs: Vec<String>, from: usize) {
        let pieces: Vec<Piece> = (paragraphs.iter().enumerate())
            .flat_map(|(paragraph, text)| {
                sentences::split(text).into_iter().map(move |sentence| Piece {
                    text: text[sentence.clone()].to_owned(),
                    place: Place { paragraph, sentence },
                })
            })
            .collect();
        let is_there = self.installed();
        self.shared.change(|inner| {
            inner.pieces = Arc::new(pieces);
            inner.is_paused = false;
            inner.go(from);
            if !is_there && inner.wish.is_some() {
                inner.state.phase = match inner.download.is_some() {
                    true => Phase::Downloading { done: 0, total: files::size() },
                    false => Phase::NeedsDownload { bytes: files::size() },
                };
            }
        });
        if is_there {
            self.start_player();
        }
    }

    /// Fetches the voice, and then reads what waits for it. Call this only when the user has agreed.
    pub fn download(&self) {
        let mut new = None;
        self.shared.change(|inner| {
            if inner.download.is_none() {
                inner.downloads += 1;
                inner.download = Some(inner.downloads);
                new = inner.download;
            }
            inner.state.phase = Phase::Downloading { done: 0, total: files::size() };
        });
        if new.is_none() {
            return;
        }
        let shared = self.shared.clone();
        let thread = thread::Builder::new().name("VoiceDownload".into()).spawn(move || {
            let total = files::size();
            let result = shared.files.fetch(&shared.fetch, &|done| {
                // A hundred steps are enough for anybody who watches.
                let done = done * 100 / total * total / 100;
                let mut is_wanted = false;
                shared.change(|inner| {
                    is_wanted = inner.download == new && !inner.is_over;
                    if is_wanted
                        && let Phase::Downloading { done: shown, .. } = &mut inner.state.phase
                    {
                        *shown = done;
                    }
                });
                is_wanted
            });
            let mut has_wish = false;
            shared.change(|inner| {
                // It was stopped meanwhile.
                if inner.download != new || inner.is_over {
                    return;
                }
                inner.download = None;
                has_wish = result.is_ok() && inner.wish.is_some();
                if matches!(inner.state.phase, Phase::Downloading { .. }) {
                    inner.state.phase = match result {
                        Ok(()) if inner.wish.is_none() => Phase::Idle,
                        Ok(()) if inner.is_paused => Phase::Paused,
                        Ok(()) => Phase::Preparing,
                        Err(error) => Phase::Failed(error),
                    };
                }
            });
            if has_wish {
                player::start(&shared);
            }
        });
        if thread.is_err() {
            self.shared.change(|inner| {
                inner.download = None;
                inner.state.phase = Phase::Failed("The download could not start.".into());
            });
        }
    }

    pub fn pause(&self) {
        self.shared.change(|inner| {
            if matches!(inner.state.phase, Phase::Preparing | Phase::Speaking) {
                inner.is_paused = true;
                inner.state.phase = Phase::Paused;
            }
        });
    }

    pub fn resume(&self) {
        let mut can_start = false;
        self.shared.change(|inner| {
            if inner.state.phase == Phase::Paused {
                inner.is_paused = false;
                inner.state.phase = Phase::Preparing;
                can_start = true;
            }
        });
        if can_start {
            self.start_player();
        }
    }

    /// Ends it, and a download too. There is nothing to resume then.
    pub fn stop(&self) {
        self.shared.change(|inner| {
            inner.download = None;
            inner.pieces = Arc::default();
            inner.wish = None;
            inner.is_paused = false;
            inner.state.place = None;
            inner.state.phase = Phase::Idle;
        });
    }

    /// Goes on with this paragraph, also after the end. A pause stays one.
    pub fn go_to(&self, paragraph: usize) {
        let mut can_start = false;
        self.shared.change(|inner| {
            let waits_for_voice = matches!(
                inner.state.phase,
                Phase::NeedsDownload { .. } | Phase::Downloading { .. }
            );
            let phase = inner.state.phase.clone();
            inner.go(paragraph);
            if waits_for_voice {
                inner.state.phase = phase;
            } else {
                can_start = inner.wish.is_some();
            }
        });
        if can_start {
            self.start_player();
        }
    }

    /// From half as fast to twice as fast. It sounds as high as before.
    pub fn set_speed(&self, speed: f32) {
        if speed.is_finite() {
            self.shared.change(|inner| inner.state.speed = speed.clamp(0.5, 2.0));
        }
    }

    /// Takes the id of one of [`voices`], and is used from the next sentence on.
    pub fn set_voice(&self, id: &str) {
        if let Some(voice) = voices().iter().find(|voice| voice.id == id) {
            self.shared.change(|inner| inner.state.voice = voice.id);
        }
    }

    fn start_player(&self) {
        player::start(&self.shared);
    }
}

impl Inner {
    fn go(&mut self, paragraph: usize) {
        self.wish = self.pieces.iter().position(|piece| piece.place.paragraph >= paragraph);
        self.state.place = self.wish.map(|index| self.pieces[index].place.clone());
        self.state.phase = match self.wish {
            None => Phase::Finished,
            Some(_) if self.is_paused => Phase::Paused,
            Some(_) => Phase::Preparing,
        };
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.shared.change(|inner| {
            inner.is_over = true;
            inner.wish = None;
        });
    }
}
