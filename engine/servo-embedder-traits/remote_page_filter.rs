/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the [`PageFilter`] for pages that run in a process of their own. The browser has the
//! lists, and answers on a thread for each process. A page process keeps only [`Names`], so it does
//! not have to ask about a name that is in no list.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{self, GenericReceiver, GenericSender};
use servo_base::id::WebViewId;
use servo_url::ServoUrl;
use url::Url;

use crate::page_filter::{self, Content, Feature, Hiding, Names, PageFilter};

/// More pages than a process has at a time. The oldest is forgotten, and nothing new is hidden in it.
const MOST_PAGES: usize = 5000;

#[derive(Deserialize, Serialize)]
enum Question {
    HidingFor {
        webview: WebViewId,
        url: ServoUrl,
        is_top_level: bool,
        /// The [`Names::version`] that the process has, or 0.
        names: u64,
    },
    SelectorsFor(u64, OwnedFeature),
    /// About the text of a script. There is always an answer.
    BlocksScript(u64, String),
    Blocks {
        webview: WebViewId,
        page: ServoUrl,
        url: ServoUrl,
        content: Content,
    },
    /// The page is gone. There is no answer.
    Forget(u64),
}

#[derive(Deserialize, Serialize)]
enum OwnedFeature {
    Class(String),
    Id(String),
    Link(String),
}

#[derive(Deserialize, Serialize)]
enum Answer {
    HidingFor(Option<PageInfo>),
    SelectorsFor(Vec<String>),
    Blocks(bool),
}

#[derive(Deserialize, Serialize)]
struct PageInfo {
    id: u64,
    selectors: Vec<String>,
    script: Option<String>,
    blocks_some_scripts: bool,
    names: NamesAnswer,
}

#[derive(Deserialize, Serialize)]
enum NamesAnswer {
    /// Only the selectors for this page count.
    None,
    /// The process has them.
    Known,
    New(Names),
}

/// The webviews that a process has pages of. The browser adds to it, not the process.
#[derive(Clone, Default)]
pub struct WebViews(Arc<Mutex<FxHashSet<WebViewId>>>);

impl WebViews {
    pub fn add(&self, webview: WebViewId) {
        lock(&self.0).insert(webview);
    }

    fn contains(&self, webview: WebViewId) -> bool {
        lock(&self.0).contains(&webview)
    }
}

/// The end for the page process.
#[derive(Deserialize, Serialize)]
pub struct Connection {
    questions: GenericSender<Question>,
    /// One for each question, in the same order.
    answers: GenericReceiver<Answer>,
}

/// In the browser: answers the questions of one page process until it is gone. None if there is no
/// filter.
pub fn answer(webviews: WebViews) -> Option<Connection> {
    page_filter::get()?;
    let (questions, question_receiver) = generic_channel::channel()?;
    let (answer_sender, answers) = generic_channel::channel()?;
    std::thread::Builder::new()
        .name("PageFilter".into())
        .spawn(move || {
            let mut pages = Pages::default();
            // Something that cannot be read ends it as well: answers have to match questions.
            while let Ok(question) = question_receiver.recv() {
                let filter = page_filter::get();
                if let Some(answer) = pages.answer(filter.as_deref(), &webviews, question) &&
                    answer_sender.send(answer).is_err()
                {
                    break;
                }
            }
        })
        .ok()?;
    Some(Connection { questions, answers })
}

#[derive(Default)]
struct Pages {
    /// In the order of the numbers.
    pages: VecDeque<(u64, Arc<dyn Hiding>)>,
    last: u64,
}

