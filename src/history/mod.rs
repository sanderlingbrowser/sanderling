//! The pages that the user has been to, for finding them again from the address bar. They stay on
//! this computer, in `history.redb` in the data folder.
//!
//! What is needed for searching is in memory (`index.rs`), so that it takes less than a picture
//! on the screen does. The file is only read when the browser starts, and written on a thread of
//! its own (`store.rs`).

mod fold;
mod index;
mod store;

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use sanderling::extensions::{PastQuery, Visited};
use url::Url;

use fold::{fold_with_places, is_start};
pub use index::{Completion, Query, host, without_prefix};
use index::{Index, Page, hash, rank};
use store::{Answer, Choices, Loaded, Task};

/// How much a visit counts that began with a click on a link.
const LINK: f64 = 1.0;
/// How much it counts when the user has typed the address or chosen the page.
const TYPED: f64 = 4.0;
/// What a bookmark adds to the rank of its page.
const BOOKMARK: f32 = 1.0;
/// Bookmarks have no visits. They count as one visit that was this long ago, in milliseconds.
const BOOKMARK_AGE: i64 = 30 * 24 * 3600 * 1000;
/// What it adds when the user has typed exactly this before and then chosen the page. With only a
/// part of it typed it is less.
const CHOSEN: f32 = 10.0;
/// Longer addresses hold data, and nobody looks for them.
const LONGEST_URL: usize = 4000;
const LONGEST_TYPED: usize = 100;

/// A page to offer while the user types.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub url: String,
    pub title: String,
    pub is_bookmark: bool,
}

/// What an import has done, or an icon that has been found.
pub enum News {
    Imported(Result<usize, String>),
    Icons(Vec<(String, Option<String>)>),
}

pub struct History {
    index: Index,
    choices: Choices,
    bookmarks: Index,
    /// None once the browser closes.
    tasks: Option<Sender<Task>>,
    answers: Receiver<Answer>,
    thread: Option<JoinHandle<()>>,
    /// Counts the times that everything is read. What has changed since the last of them began is
    /// done again when it is there.
    number: u64,
    changes: Vec<(u64, Change)>,
    /// Another number each time the pages have changed.
    pub revision: u64,
}

#[derive(Clone)]
enum Change {
    Visit(std::rc::Rc<Page>),
    Describe(String, String, String),
    Choose(String, u64, i64),
    Forget(String),
    ClearAll,
}

impl History {
    /// Starts reading the file. `wake` is called when there is something for `news`.
    pub fn open(path: PathBuf, wake: impl Fn() + Send + 'static) -> Self {
        let (tasks, todo) = channel();
        let (done, answers) = channel();
        let thread = std::thread::Builder::new()
            .name("History".into())
            .spawn(move || store::run(path, todo, done, wake));
        Self {
            index: Index::default(),
            choices: Choices::default(),
            bookmarks: Index::default(),
            tasks: Some(tasks),
            answers,
            thread: thread.ok(),
            number: 0,
            changes: Vec::new(),
            revision: 0,
        }
    }

    fn ask(&self, task: Task) {
        if let Some(tasks) = &self.tasks {
            // This fails when the file could not be opened, which has been reported.
            let _ = tasks.send(task);
        }
    }

    fn change(&mut self, change: Change) {
        self.apply(&change);
        self.changes.push((self.number, change));
    }

    fn apply(&mut self, change: &Change) {
        self.revision += 1;
        match change {
            Change::Visit(page) => self.index.visit(page),
            Change::Describe(url, title, about) => self.index.describe(url, title, about),
            Change::Choose(typed, url, time) => self.choices.add(typed, *url, rank(*time, 1.0)),
            Change::Forget(url) => self.index.remove(url),
            Change::ClearAll => {
                self.index = Index::default();
                self.choices = Choices::default();
            }
        }
    }

