//! Answers the page with the memory of each site. See `crate::memory_page` for the page.
//!
//! Which process is whose comes from the engine in this process, and never from a page. Private
//! windows have a browser process of their own, so this one knows nothing of them.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::thread;

use net_traits::pub_domains::Site;
use sanderling::memory;
use serde::Serialize;
use serde_json::json;
use servo::{PageRole, ProcessOwner, ProcessUse, ServoUrl, WebViewId};
use url::Url;

use super::windows::Shared;
use super::{App, Browser};
use crate::memory_page::{address, is_memory};
use crate::settings_page::Question;

/// What all tabs are, those of all windows.
type OpenTabs = Vec<(Option<WebViewId>, Option<Url>)>;

#[derive(Debug, Default, PartialEq, Serialize)]
struct Row {
    name: String,
    /// How many tabs show it, and how many more would if they did not sleep.
    awake: usize,
    asleep: usize,
    /// The sites of the tabs that have it in a frame.
    inside: BTreeSet<String>,
    /// Whether a tab can go back to it.
    left: bool,
    /// None if it has no process that could be measured.
    bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
struct Uses {
    /// The largest first.
    sites: Vec<Row>,
    /// All the rest.
    browser: u64,
}

impl Browser {
    /// Shows the page with the memory of each site, or the one that is open already.
    pub(super) fn open_memory(&mut self) {
        let is_open = |index: &usize| self.tabs.url_at(*index).is_some_and(|url| is_memory(&url));
        match (0..self.tabs.count()).find(is_open) {
            Some(index) => self.tabs.activate(index),
            None => self.go(address(), self.tabs.url().is_some(), true),
        }
    }
}

impl App {
    pub(super) fn answer_memory(&self, shared: &Shared, question: Question) {
        if question.content != "list" {
            return question.answer(json!({ "error": "This is no question." }));
        }
        let tabs: OpenTabs = self.windows.iter().flat_map(|window| window.tabs.pages()).collect();
        // The engine only knows their ids.
        let names = shared.extensions.names();
        let processes = shared.servo.list_processes();
        thread::spawn(move || {
            let Ok(processes) = processes.recv() else {
                return question.answer(json!({ "error": "The engine has ended." }));
            };
            let bytes_of = |id| memory::of_process(id).ok().map(|memory| memory.private_bytes);
            let own = bytes_of(std::process::id()).unwrap_or(0);
            question.answer(json!(uses(&processes, &tabs, &names, own, bytes_of)));
        });
    }
}

/// The site of a page on the web, with the name that the engine has for it.
fn site(url: &Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    match Site::from_origin(&ServoUrl::from_url(url.clone()).origin()) {
        Site::Tuple { host, .. } => Some(host.to_string()),
        Site::Opaque(_) => None,
    }
}

/// `own` is the memory of this process. `bytes_of` measures another one, which can have ended.
fn uses(
    processes: &[ProcessUse],
    tabs: &OpenTabs,
    extensions: &HashMap<String, String>,
    own: u64,
    bytes_of: impl Fn(u32) -> Option<u64>,
) -> Uses {
    let urls: HashMap<WebViewId, &Option<Url>> =
        tabs.iter().filter_map(|(tab, url)| Some(((*tab)?, url))).collect();
    let name_of = |owner: &ProcessOwner| match owner {
        ProcessOwner::Site(site) => Some(site.clone()),
        ProcessOwner::Extension(id) => {
            // No site has such a name, whatever an extension calls itself.
            let name = extensions.get(id).unwrap_or(id);
            Some(format!("{name} (extension)"))
        }
        ProcessOwner::Files => Some("Files on this computer".to_owned()),
        ProcessOwner::Nobody => Some("Pages without a site".to_owned()),
        ProcessOwner::Browser => None,
    };
    let shown: HashMap<WebViewId, String> = processes
        .iter()
        .flat_map(|process| {
            let tops = process.pages.iter().filter(|(_, role)| *role == PageRole::Top);
            tops.filter_map(|(tab, _)| Some((*tab, name_of(&process.owner)?)))
        })
        .collect();

    let mut rows: BTreeMap<String, Row> = BTreeMap::new();
    let mut awake: HashMap<String, HashSet<WebViewId>> = HashMap::new();
    let mut browser = own;
    for process in processes {
        let bytes = bytes_of(process.id);
        // Some pages are in no tab: those that are loaded before the user opens them, and those
        // that extensions have in the background.
        let pages = || process.pages.iter().filter(|(tab, _)| urls.contains_key(tab));
        let is_asleep = pages().next().is_some()
            && pages().all(|(_, role)| *role == PageRole::Asleep);
        let name = if is_asleep {
            // Its empty page has no site, but it is there for the one that comes back.
            pages().find_map(|(tab, _)| site(urls[tab].as_ref()?))
        } else if pages().next().is_some() || matches!(process.owner, ProcessOwner::Extension(_)) {
            name_of(&process.owner)
        } else {
            None
        };
        let Some(name) = name else {
            browser += bytes.unwrap_or(0);
            continue;
        };
        let row = rows.entry(name.clone()).or_default();
        if let Some(bytes) = bytes {
            *row.bytes.get_or_insert(0) += bytes;
        }
        for (tab, role) in pages() {
            match role {
                PageRole::Top => {
                    awake.entry(name.clone()).or_default().insert(*tab);
                }
                PageRole::Frame => row.inside.extend(shown.get(tab).cloned()),
                PageRole::Left => row.left = true,
                // Counted below.
                PageRole::Asleep => {}
            }
        }
    }
    for (name, tabs) in awake {
        rows.entry(name).or_default().awake = tabs.len();
    }
    // Also those that have had no page yet since the browser started.
    for (tab, url) in tabs {
        let is_shown = tab.is_some_and(|tab| shown.contains_key(&tab));
        if let Some(name) = url.as_ref().filter(|_| !is_shown).and_then(site) {
            rows.entry(name).or_default().asleep += 1;
        }
    }
    let mut sites: Vec<Row> =
        rows.into_iter().map(|(name, row)| Row { name, ..row }).collect();
    sites.sort_by_key(|row| std::cmp::Reverse(row.bytes));
    Uses { sites, browser }
}

#[cfg(test)]
mod tests {
    use servo::PageRole::{Asleep, Frame, Left, Top};
    use servo::ProcessOwner::{Extension, Nobody};
    use servo_base::id::{PainterId, PipelineNamespace, PipelineNamespaceId};

