//! Models that are being made from the words that somebody has selected, and those that are done.
//!
//! Each has an address that nobody can guess, for the one tab that it was made for, and is gone with
//! that tab. Who makes it, a large model with the person's own key or a small one on this computer,
//! gets a [`Report`] and tells how it goes.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;

use serde_json::{Value, json};
use servo::WebViewId;
use url::Url;

use super::HOST;
use crate::settings_page::SCHEME;

/// Before the number of a model, in the address of its page.
pub const PATH: &str = "made/";
/// Longer than this is a sentence, and no thing.
const LONGEST: usize = 60;
const MOST_WORDS: usize = 6;
const BROKEN: &str = "This model could not be built. Please try again.";

type Id = [u8; 16];

/// Who makes the model. The page says it, and what it can be used for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Maker {
    /// A large online model, which describes the parts.
    Large,
    #[allow(dead_code, reason = "the figures made on this computer come next")]
    /// A small model on this computer, which only knows how things look.
    Local,
}

/// What a maker hands over.
pub enum Made {
    /// A description with parts, as text from the model. It is checked here.
    Description(String),
    #[allow(dead_code, reason = "the figures made on this computer come next")]
    /// A figure in one piece: places, colors and triangles.
    Figure(Vec<[f32; 3]>, Vec<[f32; 3]>, Vec<[u32; 3]>),
}

enum State {
    /// How much is done, from 0 to 1, if the maker knows.
    Making(Option<f32>),
    Ready(Arc<[u8]>),
    Failed(String),
}

struct Entry {
    words: String,
    maker: Maker,
    /// None until it is open.
    tab: Option<WebViewId>,
    state: State,
    /// Ends the work when it is dropped. It stays until the tab is gone, as a maker can tell of its
    /// end while it holds on to what dropping this needs.
    _work: Option<Box<dyn Send>>,
}

/// Whether there is something that can make them.
static IS_OFFERED: AtomicBool = AtomicBool::new(false);
static ALL: LazyLock<Mutex<HashMap<Id, Entry>>> = LazyLock::new(Mutex::default);

fn all() -> MutexGuard<'static, HashMap<Id, Entry>> {
    ALL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Says before a menu opens whether models can be made.
pub fn offer(is_possible: bool) {
    IS_OFFERED.store(is_possible, Ordering::Relaxed);
}

/// The words that a model can be made of, if anything here can make it.
pub fn wish(selection: &str) -> Option<String> {
    IS_OFFERED.load(Ordering::Relaxed).then(|| thing(selection))?
}

/// The words as the name of a thing, if they can be one.
fn thing(selection: &str) -> Option<String> {
    let words: Vec<_> = selection.split_whitespace().collect();
    let words = (!words.is_empty() && words.len() <= MOST_WORDS).then(|| words.join(" "))?;
    let is_mark = |letter: char| letter.is_ascii_punctuation() || "“”‘’…–—".contains(letter);
    let words = words.trim_matches(is_mark);
    let has_letters = words.chars().filter(|letter| letter.is_alphabetic()).count() > 1;
    let is_plain = !words.contains(['/', '@', '\\', '<', '>', '{', '}', '=']);
    (has_letters && is_plain && words.chars().count() <= LONGEST).then(|| words.to_owned())
}

/// Starts making a model and returns the address of its page. What `start` returns ends the work
/// when it is dropped. Not for private windows, which keep nothing.
pub fn begin(
    words: String,
    maker: Maker,
    start: impl FnOnce(Report) -> Result<Box<dyn Send>, String>,
) -> Option<Url> {
    if crate::private::is_private() {
        return None;
    }
    let mut id = Id::default();
    getrandom::fill(&mut id).ok()?;
    let entry = Entry {
        words,
        maker,
        tab: None,
        state: State::Making(None),
        _work: None,
    };
    all().insert(id, entry);
    match start(Report(id)) {
        Ok(work) => {
            if let Some(entry) = all().get_mut(&id) {
                entry._work = Some(work);
            }
        }
        Err(why) => Report(id).failed(why),
    }
    let name: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
    Some(Url::parse(&format!("{SCHEME}://{HOST}/{PATH}{name}")).expect("has a simple name"))
}

