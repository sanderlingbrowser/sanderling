/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the [`PageFilter`] for pages that run in a process of their own. The browser has the
//! lists, and answers on a thread for each process. A page process keeps only [`Names`], so it does
//! not have to ask about a name that is in no list.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{self, GenericReceiver, GenericSender};
use servo_base::id::WebViewId;
use servo_url::ServoUrl;
use url::Url;

use crate::page_filter::{self, Content, Feature, Hiding, Names, PageFilter};

/// More pages than a process has at a time. The oldest is forgotten, and nothing new is hidden in it.
const MOST_PAGES: usize = 5000;

/// Sanderling: upper bounds for per-process caches in [`RemoteFilter`] and [`RemoteHiding`].
const MAX_BLOCKS_CACHE_ENTRIES: usize = 1024;
const MAX_HIDING_CACHE_ENTRIES: usize = 512;
const MAX_SELECTOR_CACHE_HOSTS: usize = 128;
const MAX_SELECTORS_PER_HOST: usize = 1024;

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

#[derive(Clone, Deserialize, Eq, Hash, PartialEq, Serialize)]
enum OwnedFeature {
    Class(String),
    Id(String),
    Link(String),
    Attribute(usize),
    Element(usize),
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

    pub fn contains(&self, webview: WebViewId) -> bool {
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
                        OwnedFeature::Attribute(place) => Feature::Attribute(*place),
                        OwnedFeature::Element(place) => Feature::Element(*place),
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

type SharedSelectorsCache = Arc<Mutex<FxHashMap<OwnedFeature, Vec<String>>>>;

#[derive(Default)]
struct FilterCache {
    /// Cached `blocks` answers per webview -> page URL -> `[Frame, Image]` -> target URL.
    blocks: FxHashMap<WebViewId, FxHashMap<Box<str>, [FxHashMap<Box<str>, bool>; 2]>>,
    blocks_len: usize,
    /// Cached subframe `hiding_for` answers per webview -> frame URL.
    hiding: FxHashMap<WebViewId, FxHashMap<Box<str>, Option<Arc<RemoteHiding>>>>,
    hiding_len: usize,
    /// Shared `selectors_for` caches keyed by `(names_version, is_top_level)` -> host.
    selectors: FxHashMap<(u64, bool), FxHashMap<Box<str>, SharedSelectorsCache>>,
}

fn content_slot(content: Content) -> usize {
    match content {
        Content::Frame => 0,
        Content::Image => 1,
    }
}

/// In a page process: has the browser's filter used for all pages.
pub fn use_connection(connection: Connection) {
    page_filter::set(Some(Arc::new(RemoteFilter::new(connection))));
}

struct RemoteFilter {
    connection: Arc<Mutex<Connection>>,
    /// The newest ones.
    names: Mutex<Option<Arc<Names>>>,
    /// Sanderling: bounded per-process cache avoiding sync IPC for repeated blocks, subframe
    /// hiding, and selector lookups.
    cache: Mutex<FilterCache>,
}

impl RemoteFilter {
    fn new(connection: Connection) -> Self {
        Self {
            connection: Arc::new(Mutex::new(connection)),
            names: Mutex::default(),
            cache: Mutex::default(),
        }
    }

    /// Sanderling: clears cached `blocks` and subframe `hiding_for` entries for a webview when a
    /// top-level document loads or reloads (which may reflect updated user choices or reset
    /// per-tab blocked counts in the browser).
    fn invalidate_webview(&self, webview: WebViewId) {
        let evicted_hiding = {
            let mut cache = lock(&self.cache);
            if let Some(removed_blocks) = cache.blocks.remove(&webview) {
                let count: usize = removed_blocks
                    .values()
                    .map(|slots| slots[0].len() + slots[1].len())
                    .sum();
                cache.blocks_len = cache.blocks_len.saturating_sub(count);
            }
            if let Some(removed_hiding) = cache.hiding.remove(&webview) {
                cache.hiding_len = cache.hiding_len.saturating_sub(removed_hiding.len());
                Some(removed_hiding)
            } else {
                None
            }
        };
        // Drop outside `self.cache` lock because `RemoteHiding::drop` locks `self.connection`.
        drop(evicted_hiding);
    }

    /// Sanderling: drops cached `blocks` and subframe `hiding_for` entries across all webviews
    /// when new filter lists arrive from the browser.
    fn clear_filter_caches(&self) {
        let evicted_hiding = {
            let mut cache = lock(&self.cache);
            cache.blocks.clear();
            cache.blocks_len = 0;
            let evicted = std::mem::take(&mut cache.hiding);
            cache.hiding_len = 0;
            evicted
        };
        drop(evicted_hiding);
    }

    fn insert_hiding_cache(
        &self,
        webview: WebViewId,
        url: &str,
        value: Option<Arc<RemoteHiding>>,
    ) {
        let evicted = {
            let mut cache = lock(&self.cache);
            let mut cleared = None;
            if cache.hiding_len >= MAX_HIDING_CACHE_ENTRIES {
                cleared = Some(std::mem::take(&mut cache.hiding));
                cache.hiding_len = 0;
            }
            let previous = cache
                .hiding
                .entry(webview)
                .or_default()
                .insert(url.into(), value);
            if previous.is_none() {
                cache.hiding_len += 1;
            }
            (cleared, previous)
        };
        drop(evicted);
    }

    fn selectors_cache_for(
        &self,
        names_version: u64,
        host: &str,
        is_top_level: bool,
        prune_old_versions: bool,
    ) -> SharedSelectorsCache {
        let mut cache = lock(&self.cache);
        if prune_old_versions {
            cache
                .selectors
                .retain(|(version, _), _| *version == names_version);
        }
        if let Some(existing) = cache
            .selectors
            .get(&(names_version, is_top_level))
            .and_then(|hosts| hosts.get(host))
        {
            return existing.clone();
        }
        let total_hosts: usize = cache.selectors.values().map(FxHashMap::len).sum();
        if total_hosts >= MAX_SELECTOR_CACHE_HOSTS {
            cache.selectors.clear();
        }
        cache
            .selectors
            .entry((names_version, is_top_level))
            .or_default()
            .entry(host.into())
            .or_default()
            .clone()
    }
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
        if is_top_level {
            self.invalidate_webview(webview);
        }
        // The others have nothing to hide, and a new process opens about:blank a lot.
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        // Sanderling: reuse cached subframe hiding rules for identical `(webview, url)` within the
        // same top-level document load. Top-level loads always query the browser so filter list
        // updates, user allowlist toggles, and filter removal take effect immediately.
        if !is_top_level {
            if let Some(cached) = lock(&self.cache)
                .hiding
                .get(&webview)
                .and_then(|pages| pages.get(url.as_str()))
                .cloned()
            {
                return cached.map(|hiding| hiding as Arc<dyn Hiding>);
            }
        }

        let (page_id, page_selectors, page_script, page_blocks_some_scripts, names, names_updated) = {
            let mut names_guard = lock(&self.names);
            let question = Question::HidingFor {
                webview,
                url: ServoUrl::from_url(url.clone()),
                is_top_level,
                names: names_guard.as_ref().map_or(0, |names| names.version()),
            };
            let Some(Answer::HidingFor(page)) = ask(&self.connection, question) else {
                return None;
            };
            let Some(page) = page else {
                drop(names_guard);
                if !is_top_level {
                    self.insert_hiding_cache(webview, url.as_str(), None);
                }
                return None;
            };
            let (names, names_updated) = match page.names {
                NamesAnswer::None => (None, false),
                NamesAnswer::Known => (names_guard.clone(), false),
                NamesAnswer::New(new) => {
                    *names_guard = Some(Arc::new(new));
                    (names_guard.clone(), true)
                },
            };
            (
                page.id,
                page.selectors,
                page.script,
                page.blocks_some_scripts,
                names,
                names_updated,
            )
        };

        if names_updated {
            self.clear_filter_caches();
        }

        let selectors_cache = names.as_ref().map(|names| {
            let host = url.host_str().unwrap_or("");
            self.selectors_cache_for(names.version(), host, is_top_level, names_updated)
        });

        let hiding = Arc::new(RemoteHiding {
            connection: self.connection.clone(),
            id: page_id,
            selectors: page_selectors,
            script: page_script,
            blocks_some_scripts: page_blocks_some_scripts,
            names,
            selectors_cache,
        });

        if !is_top_level {
            self.insert_hiding_cache(webview, url.as_str(), Some(hiding.clone()));
        }

        Some(hiding)
    }

    fn blocks(&self, webview: WebViewId, page: &Url, url: &Url, content: Content) -> bool {
        let slot = content_slot(content);
        if let Some(&blocked) = lock(&self.cache)
            .blocks
            .get(&webview)
            .and_then(|pages| pages.get(page.as_str()))
            .and_then(|slots| slots[slot].get(url.as_str()))
        {
            return blocked;
        }

        let question = Question::Blocks {
            webview,
            page: ServoUrl::from_url(page.clone()),
            url: ServoUrl::from_url(url.clone()),
            content,
        };
        let Some(Answer::Blocks(blocked)) = ask(&self.connection, question) else {
            return false;
        };

        let mut cache = lock(&self.cache);
        if cache.blocks_len >= MAX_BLOCKS_CACHE_ENTRIES {
            cache.blocks.clear();
            cache.blocks_len = 0;
        }
        let previous = cache
            .blocks
            .entry(webview)
            .or_default()
            .entry(page.as_str().into())
            .or_default()[slot]
            .insert(url.as_str().into(), blocked);
        if previous.is_none() {
            cache.blocks_len += 1;
        }
        blocked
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
    /// Sanderling: selector results shared across documents on the same `(names_version, host, is_top_level)`.
    selectors_cache: Option<SharedSelectorsCache>,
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
        let owned_feature = match feature {
            Feature::Class(name) => OwnedFeature::Class(name.into()),
            Feature::Id(name) => OwnedFeature::Id(name.into()),
            Feature::Link(address) => OwnedFeature::Link(address.into()),
            Feature::Attribute(place) => OwnedFeature::Attribute(place),
            Feature::Element(place) => OwnedFeature::Element(place),
        };
        if let Some(selectors_cache) = &self.selectors_cache {
            if let Some(cached) = lock(selectors_cache).get(&owned_feature) {
                cached.iter().for_each(|selector| add(selector));
                return;
            }
        }
        if let Some(Answer::SelectorsFor(selectors)) = ask(
            &self.connection,
            Question::SelectorsFor(self.id, owned_feature.clone()),
        ) {
            selectors.iter().for_each(|selector| add(selector));
            if let Some(selectors_cache) = &self.selectors_cache {
                let mut cache = lock(selectors_cache);
                if cache.len() >= MAX_SELECTORS_PER_HOST {
                    cache.clear();
                }
                cache.insert(owned_feature, selectors);
            }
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
        let elements = vec!["ad-box".into()];
        Arc::new(Names::new(
            ["ad"],
            ["x"],
            ["https://ads.com/"],
            ["gpt-"],
            Vec::new(),
            elements,
        ))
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
                Feature::Element(0) => add("ad-box"),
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
        let remote = RemoteFilter::new(answer(webviews).unwrap());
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
        assert_eq!(found(&*first, Feature::Element(0)), ["ad-box"]);
        assert_eq!(first.names().unwrap().elements(), &["ad-box".into()]);
        // Nobody is asked about these.
        let asked = ASKED.load(Ordering::Relaxed);
        for feature in [
            Feature::Class("x"),
            Feature::Id("ad"),
            Feature::Link("https://a.com/"),
            Feature::Attribute(0),
        ] {
            assert!(found(&*first, feature).is_empty());
        }
        assert_eq!(ASKED.load(Ordering::Relaxed), asked);

        // Sanderling: repeated queries and sibling subframes on the same host share cached selectors.
        assert_eq!(found(&*first, Feature::Class("ad")), [".ad"]);
        assert_eq!(ASKED.load(Ordering::Relaxed), asked);
        let frame1 = remote
            .hiding_for(TEST_WEBVIEW_ID, &url("https://a.com/f1"), false)
            .unwrap();
        let frame2 = remote
            .hiding_for(TEST_WEBVIEW_ID, &url("https://a.com/f2"), false)
            .unwrap();
        assert_eq!(found(&*frame1, Feature::Class("ad")), [".ad"]);
        let asked_after_frame1 = ASKED.load(Ordering::Relaxed);
        assert_eq!(asked_after_frame1, asked + 1);
        assert_eq!(found(&*frame2, Feature::Class("ad")), [".ad"]);
        assert_eq!(ASKED.load(Ordering::Relaxed), asked_after_frame1);
        let frame1_cached = remote
            .hiding_for(TEST_WEBVIEW_ID, &url("https://a.com/f1"), false)
            .unwrap();
        assert_eq!(found(&*frame1_cached, Feature::Class("ad")), [".ad"]);
        assert_eq!(ASKED.load(Ordering::Relaxed), asked_after_frame1);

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
        // Sanderling: top-level load invalidated cached blocks and subframe hiding entries.
        assert!(!blocks(TEST_WEBVIEW_ID, Content::Frame));
        assert!(
            remote
                .hiding_for(TEST_WEBVIEW_ID, &url("https://a.com/f1"), false)
                .is_none()
        );
    }

    #[test]
    fn a_page_process_goes_on_without_the_browser() {
        let (questions, receiver) = generic_channel::channel().unwrap();
        let (sender, answers) = generic_channel::channel().unwrap();
        drop((receiver, sender));
        let remote = RemoteFilter::new(Connection { questions, answers });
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