impl Pages {
    fn answer(
        &mut self,
        filter: Option<&dyn PageFilter>,
        webviews: &WebViews,
        question: Question,
    ) -> Option<Answer> {
        // A page process must not change what the browser knows of other tabs.
        let filter_for = |webview| filter.filter(|_| webviews.contains(webview));
        Some(match question {
            Question::HidingFor {
                webview,
                url,
                is_top_level,
                names,
            } => Answer::HidingFor(
                filter_for(webview)
                    .and_then(|filter| filter.hiding_for(webview, url.as_url(), is_top_level))
                    .map(|hiding| self.add(hiding, names)),
            ),
            Question::SelectorsFor(id, feature) => {
                let mut selectors = Vec::new();
                if let Some(at) = self.find(id) {
                    let feature = match &feature {
                        OwnedFeature::Class(name) => Feature::Class(name),
                        OwnedFeature::Id(name) => Feature::Id(name),
                        OwnedFeature::Link(address) => Feature::Link(address),
                    };
                    self.pages[at]
                        .1
                        .selectors_for(feature, &mut |selector| selectors.push(selector.into()));
                }
                Answer::SelectorsFor(selectors)
            },
            Question::BlocksScript(id, text) => Answer::Blocks(
                self.find(id)
                    .is_some_and(|at| self.pages[at].1.blocks_script(&text)),
            ),
            Question::Blocks {
                webview,
                page,
                url,
                content,
            } => Answer::Blocks(filter_for(webview).is_some_and(|filter| {
                filter.blocks(webview, page.as_url(), url.as_url(), content)
            })),
            Question::Forget(id) => {
                if let Some(at) = self.find(id) {
                    self.pages.remove(at);
                }
                return None;
            },
        })
    }

    fn find(&self, id: u64) -> Option<usize> {
        self.pages.binary_search_by_key(&id, |(id, _)| *id).ok()
    }

    fn add(&mut self, hiding: Arc<dyn Hiding>, known_names: u64) -> PageInfo {
        let mut selectors = Vec::new();
        hiding.selectors(&mut |selector| selectors.push(selector.into()));
        let names = match hiding.names() {
            None => NamesAnswer::None,
            Some(names) if names.version() == known_names => NamesAnswer::Known,
            Some(names) => NamesAnswer::New(Names::clone(&names)),
        };
        let script = hiding.script().map(str::to_owned);
        let blocks_some_scripts = hiding.blocks_some_scripts();
        self.last += 1;
        // The others are not asked about again.
        if blocks_some_scripts || !matches!(names, NamesAnswer::None) {
            if self.pages.len() >= MOST_PAGES {
                self.pages.pop_front();
            }
            self.pages.push_back((self.last, hiding));
        }
        PageInfo {
            id: self.last,
            selectors,
            script,
            blocks_some_scripts,
            names,
        }
    }
}

/// In a page process: has the browser's filter used for all pages.
pub fn use_connection(connection: Connection) {
    page_filter::set(Some(Arc::new(RemoteFilter {
        connection: Arc::new(Mutex::new(connection)),
        names: Mutex::default(),
    })));
}

struct RemoteFilter {
    connection: Arc<Mutex<Connection>>,
    /// The newest ones.
    names: Mutex<Option<Arc<Names>>>,
}

fn ask(connection: &Mutex<Connection>, question: Question) -> Option<Answer> {
    // The lock keeps answers with their questions.
    let connection = lock(connection);
    connection.questions.send(question).ok()?;
    connection.answers.recv().ok()
}

impl PageFilter for RemoteFilter {
    fn hiding_for(
        &self,
        webview: WebViewId,
        url: &Url,
        is_top_level: bool,
    ) -> Option<Arc<dyn Hiding>> {
        // The others have nothing to hide, and a new process opens about:blank a lot.
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        let mut names = lock(&self.names);
        let question = Question::HidingFor {
            webview,
            url: ServoUrl::from_url(url.clone()),
            is_top_level,
            names: names.as_ref().map_or(0, |names| names.version()),
        };
        let Some(Answer::HidingFor(Some(page))) = ask(&self.connection, question) else {
            return None;
        };
        let names = match page.names {
            NamesAnswer::None => None,
            NamesAnswer::Known => names.clone(),
            NamesAnswer::New(new) => {
                *names = Some(Arc::new(new));
                names.clone()
            },
        };
        Some(Arc::new(RemoteHiding {
            connection: self.connection.clone(),
            id: page.id,
            selectors: page.selectors,
            script: page.script,
            blocks_some_scripts: page.blocks_some_scripts,
            names,
        }))
    }