    /// Takes in what the thread has done. Call this when it has woken the browser.
    pub fn news(&mut self) -> Vec<News> {
        let mut news = Vec::new();
        while let Ok(answer) = self.answers.try_recv() {
            match answer {
                Answer::Loaded(loaded) => self.loaded(*loaded),
                Answer::Imported(result) => news.push(News::Imported(result)),
                Answer::Icons(icons) => news.push(News::Icons(icons)),
            }
        }
        news
    }

    fn loaded(&mut self, loaded: Loaded) {
        self.revision += 1;
        self.index = loaded.index;
        self.choices = loaded.choices;
        self.changes.retain(|(number, _)| *number >= loaded.number);
        let mut changes = std::mem::take(&mut self.changes);
        for (_, change) in &changes {
            self.apply(change);
        }
        // Another read may be on its way that began before the newer ones.
        changes.retain(|(number, _)| *number > loaded.number);
        self.changes = changes;
    }

    // Changing

    /// Notes that the user has come to a page.
    pub fn visit(&mut self, url: &Url, title: &str, about: &str, is_typed: bool) {
        let Some(url) = keepable(url) else { return };
        let (time, weight) = (now(), if is_typed { TYPED } else { LINK });
        let page = || Page {
            url: url.clone(),
            title: title.to_owned(),
            about: about.to_owned(),
            rank: rank(time, weight),
            is_chosen: is_typed,
        };
        self.ask(Task::Visit {
            page: page(),
            time,
            weight,
        });
        self.change(Change::Visit(page().into()));
    }

    /// Notes a new title or description of a page. Empty ones change nothing.
    pub fn describe(&mut self, url: &Url, title: &str, about: &str) {
        let Some(url) = keepable(url).filter(|url| self.index.find(url).is_some()) else {
            return;
        };
        self.ask(Task::Describe {
            url: url.clone(),
            title: title.to_owned(),
            about: about.to_owned(),
        });
        self.change(Change::Describe(url, title.to_owned(), about.to_owned()));
    }

    /// Notes what the user had typed when choosing a page, which then comes first the next time.
    pub fn choose(&mut self, typed: &str, url: &str) {
        let query = Query::new(typed);
        let typed = query.text();
        if typed.is_empty() || typed.len() > LONGEST_TYPED {
            return;
        }
        let time = now();
        self.ask(Task::Choose {
            typed: typed.to_owned(),
            url: url.to_owned(),
            time,
        });
        self.change(Change::Choose(typed.to_owned(), hash(url), time));
    }

    pub fn forget(&mut self, url: &str) {
        self.ask(Task::Forget(url.to_owned()));
        self.change(Change::Forget(url.to_owned()));
    }

    /// Deletes what was visited in the last while, or everything.
    pub fn clear(&mut self, last: Option<std::time::Duration>) {
        let Some(last) = last else {
            self.ask(Task::Clear(None));
            return self.change(Change::ClearAll);
        };
        let since = now() - last.as_millis() as i64;
        self.ask(Task::Clear(Some(since)));
        self.reload();
    }

    /// Deletes what was visited between two times, in milliseconds since 1970.
    pub fn forget_between(&mut self, from: i64, to: i64) {
        self.ask(Task::ClearBetween(from, to));
        self.reload();
    }

    /// Finds pages by their times, for extensions. The thread wakes the browser with the answer.
    pub fn find(&self, query: PastQuery, answer: Sender<Vec<Visited>>) {
        self.ask(Task::Find(query, answer));
    }

    pub fn find_visits(&self, url: &str, answer: Sender<Vec<i64>>) {
        self.ask(Task::FindVisits(url.to_owned(), answer));
    }

    /// Reads everything again, also if only this window has changed it.
    fn reload(&mut self) {
        self.number += 1;
        self.ask(Task::Reload(self.number));
    }

    /// Reads what another window of the browser has added.
    pub fn refresh(&mut self) {
        self.number += 1;
        self.ask(Task::Refresh(self.number));
    }

    /// Adds the history of another browser's profile, given its folder.
    pub fn import(&mut self, folder: &Path) {
        self.number += 1;
        self.ask(Task::Import(folder.to_owned(), self.number));
    }

