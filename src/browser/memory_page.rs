//! Answers the page with the memory of each site. See `crate::memory_page` for the page.
//!
//! Which process is whose comes from the engine in this process, and never from a page. Private
//! windows have a browser process of their own, so this one knows nothing of them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::thread;

use net_traits::pub_domains::Site;
use sanderling::memory;
use serde::{Deserialize, Serialize};
use serde_json::json;
use servo::{PageRole, ProcessOwner, ProcessUse, ServoUrl, WebViewId};
use url::Url;
use winit::event_loop::ActiveEventLoop;

use super::windows::Shared;
use super::{App, Browser};
use crate::memory_page::{address, is_memory};
use crate::settings_page::Question;
use crate::tabs::{OpenTab, TabId};

/// A window and one of its tabs. Only together do they name a tab.
type Place = (u64, TabId);

/// The tabs of all windows.
type OpenTabs = Vec<(u64, OpenTab)>;

/// What the page asks for.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Wish {
    List,
    Show(Place),
    Sleep(Place),
    Close(Place),
}

#[derive(Debug, PartialEq, Serialize)]
struct Line {
    place: Place,
    name: String,
    is_asleep: bool,
}

#[derive(Debug, Default, PartialEq, Serialize)]
struct Row {
    name: String,
    /// Those that show it, or would if they did not sleep.
    tabs: Vec<Line>,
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
    pub(super) fn answer_memory(
        &mut self,
        event_loop: &ActiveEventLoop,
        shared: &Shared,
        question: Question,
    ) {
        let wish = match Wish::deserialize(&question.content) {
            Ok(wish) => wish,
            Err(error) => return question.answer(json!({ "error": error.to_string() })),
        };
        let (Wish::Show((id, tab)) | Wish::Sleep((id, tab)) | Wish::Close((id, tab))) = wish else {
            return self.list_memory(shared, question);
        };
        // It can have closed since the page has listed it.
        let window = self.windows.iter_mut().find(|window| window.id == id);
        let found = window.and_then(|window| {
            let index = window.tabs.index_of(tab)?;
            Some((window, index))
        });
        let Some((window, index)) = found else {
            return question.answer(json!({ "error": "This tab is no longer there." }));
        };
        match wish {
            Wish::List => {}
            Wish::Show(_) => {
                window.tabs.activate(index);
                window.come_to_front(event_loop);
            }
            Wish::Sleep(_) => {
                return window.tabs.put_to_sleep(index, |sleeps| {
                    question.answer(if sleeps {
                        json!({})
                    } else {
                        json!({ "error": "This tab stays awake. It is in view, in use or still \
                            loading, or something in it would be lost." })
                    });
                });
            }
            // Asks first if something in it is not saved.
            Wish::Close(_) => window.close_tabs([index]),
        }
        question.answer(json!({}));
    }

    fn list_memory(&self, shared: &Shared, question: Question) {
        let tabs = self.windows.iter().flat_map(|window| {
            window.tabs.list().into_iter().map(|tab| (window.id, tab))
        });
        let tabs: OpenTabs = tabs.collect();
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
        tabs.iter().filter_map(|(_, tab)| Some((tab.page?, &tab.url))).collect();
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
                PageRole::Frame => row.inside.extend(shown.get(tab).cloned()),
                PageRole::Left => row.left = true,
                // Listed below.
                PageRole::Top | PageRole::Asleep => {}
            }
        }
    }
    for (window, tab) in tabs {
        let shows = tab.page.and_then(|page| shown.get(&page)).cloned();
        // Also those that have had no page yet since the browser started.
        let is_asleep = shows.is_none();
        if let Some(site) = shows.or_else(|| site(tab.url.as_ref()?)) {
            let line = Line { place: (*window, tab.id), name: tab.name.clone(), is_asleep };
            rows.entry(site).or_default().tabs.push(line);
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

    fn tab(page: Option<WebViewId>, url: Option<Url>) -> (u64, OpenTab) {
        (1, OpenTab { id: TabId::default(), page, url, name: "A page".into() })
    }

    /// How many tabs are awake, and how many sleep.
    fn count(row: &Row) -> (usize, usize) {
        let asleep = row.tabs.iter().filter(|tab| tab.is_asleep).count();
        (row.tabs.len() - asleep, asleep)
    }

    #[test]
    fn what_the_page_can_ask_for() {
        let read = |text| serde_json::from_str::<Wish>(text).ok();
        assert_eq!(read(r#""list""#), Some(Wish::List));
        assert_eq!(read(r#"{"close":[2,0]}"#), Some(Wish::Close((2, TabId::default()))));
        for other in [r#""close""#, r#"{"close":0}"#, r#"{"close":[2,-1]}"#, r#"{"quit":[2,0]}"#] {
            assert_eq!(read(other), None, "{other}");
        }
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
                tab(Some(one), url("https://www.example.com/")),
                tab(Some(two), url("https://example.com/a")),
                tab(Some(three), url("https://example.org/")),
            ],
        );
        let names: Vec<_> = found.sites.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["ads.example", "example.com", "example.org", "before.example"]);
        let [ads, example, _, before] = &found.sites[..] else { panic!() };
        assert_eq!((count(example), example.bytes), ((2, 0), Some(60)));
        assert_eq!((count(ads), ads.bytes), ((0, 0), Some(400)));
        assert!(ads.inside.iter().eq(["example.com", "example.org"]));
        assert!(before.left && before.tabs.is_empty());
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
                tab(Some(one), url("https://example.com/")),
                tab(Some(two), url("https://example.com/")),
                // From the last time, and not loaded yet.
                tab(None, url("https://example.org/")),
                // An empty one.
                tab(None, None),
            ],
        );
        let [example, other] = &found.sites[..] else { panic!("{found:?}") };
        assert_eq!((count(example), example.bytes), ((1, 1), Some(30)));
        assert_eq!((count(other), other.bytes), ((0, 1), None));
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
        let tabs = vec![tab(Some(one), url("https://example.com/"))];
        let processes = [process(1, ProcessOwner::Site("example.com".into()), &[(one, Top)])];
        let found = uses(&processes, &tabs, &HashMap::new(), 5, |_| None);
        assert_eq!((count(&found.sites[0]), found.sites[0].bytes), ((1, 0), None));
        assert_eq!(found.browser, 5);
    }
}