    fn blocks(&self, webview: WebViewId, page: &Url, url: &Url, content: Content) -> bool {
        let question = Question::Blocks {
            webview,
            page: ServoUrl::from_url(page.clone()),
            url: ServoUrl::from_url(url.clone()),
            content,
        };
        matches!(ask(&self.connection, question), Some(Answer::Blocks(true)))
    }
}

struct RemoteHiding {
    connection: Arc<Mutex<Connection>>,
    id: u64,
    selectors: Vec<String>,
    script: Option<String>,
    blocks_some_scripts: bool,
    /// None if the browser need not be asked about any.
    names: Option<Arc<Names>>,
}

impl Hiding for RemoteHiding {
    fn selectors(&self, add: &mut dyn FnMut(&str)) {
        self.selectors.iter().for_each(|selector| add(selector));
    }

    fn script(&self) -> Option<&str> {
        self.script.as_deref()
    }

    fn blocks_some_scripts(&self) -> bool {
        self.blocks_some_scripts
    }

    fn blocks_script(&self, text: &str) -> bool {
        self.blocks_some_scripts &&
            matches!(
                ask(&self.connection, Question::BlocksScript(self.id, text.into())),
                Some(Answer::Blocks(true))
            )
    }

    fn selectors_for(&self, feature: Feature, add: &mut dyn FnMut(&str)) {
        if !self
            .names
            .as_ref()
            .is_some_and(|names| names.may_have(feature))
        {
            return;
        }
        let feature = match feature {
            Feature::Class(name) => OwnedFeature::Class(name.into()),
            Feature::Id(name) => OwnedFeature::Id(name.into()),
            Feature::Link(address) => OwnedFeature::Link(address.into()),
        };
        if let Some(Answer::SelectorsFor(selectors)) =
            ask(&self.connection, Question::SelectorsFor(self.id, feature))
        {
            selectors.iter().for_each(|selector| add(selector));
        }
    }

    fn names(&self) -> Option<Arc<Names>> {
        self.names.clone()
    }
}