    pub fn keep_icon(&self, host: String, icon: String) {
        self.ask(Task::KeepIcon { host, icon });
    }

    pub fn find_icons(&self, hosts: Vec<String>) {
        self.ask(Task::FindIcons(hosts));
    }

    /// Takes the bookmarks as address, title and the folders that they are in.
    pub fn set_bookmarks(&mut self, bookmarks: impl Iterator<Item = (String, String, String)>) {
        let rank = rank(now() - BOOKMARK_AGE, LINK);
        let pages = bookmarks.filter(|(url, _, _)| !url.starts_with("javascript:"));
        let pages = pages.map(|(url, title, folder)| Page {
            url,
            title,
            about: folder,
            rank,
            is_chosen: true,
        });
        self.bookmarks = Index::new(pages.collect());
        self.revision += 1;
    }

    // Searching

    /// The pages that are used most, one of each site.
    pub fn favorites(&self, count: usize) -> Vec<Suggestion> {
        let mut sites = std::collections::HashSet::new();
        let mut pages = self.search("", 4 * count);
        pages.retain(|page| host(&page.url).is_some_and(|host| sites.insert(host.to_owned())));
        pages.truncate(count);
        pages
    }

    /// The best pages for what the user has typed.
    pub fn search(&self, typed: &str, count: usize) -> Vec<Suggestion> {
        let query = Query::new(typed);
        // Some go because they look like others.
        let more = 2 * count;
        let mut found: Vec<(f32, Suggestion)> = Vec::new();
        for hit in self.index.search(&query, more) {
            let url = self.index.url(hit.page);
            let is_bookmark = self.bookmarks.find(&url).is_some();
            let score = hit.score + if is_bookmark { BOOKMARK } else { 0.0 };
            let title = self.index.title(hit.page);
            found.push((
                score,
                Suggestion {
                    url,
                    title,
                    is_bookmark,
                },
            ));
        }
        for hit in self.bookmarks.search(&query, more) {
            let url = self.bookmarks.url(hit.page);
            match found.iter_mut().find(|(_, other)| other.url == url) {
                // The name or the folder can fit better than the page's own title.
                Some((score, _)) => *score = score.max(hit.score),
                None => {
                    let visited = self.index.find(&url).map(|page| self.index.rank(page));
                    let more = visited.map_or(0.0, |visited| {
                        (visited - self.bookmarks.rank(hit.page)).max(0.0)
                    });
                    let title = self.bookmarks.title(hit.page);
                    let suggestion = Suggestion {
                        url,
                        title,
                        is_bookmark: true,
                    };
                    found.push((hit.score + BOOKMARK + more, suggestion));
                }
            }
        }
        for (url, _, part) in self.choices.after(query.text()) {
            let place = found
                .iter()
                .position(|(_, suggestion)| hash(&suggestion.url) == url);
            if let Some(place) = place {
                found[place].0 += CHOSEN * part;
            } else if let Some(page) = self.index.find_hash(url) {
                let url = self.index.url(page);
                let suggestion = Suggestion {
                    title: self.index.title(page),
                    is_bookmark: self.bookmarks.find(&url).is_some(),
                    url,
                };
                found.push((self.index.rank(page) + CHOSEN * part, suggestion));
            }
        }
        found.sort_by(|(a, _), (b, _)| b.total_cmp(a));
        let mut seen = HashSet::new();
        found
            .into_iter()
            .map(|(_, suggestion)| suggestion)
            .filter(|suggestion| seen.insert(look(suggestion)))
            .take(count)
            .collect()
    }

    /// The rest of the address that the user has most likely started to type.
    pub fn complete(&self, typed: &str) -> Option<Completion> {
        let now = now();
        let here = self.index.complete(typed, now);
        match (here, self.bookmarks.complete(typed, now)) {
            (Some(a), Some(b)) => Some(a.better(b)),
            (a, b) => a.or(b),
        }
    }