    use super::*;

    /// Call this once in a test.
    fn new_tabs<const COUNT: usize>() -> [WebViewId; COUNT] {
        PipelineNamespace::install(PipelineNamespaceId(1));
        [(); COUNT].map(|()| WebViewId::new(PainterId::next()))
    }

    fn process(id: u32, owner: ProcessOwner, pages: &[(WebViewId, PageRole)]) -> ProcessUse {
        ProcessUse { id, owner, pages: pages.to_vec() }
    }

    fn url(address: &str) -> Option<Url> {
        Some(Url::parse(address).unwrap())
    }

    /// Each process has ten times its number.
    fn list(processes: &[ProcessUse], tabs: OpenTabs) -> Uses {
        let names = HashMap::from([("abc".to_owned(), "example.com".to_owned())]);
        uses(processes, &tabs, &names, 1000, |id| Some(u64::from(id) * 10))
    }

    #[test]
    fn a_site_has_all_its_processes() {
        let [one, two, three, hidden] = new_tabs();
        let of = |name: &str| ProcessOwner::Site(name.into());
        let found = list(
            &[
                process(1, of("example.com"), &[(one, Top)]),
                // The user opened the second tab, so it has a process of its own.
                process(2, of("example.com"), &[(two, Top), (two, Frame)]),
                // A video decoder has the pages of the process that it is for.
                process(3, of("example.com"), &[(two, Top)]),
                process(40, of("ads.example"), &[(one, Frame), (three, Frame)]),
                process(5, of("before.example"), &[(three, Left)]),
                process(6, of("example.org"), &[(three, Top)]),
                // One that waits for a site, and a page that no tab shows.
                process(7, ProcessOwner::Browser, &[]),
                process(8, of("ahead.example"), &[(hidden, Top)]),
            ],
            vec![
                (Some(one), url("https://www.example.com/")),
                (Some(two), url("https://example.com/a")),
                (Some(three), url("https://example.org/")),
            ],
        );
        let names: Vec<_> = found.sites.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["ads.example", "example.com", "example.org", "before.example"]);
        let [ads, example, _, before] = &found.sites[..] else { panic!() };
        assert_eq!((example.awake, example.asleep, example.bytes), (2, 0, Some(60)));
        assert_eq!((ads.awake, ads.bytes), (0, Some(400)));
        assert!(ads.inside.iter().eq(["example.com", "example.org"]));
        assert!(before.left && before.awake == 0);
        assert_eq!(found.browser, 1000 + 70 + 80);
    }

    #[test]
    fn sleeping_tabs_stay_with_their_site() {
        let [one, two] = new_tabs();
        let found = list(
            &[
                process(1, ProcessOwner::Site("example.com".into()), &[(one, Top)]),
                process(2, Nobody, &[(two, Asleep)]),
            ],
            vec![
                (Some(one), url("https://example.com/")),
                (Some(two), url("https://example.com/")),
                // From the last time, and not loaded yet.
                (None, url("https://example.org/")),
                // An empty one.
                (None, None),
            ],
        );
        let [example, other] = &found.sites[..] else { panic!("{found:?}") };
        assert_eq!((example.awake, example.asleep, example.bytes), (1, 1, Some(30)));
        assert_eq!((other.awake, other.asleep, other.bytes), (0, 1, None));
    }

    #[test]
    fn sites_have_the_names_of_the_engine() {
        for (address, name) in [
            ("https://www.example.com/", Some("example.com")),
            ("http://127.0.0.1:80/", Some("127.0.0.1")),
            ("http://localhost:8000/", Some("localhost")),
            ("http://[::1]/", Some("[::1]")),
            ("https://github.io/", Some("github.io")),
            ("sanderling://memory/", None),
            ("about:blank", None),
        ] {
            assert_eq!(site(&url(address).unwrap()).as_deref(), name, "{address}");
        }
    }

    #[test]
    fn extensions_are_not_sites() {
        let [hidden] = new_tabs();
        let found = list(&[process(1, Extension("abc".into()), &[(hidden, Top)])], Vec::new());
        assert_eq!(found.sites[0].name, "example.com (extension)");
        assert_eq!(found.browser, 1000);
    }

    #[test]
    fn a_process_that_has_ended_has_no_memory() {
        let [one] = new_tabs();
        let tabs = vec![(Some(one), url("https://example.com/"))];
        let processes = [process(1, ProcessOwner::Site("example.com".into()), &[(one, Top)])];
        let found = uses(&processes, &tabs, &HashMap::new(), 5, |_| None);
        assert_eq!((found.sites[0].awake, found.sites[0].bytes), (1, None));
        assert_eq!(found.browser, 5);
    }
}