impl Drop for RemoteHiding {
    fn drop(&mut self) {
        if self.blocks_some_scripts || self.names.is_some() {
            _ = lock(&self.connection)
                .questions
                .send(Question::Forget(self.id));
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use servo_base::id::{PainterId, TEST_NAMESPACE, TEST_WEBVIEW_ID};

    use super::*;

    /// Hides `.ad` and links to ads.com, and more on own.com.
    struct Filter(Mutex<Arc<Names>>);

    /// How often the lists were asked about a name.
    static ASKED: AtomicUsize = AtomicUsize::new(0);

    struct PageRules(Option<Arc<Names>>);

    fn names() -> Arc<Names> {
        Arc::new(Names::new(["ad"], ["x"], ["https://ads.com/"], ["gpt-"]))
    }

    impl PageFilter for Filter {
        fn hiding_for(&self, _: WebViewId, url: &Url, _: bool) -> Option<Arc<dyn Hiding>> {
            let names = lock(&self.0).clone();
            match url.host_str()? {
                "off.com" => None,
                "own.com" => Some(Arc::new(PageRules(None))),
                _ => Some(Arc::new(PageRules(Some(names)))),
            }
        }

        fn blocks(&self, _: WebViewId, _: &Url, url: &Url, content: Content) -> bool {
            url.host_str() == Some("ads.com") && content == Content::Frame
        }
    }

    impl Hiding for PageRules {
        fn selectors(&self, add: &mut dyn FnMut(&str)) {
            add("own");
        }

        fn selectors_for(&self, feature: Feature, add: &mut dyn FnMut(&str)) {
            ASKED.fetch_add(1, Ordering::Relaxed);
            match feature {
                Feature::Class("ad") => add(".ad"),
                Feature::Link(_) => add("a[href]"),
                _ => {},
            }
        }

        fn names(&self) -> Option<Arc<Names>> {
            self.0.clone()
        }

        fn script(&self) -> Option<&str> {
            Some("run()")
        }

        fn blocks_some_scripts(&self) -> bool {
            true
        }

        fn blocks_script(&self, text: &str) -> bool {
            text.contains("wall")
        }
    }

    fn url(url: &str) -> Url {
        Url::parse(url).unwrap()
    }

    // One test, as the browser's filter is for the whole process.
    #[test]
    fn a_page_process_gets_what_the_browser_has() {
        let filter = Arc::new(Filter(Mutex::new(names())));
        page_filter::set(Some(filter.clone()));
        let webviews = WebViews::default();
        webviews.add(TEST_WEBVIEW_ID);
        let remote = RemoteFilter {
            connection: Arc::new(Mutex::new(answer(webviews).unwrap())),
            names: Mutex::default(),
        };
        let page = |address: &str| remote.hiding_for(TEST_WEBVIEW_ID, &url(address), true);
        let found = |page: &dyn Hiding, feature| {
            let mut found = Vec::new();
            page.selectors_for(feature, &mut |selector| found.push(selector.to_owned()));
            found
        };

        assert!(page("https://off.com/").is_none());
        assert!(page("about:blank").is_none());

        let own = page("https://own.com/").unwrap();
        let mut selectors = Vec::new();
        own.selectors(&mut |selector| selectors.push(selector.to_owned()));
        assert_eq!(selectors, ["own"]);
        assert!(found(&*own, Feature::Class("ad")).is_empty());
        assert_eq!(own.script(), Some("run()"));
        assert!(own.blocks_script("a wall") && !own.blocks_script("a page"));

        let first = page("https://a.com/").unwrap();
        let second = page("https://b.com/").unwrap();
        let (one, two) = (first.names().unwrap(), second.names().unwrap());
        assert!(Arc::ptr_eq(&one, &two), "the names are sent once");
        assert_eq!(found(&*first, Feature::Class("ad")), [".ad"]);
        assert_eq!(
            found(&*first, Feature::Link("https://ads.com/1")),
            ["a[href]"]
        );
        // Nobody is asked about these.
        let asked = ASKED.load(Ordering::Relaxed);
        for feature in [
            Feature::Class("x"),
            Feature::Id("ad"),
            Feature::Link("https://a.com/"),
        ] {
            assert!(found(&*first, feature).is_empty());
        }
        assert_eq!(ASKED.load(Ordering::Relaxed), asked);

        // New lists reach pages that open later, and older ones go on.
        *lock(&filter.0) = names();
        let third = page("https://a.com/").unwrap();
        assert!(!Arc::ptr_eq(&one, &third.names().unwrap()));
        assert_eq!(found(&*second, Feature::Class("ad")), [".ad"]);

        let blocks = |webview, content| {
            remote.blocks(
                webview,
                &url("https://a.com/"),
                &url("https://ads.com/"),
                content,
            )
        };
        assert!(blocks(TEST_WEBVIEW_ID, Content::Frame));
        assert!(!blocks(TEST_WEBVIEW_ID, Content::Image));

        // Another tab, which this process has no page of.
        servo_base::id::PipelineNamespace::install(TEST_NAMESPACE);
        let other = WebViewId::new(PainterId::next());
        assert!(!blocks(other, Content::Frame));
        assert!(
            remote
                .hiding_for(other, &url("https://a.com/"), true)
                .is_none()
        );
        page_filter::set(None);
        assert!(page("https://a.com/").is_none());
    }

    #[test]
    fn a_page_process_goes_on_without_the_browser() {
        let (questions, receiver) = generic_channel::channel().unwrap();
        let (sender, answers) = generic_channel::channel().unwrap();
        drop((receiver, sender));
        let remote = RemoteFilter {
            connection: Arc::new(Mutex::new(Connection { questions, answers })),
            names: Mutex::default(),
        };
        let page = url("https://a.com/");
        assert!(remote.hiding_for(TEST_WEBVIEW_ID, &page, true).is_none());
        assert!(!remote.blocks(TEST_WEBVIEW_ID, &page, &page, Content::Frame));
    }

    #[test]
    fn old_pages_are_forgotten() {
        let mut pages = Pages::default();
        for _ in 0..MOST_PAGES + 1 {
            pages.add(Arc::new(PageRules(Some(names()))), 0);
        }
        assert_eq!(pages.pages.len(), MOST_PAGES);
        assert_eq!((pages.find(1), pages.find(2)), (None, Some(0)));
    }
}