    /// The title of a page, if it is known.
    pub fn title(&self, url: &str) -> Option<String> {
        let title = self.index.title(self.index.find(url)?);
        (!title.is_empty()).then_some(title)
    }
}

impl Drop for History {
    fn drop(&mut self) {
        // Ends the thread once everything is written.
        self.tasks.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Two pages for which this is the same cannot be told apart in the list.
fn look(suggestion: &Suggestion) -> (String, String) {
    let address = without_prefix(&suggestion.url);
    let end = if suggestion.title.is_empty() {
        address.len()
    } else {
        address.find(['?', '#']).unwrap_or(address.len())
    };
    let address = address[..end].trim_end_matches('/');
    (address.to_owned(), suggestion.title.clone())
}

/// The parts of a text that the query is about, in order.
pub fn matches(text: &str, query: &Query) -> Vec<Range<usize>> {
    let (folded, places) = fold_with_places(text);
    let mut found: Vec<Range<usize>> = Vec::new();
    for term in query.terms() {
        let is_short = term.chars().nth(2).is_none();
        let parts = folded.match_indices(term);
        let parts = parts.filter(|(start, _)| !is_short || is_start(&folded, *start));
        found.extend(parts.map(|(start, _)| places[start].0..places[start + term.len() - 1].1));
    }
    found.sort_by_key(|part| part.start);
    found.dedup_by(|next, before| {
        let is_joined = next.start <= before.end;
        if is_joined {
            before.end = before.end.max(next.end);
        }
        is_joined
    });
    found
}

/// What the start page offers to somebody in danger. It finds people to talk to in every country.
pub const HELPLINE: &str = "findahelpline.com";

/// The address to keep for a page. None for those that are not worth it, or that would not open.
fn keepable(url: &Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https" | "file") || url.as_str().len() > LONGEST_URL {
        return None;
    }
    // Others may use the same computer, and it is offered to somebody in danger.
    if url.host_str().is_some_and(|host| host == HELPLINE || host.strip_suffix(HELPLINE).is_some_and(|rest| rest.ends_with('.'))) {
        return None;
    }
    let mut url = url.clone();
    // Those are secrets.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    Some(url.into())
}

/// The time in milliseconds since 1970.
fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let name = format!("sanderling-history-{name}-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn open(folder: &Path) -> History {
        let mut history = History::open(folder.join("history.redb"), || {});
        history.wait(|answer| matches!(answer, Answer::Loaded(_)));
        history
    }

    impl History {
        /// Waits for an answer, and takes in all until then.
        fn wait(&mut self, is_wanted: impl Fn(&Answer) -> bool) {
            let started = Instant::now();
            loop {
                assert!(started.elapsed() < Duration::from_secs(20));
                let Ok(answer) = self.answers.recv_timeout(Duration::from_secs(20)) else {
                    panic!("no answer");
                };
                let is_it = is_wanted(&answer);
                if let Answer::Loaded(loaded) = answer {
                    self.loaded(*loaded);
                }
                if is_it {
                    return;
                }
            }
        }