fn id(name: &str) -> Option<Id> {
    let mut id = Id::default();
    if name.len() != 32 || !name.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    for (index, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&name[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(id)
}

fn id_of(url: &Url) -> Option<Id> {
    id(url.path().trim_start_matches('/').strip_prefix(PATH)?)
}

/// The tab that the page was opened in. Only this one can see the model.
pub fn belongs(url: &Url, tab: WebViewId) {
    let Some(id) = id_of(url) else {
        return;
    };
    if let Some(entry) = all().get_mut(&id) {
        entry.tab.get_or_insert(tab);
    }
}

/// Ends and forgets one whose page did not open.
pub fn cancel(url: &Url) {
    let gone = id_of(url).and_then(|id| all().remove(&id));
    // Not while holding the lock, as below.
    drop(gone);
}

/// Ends and forgets what was made for a tab that is closed.
pub fn forget(tab: WebViewId) {
    let gone: Vec<Entry> = (all().extract_if(|_, entry| entry.tab == Some(tab)))
        .map(|(_, entry)| entry)
        .collect();
    // Without holding the lock, as ending the work can report once more.
    drop(gone);
}

/// What the page is told about its model while it waits.
pub fn state(name: &str, tab: Option<WebViewId>) -> Option<Value> {
    let all = all();
    let entry = all.get(&id(name)?)?;
    if entry.tab.is_some() && entry.tab != tab {
        return None;
    }
    let (state, share, why) = match &entry.state {
        // Nothing is shown before it is clear whose it is.
        _ if entry.tab.is_none() => ("making", None, None),
        State::Making(share) => ("making", *share, None),
        State::Ready(_) => ("ready", None, None),
        State::Failed(why) => ("failed", None, Some(why)),
    };
    let maker = match entry.maker {
        Maker::Large => "large",
        Maker::Local => "local",
    };
    Some(json!({
        "state": state, "share": share, "why": why, "words": entry.words, "maker": maker,
    }))
}

/// The finished model, for its own tab.
pub fn data(name: &str, tab: Option<WebViewId>) -> Option<Arc<[u8]>> {
    let all = all();
    let entry = all.get(&id(name)?)?;
    match &entry.state {
        State::Ready(bytes) if entry.tab.is_some() && entry.tab == tab => Some(bytes.clone()),
        _ => None,
    }
}

/// How a maker tells what it does. Nothing happens if the tab is gone.
pub struct Report(Id);

impl Report {
    pub fn progress(&self, share: f32) {
        if let Some(Entry {
            state: state @ State::Making(_),
            ..
        }) = all().get_mut(&self.0)
        {
            *state = State::Making(Some(share.clamp(0., 1.)));
        }
    }

    pub fn failed(self, why: String) {
        self.end(State::Failed(why));
    }

    /// Checks and builds it on a thread of its own, since others wrote it.
    pub fn done(self, made: Made) {
        let Some(words) = all().get(&self.0).map(|entry| entry.words.clone()) else {
            return;
        };
        let Self(id) = self;
        let build = move || {
            let built = catch_unwind(AssertUnwindSafe(|| match made {
                Made::Description(text) => sanderling_models::build(&text),
                Made::Figure(places, colors, triangles) => {
                    sanderling_models::figure(&words, &places, &colors, &triangles)
                }
            }));
            Self(id).end(match built {
                Ok(Ok(built)) => State::Ready(built.to_bytes().into()),
                Ok(Err(error)) => {
                    eprintln!("sanderling: a model was refused: {error}");
                    State::Failed(BROKEN.into())
                }
                Err(_) => State::Failed(BROKEN.into()),
            });
        };
        let builder = thread::Builder::new().name("model".into());
        if builder.spawn(build).is_err() {
            Self(id).end(State::Failed(BROKEN.into()));
        }
    }

    fn end(self, state: State) {
        if let Some(entry) = all().get_mut(&self.0) {
            entry.state = state;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Sender, channel};
    use std::time::Duration;

    use servo_base::id::{PainterId, PipelineNamespace, PipelineNamespaceId};

    use super::*;

    /// Tells when the work is ended.
    struct Work(Sender<()>);

    impl Drop for Work {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    fn tab() -> WebViewId {
        WebViewId::new(PainterId::next())
    }

    fn wait(name: &str, tab: WebViewId) -> Value {
        for _ in 0..500 {
            let state = state(name, Some(tab)).unwrap();
            if state["state"] != "making" {
                return state;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("it never ends");
    }

    #[test]
    fn only_things_have_models() {
        assert_eq!(thing(" a red\n fox, ").as_deref(), Some("a red fox"));
        assert_eq!(thing("“Löwe”").as_deref(), Some("Löwe"));
        for other in ["", "12", "…", "https://a.b/c", "a@b.com", "one two three four five six seven"] {
            assert_eq!(thing(other), None, "{other}");
        }
    }

    #[test]
    fn belongs_to_one_tab() {
        PipelineNamespace::install(PipelineNamespaceId(1));
        let (mine, other) = (tab(), tab());
        let (sender, ended) = channel();
        let mut report = None;
        let url = begin("fox".into(), Maker::Local, |given| {
            report = Some(given);
            Ok(Box::new(Work(sender)))
        })
        .unwrap();
        let report = report.unwrap();
        let name = url.path().strip_prefix("/made/").unwrap();
        belongs(&url, mine);
        belongs(&url, other);
        report.progress(0.5);
        assert_eq!(state(name, Some(mine)).unwrap()["share"], 0.5);
        assert!(data(name, Some(mine)).is_none());
        let places = vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]];
        report.done(Made::Figure(places, vec![[1.; 3]; 3], vec![[0, 1, 2]]));
        assert_eq!(wait(name, mine)["state"], "ready");
        assert!(data(name, Some(mine)).is_some());
        for stranger in [None, Some(other)] {
            assert!(state(name, stranger).is_none() && data(name, stranger).is_none());
        }
        forget(mine);
        ended.try_recv().unwrap();
        assert!(state(name, Some(mine)).is_none());
    }

    #[test]
    fn closing_the_tab_ends_the_work() {
        PipelineNamespace::install(PipelineNamespaceId(1));
        let mine = tab();
        let (sender, ended) = channel();
        let mut report = None;
        let url = begin("fox".into(), Maker::Large, |given| {
            report = Some(given);
            Ok(Box::new(Work(sender)))
        })
        .unwrap();
        belongs(&url, mine);
        assert!(ended.try_recv().is_err());
        forget(mine);
        ended.try_recv().unwrap();
        cancel(&url);
        // Too late, and no harm.
        report.unwrap().done(Made::Description("{}".into()));
    }

    #[test]
    fn says_what_went_wrong() {
        PipelineNamespace::install(PipelineNamespaceId(1));
        let mine = tab();
        let none = begin("fox".into(), Maker::Large, |_| Err("No key.".into())).unwrap();
        belongs(&none, mine);
        let name = none.path().strip_prefix("/made/").unwrap();
        assert_eq!(state(name, Some(mine)).unwrap()["why"], "No key.");
        let bad = begin("fox".into(), Maker::Large, |report| {
            report.done(Made::Description("fetch('https://a.b')".into()));
            Ok(Box::new(()))
        })
        .unwrap();
        belongs(&bad, mine);
        let name = bad.path().strip_prefix("/made/").unwrap();
        assert_eq!(wait(name, mine)["why"], BROKEN);
        forget(mine);
    }
}