        fn urls(&self, typed: &str) -> Vec<String> {
            let found = self.search(typed, 8).into_iter();
            found.map(|page| without_prefix(&page.url).into()).collect()
        }
    }

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn is_there_again() {
        let folder = folder("again");
        let mut history = open(&folder);
        let secret = url("https://me:secret@mail.example/");
        history.visit(&secret, "Inbox", "", true);
        history.visit(&url("https://a.example/"), "", "", false);
        history.describe(&url("https://a.example/"), "Alpha", "first of all");
        history.describe(&url("https://never.example/"), "Never", "");
        history.visit(&url("https://findahelpline.com/countries/us"), "Nothing", "", true);
        history.visit(&url("https://www.findahelpline.com/"), "Nothing", "", false);
        history.visit(&url("about:blank"), "Nothing", "", true);
        history.visit(&url("data:text/html,x"), "Nothing", "", true);
        drop(history);

        let mut history = open(&folder);
        assert_eq!(history.urls("inbox"), ["mail.example/"]);
        assert_eq!(history.urls("first alpha"), ["a.example/"]);
        assert!(history.urls("never").is_empty());
        assert!(history.urls("nothing").is_empty());
        assert_eq!(history.complete("mai").unwrap().rest, "l.example");
        let file = std::fs::read(folder.join("history.redb")).unwrap();
        assert!(!file.windows(6).any(|part| part == b"secret"));

        history.forget("https://mail.example/");
        assert!(history.urls("inbox").is_empty());
        history.clear(Some(Duration::from_secs(3600)));
        history.wait(|answer| matches!(answer, Answer::Loaded(_)));
        assert!(history.urls("").is_empty());
        drop(history);
        // Nothing of it is left in the file.
        let file = std::fs::read(folder.join("history.redb")).unwrap();
        assert!(!file.windows(7).any(|part| part == b"example"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn learns_what_is_chosen() {
        let folder = folder("learns");
        let mut history = open(&folder);
        let (one, two) = ("https://news.example/one", "https://news.example/two");
        for _ in 0..3 {
            history.visit(&url(one), "News one", "", true);
        }
        history.visit(&url(two), "News two", "", false);
        assert_eq!(history.urls("ne")[0], "news.example/one");
        history.choose("new", two);
        assert_eq!(history.urls("new")[0], "news.example/two");
        assert_eq!(history.urls("ne")[0], "news.example/two");
        drop(history);
        let mut history = open(&folder);
        assert_eq!(history.urls("ne")[0], "news.example/two");
        history.clear(None);
        assert!(history.urls("ne").is_empty());
        drop(history);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn changes_while_reading() {
        let folder = folder("reading");
        drop(open(&folder));
        // Before the file has been read.
        let mut history = History::open(folder.join("history.redb"), || {});
        history.visit(&url("https://early.example/"), "Early", "", false);
        assert_eq!(history.urls("early").len(), 1);
        history.wait(|answer| matches!(answer, Answer::Loaded(_)));
        assert_eq!(history.urls("early").len(), 1);

        let mut other = open(&folder);
        other.visit(&url("https://other.example/"), "Other window", "", false);
        drop(other);
        history.refresh();
        history.visit(&url("https://late.example/"), "Late", "", false);
        history.wait(|answer| matches!(answer, Answer::Loaded(_)));
        assert_eq!(history.urls("example").len(), 3);
        drop(history);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn changes_between_two_reads() {
        let folder = folder("between");
        let mut history = open(&folder);
        history.reload();
        history.reload();
        history.visit(&url("https://late.example/"), "Late", "", false);
        for _ in 0..2 {
            history.wait(|answer| matches!(answer, Answer::Loaded(_)));
            assert_eq!(history.urls("late").len(), 1);
        }
        drop(history);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn two_windows_write_at_once() {
        const PAGES: i64 = 200;
        let folder = folder("windows");
        let mut windows = [open(&folder), open(&folder)];
        for page in 0..PAGES {
            for (number, window) in windows.iter_mut().enumerate() {
                let address = format!("https://window{number}.example/{page}");
                window.visit(&url(&address), "", "", false);
            }
        }
        drop(windows);
        assert_eq!(open(&folder).index.len(), 2 * PAGES as usize);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn waits_for_a_slow_window() {
        let folder = folder("slow");
        let mut history = open(&folder);
        let other = std::fs::File::open(folder.join("history.lock")).unwrap();
        other.lock().unwrap();
        for page in 0..3 {
            let address = format!("https://a.example/{page}");
            history.visit(&url(&address), "", "", false);
        }
        std::thread::sleep(Duration::from_secs(6));
        drop(other);
        drop(history);
        assert_eq!(open(&folder).urls("example").len(), 3);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn bookmarks_are_found_too() {
        let folder = folder("bookmarks");
        let mut history = open(&folder);
        history.visit(&url("https://a.example/"), "Alpha", "", false);
        let mark = |url: &str, title: &str| (url.to_owned(), title.to_owned(), "Recipes".into());
        history.set_bookmarks(
            [
                mark("https://a.example/", "My name for it"),
                mark("https://b.example/", "Soup"),
                mark("javascript:alert(1)", "Script"),
            ]
            .into_iter(),
        );
        assert_eq!(history.urls("recipes").len(), 2);
        assert_eq!(history.urls("my name"), ["a.example/"]);
        assert!(history.search("alpha", 8)[0].is_bookmark);
        assert_eq!(history.urls("example").len(), 2);
        assert!(history.urls("script").is_empty());
        assert_eq!(history.complete("b.e").unwrap().rest, "xample");
        drop(history);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn showing_matches() {
        let matches = |text: &str, typed: &str| -> Vec<String> {
            let found = matches(text, &Query::new(typed)).into_iter();
            found.map(|part| text[part].to_owned()).collect()
        };
        assert_eq!(matches("GitHub: Café", "cafe github"), ["GitHub", "Café"]);
        assert_eq!(matches("a banana", "an"), Vec::<String>::new());
        assert_eq!(matches("a banana", "ana b"), ["bana"]);
        assert_eq!(matches("日本語", "本"), ["本"]);
    }

    fn files(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/history/files")
            .join(name)
    }

    /// The first preview kept the history in SQLite.
    #[test]
    fn carried_over() {
        let folder = folder("carried");
        let old = folder.join("history.sqlite3");
        std::fs::copy(files("earlier/history.sqlite3"), &old).unwrap();
        for _ in 0..2 {
            let mut history = open(&folder);
            assert_eq!(history.urls("today"), ["news.example/one"]);
            // It has been visited more often, but the other one was chosen.
            assert_eq!(history.urls("news")[0], "news.example/one");
            assert_eq!(history.urls("new")[0], "news.example/two");
            history.find_icons(vec!["news.example".into()]);
            history.wait(|answer| match answer {
                Answer::Icons(icons) => {
                    assert_eq!(icons[0].1.as_deref(), Some("aWNvbg=="));
                    true
                }
                _ => false,
            });
        }
        // An update that does not start is taken back. Then the old file is still needed.
        assert!(old.is_file());
        let mut history = open(&folder);
        history.forget("https://news.example/one");
        drop(history);
        assert!(!old.exists());
        assert_eq!(open(&folder).urls("news"), ["news.example/two"]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn importing() {
        let folder = folder("importing");
        let chromium = files("chromium");
        let mut history = open(&folder);
        for wanted in [2, 0] {
            history.import(&chromium);
            history.wait(|answer| match answer {
                Answer::Imported(added) => {
                    assert_eq!(*added, Ok(wanted));
                    true
                }
                _ => false,
            });
            history.wait(|answer| matches!(answer, Answer::Loaded(_)));
            assert_eq!(history.urls(""), ["typed.example/", "link.example/x"]);
        }
        assert_eq!(history.complete("ty").unwrap().rest, "ped.example");
        assert!(history.complete("li").is_none());
        history.find_icons(vec!["typed.example".into(), "link.example".into()]);
        history.wait(|answer| match answer {
            Answer::Icons(icons) => {
                // The one with 32 pixels.
                assert!(icons[0].1.as_ref().unwrap().starts_with("iVBORzMy"));
                assert_eq!(icons[1].1, None);
                true
            }
            _ => false,
        });
        history.import(Path::new("/nowhere"));
        history.wait(|answer| matches!(answer, Answer::Imported(Err(_))));
        drop(history);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_damaged_file_is_put_aside() {
        let folder = folder("damaged");
        let path = folder.join("history.redb");
        std::fs::write(
            &path,
            "not a database, but long enough to look at ".repeat(50),
        )
        .unwrap();
        let mut history = open(&folder);
        history.visit(&url("https://a.example/"), "Alpha", "", false);
        drop(history);
        assert!(folder.join("history.damaged.redb").is_file());
        assert_eq!(open(&folder).urls("alpha").len(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
