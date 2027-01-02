//! What the user has said they work on, and whether pages belong to that. The mode is off until the
//! user says something, and goes on after a restart.
//!
//! A thread judges the pages, with a small model that is downloaded when the mode is used for the
//! first time. Nothing about the work or the pages leaves the computer. What a page says about itself
//! can be a lie, which only lets that page through: nothing else depends on it.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sanderling_focus::model::Model;
use sanderling_focus::sites::{self, Site};
use sanderling_focus::{Judge, Page};
use serde::{Deserialize, Serialize};
use servo::{Downloader, WebViewId};
use url::Url;

use crate::model_files::ModelFile;

const FILE: &str = "focus.json";
/// bge-small-en-v1.5 (MIT), made small by `Model::pack` from
/// https://huggingface.co/BAAI/bge-small-en-v1.5 at 5c38ec7c405ec4b44b94cc5a9bb96e735b38267a.
const MODEL: ModelFile = ModelFile {
    name: "focus-bge-small-en-1.bin",
    size: 33_918_024,
    sha256: "bbaad390afb7aa4450bb380b3ee9cc87ba5f228cfc304dfc28eab34c2fbe0920",
};
pub const BREAK: Duration = Duration::from_secs(5 * 60);
pub const LONGEST_TASK: usize = 300;
/// How many pages the user can have allowed.
const MOST_ALLOWED: usize = 200;

/// The world of the scripts that ask pages. No extension can have it, as theirs are 32 letters long.
pub const WORLD: &str = "focus";

/// What is kept in the file while the mode is on.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Work {
    pub task: String,
    /// In seconds since 1970.
    pub since: u64,
    pub break_until: Option<u64>,
    /// The addresses and titles of pages that the user has said belong to it.
    allowed: Vec<(String, String)>,
    /// Sites that do as a whole.
    allowed_sites: Vec<String>,
    /// How often a page did not fit, and how often the user went back from it.
    pub asked: u32,
    pub went_back: u32,
}

/// Whether the model is there.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelState {
    Missing,
    /// In percent.
    Coming(u8),
    Ready,
    Failed,
}

/// What the thread has to say about a page.
pub struct Verdict {
    pub tab: WebViewId,
    pub page: Page,
    pub fits: bool,
}

enum Job {
    Begin(String, Vec<Page>),
    End,
    Look(WebViewId, Page),
    Allow(Page),
    Fetch(Downloader),
}

enum News {
    Verdict(Verdict),
    Model(ModelState),
}

pub struct Focus {
    /// None where nothing is kept, such as in private windows.
    file: Option<PathBuf>,
    work: RefCell<Option<Work>>,
    jobs: Sender<Job>,
    news: Receiver<News>,
    verdicts: RefCell<Vec<Verdict>>,
    model: Cell<ModelState>,
    /// Changes whenever pages have to be judged again.
    pub revision: Cell<u64>,
    /// What the last work was, until the next one begins.
    last: RefCell<Option<(Work, u64)>>,
}

impl Focus {
    /// `folder` is that of the profile, and `models` what all profiles share.
    pub fn new(folder: Option<&Path>, models: Option<&Path>, wake: impl Fn() + Send + 'static) -> Self {
        let (jobs, job_receiver) = channel();
        let (news_sender, news) = channel();
        let file = folder.map(|folder| folder.join(FILE));
        let work: Option<Work> = file.as_deref().and_then(sanderling_vault::read_json);
        let work = work.filter(|work| !work.task.is_empty());
        let model = folder.and(models).map(|models| models.join(MODEL.name));
        let state = match model.as_ref().is_some_and(|path| path.exists()) {
            true => ModelState::Ready,
            false => ModelState::Missing,
        };
        if let Some(path) = model {
            let worker = Worker { path, judge: None, news: news_sender, wake: Box::new(wake) };
            let _ = thread::Builder::new().name("Focus".into()).spawn(move || worker.run(&job_receiver));
        }
        let focus = Self {
            file,
            work: RefCell::new(work),
            jobs,
            news,
            verdicts: RefCell::default(),
            model: Cell::new(state),
            revision: Cell::default(),
            last: RefCell::default(),
        };
        if let Some(work) = &*focus.work.borrow() {
            focus.tell(Job::Begin(work.task.clone(), work.pages()));
        }
        focus
    }

    pub fn is_possible(&self) -> bool {
        self.file.is_some()
    }

    pub fn is_on(&self) -> bool {
        self.work.borrow().is_some()
    }

    pub fn work(&self) -> Option<Work> {
        self.work.borrow().clone()
    }

    /// What came last, and when it ended.
    pub fn last(&self) -> Option<(Work, u64)> {
        self.last.borrow().clone()
    }

    pub fn model(&self) -> ModelState {
        self.model.get()
    }

    /// Starts with a task, or goes on with another one.
    pub fn begin(&self, task: &str, downloader: Downloader) {
        let task: String = task.trim().chars().take(LONGEST_TASK).collect();
        if task.is_empty() || !self.is_possible() {
            return;
        }
        let before = self.work.take().unwrap_or_else(|| Work { since: now(), ..Work::default() });
        let work = Work { task, break_until: None, allowed: Vec::new(), allowed_sites: Vec::new(), ..before };
        self.tell(Job::Begin(work.task.clone(), Vec::new()));
        self.last.take();
        self.work.replace(Some(work));
        self.changed();
        self.fetch(downloader);
    }

    /// Gets the model if it is not there.
    pub fn fetch(&self, downloader: Downloader) {
        if matches!(self.model.get(), ModelState::Missing | ModelState::Failed) {
            self.model.set(ModelState::Coming(0));
            self.tell(Job::Fetch(downloader));
        }
    }

    pub fn end(&self) {
        let Some(work) = self.work.take() else { return };
        self.last.replace(Some((work, now())));
        self.tell(Job::End);
        self.changed();
    }

    pub fn take_break(&self) {
        self.change(|work| work.break_until = Some(now() + BREAK.as_secs()));
    }

    pub fn end_break(&self) {
        self.change(|work| work.break_until = None);
    }

    /// The user says that this page belongs to the work.
    pub fn allow(&self, page: Page) {
        self.change(|work| {
            match sites::site_to_allow(&page.url) {
                Some(site) if !work.allowed_sites.contains(&site) => work.allowed_sites.push(site),
                _ => {}
            }
            if work.allowed.len() < MOST_ALLOWED {
                work.allowed.push((address(&page.url), page.title.clone()));
            }
        });
        self.tell(Job::Allow(page));
    }

    /// Lets go of every page that it knows, as when the history is cleared. The work itself stays.
    pub fn forget_pages(&self) {
        self.last.take();
        let Some(task) = self.work.borrow().as_ref().map(|work| work.task.clone()) else { return };
        self.change(|work| {
            work.allowed.clear();
            work.allowed_sites.clear();
        });
        self.tell(Job::Begin(task, Vec::new()));
    }

    /// Counts a question.
    pub fn note_question(&self) {
        self.quietly(|work| work.asked += 1);
    }

    pub fn note_return(&self) {
        self.quietly(|work| work.went_back += 1);
    }

    /// Whether the page has to be looked at now.
    pub fn minds(&self, url: &Url) -> bool {
        let work = self.work.borrow();
        let Some(work) = work.as_ref().filter(|work| work.break_left().is_none()) else {
            return false;
        };
        let address = address(url);
        matches!(url.scheme(), "http" | "https")
            && sites::kind(url) != Site::Tool
            && !work.allowed.iter().any(|(known, _)| *known == address)
            && !url.host_str().is_some_and(|host| work.allowed_sites.iter().any(|site| site == host))
    }

    /// Its verdict comes later, see [`Self::take_verdicts`].
    pub fn look(&self, tab: WebViewId, page: Page) {
        self.tell(Job::Look(tab, page));
    }

    /// Those about the tabs that `is_own` is true for.
    pub fn take_verdicts(&self, is_own: impl Fn(WebViewId) -> bool) -> Vec<Verdict> {
        while let Ok(news) = self.news.try_recv() {
            match news {
                News::Verdict(verdict) => self.verdicts.borrow_mut().push(verdict),
                News::Model(state) => {
                    self.model.set(state);
                    if state == ModelState::Ready {
                        self.revision.set(self.revision.get() + 1);
                    }
                }
            }
        }
        let all = self.verdicts.take();
        let (own, others) = all.into_iter().partition(|verdict| is_own(verdict.tab));
        self.verdicts.replace(others);
        own
    }

    fn change(&self, change: impl FnOnce(&mut Work)) {
        if let Some(work) = &mut *self.work.borrow_mut() {
            change(work);
        }
        self.changed();
    }

    fn quietly(&self, change: impl FnOnce(&mut Work)) {
        if let Some(work) = &mut *self.work.borrow_mut() {
            change(work);
        }
        self.save();
    }

    fn changed(&self) {
        self.revision.set(self.revision.get() + 1);
        self.save();
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        match &*self.work.borrow() {
            Some(work) => sanderling_vault::write_json(file, work),
            None => {
                let _ = std::fs::remove_file(file);
            }
        }
    }

    fn tell(&self, job: Job) {
        // Without the thread nothing is judged, and every page fits.
        let _ = self.jobs.send(job);
    }
}

impl Work {
    fn pages(&self) -> Vec<Page> {
        let pages = self.allowed.iter().filter_map(|(url, title)| {
            Some(Page { url: Url::parse(url).ok()?, title: title.clone(), about: String::new() })
        });
        pages.collect()
    }

    /// In seconds.
    pub fn break_left(&self) -> Option<u64> {
        self.break_until?.checked_sub(now()).filter(|left| *left > 0)
    }

    /// In seconds.
    pub fn lasts(&self) -> u64 {
        now().saturating_sub(self.since)
    }
}

/// Without the part that only scrolls.
fn address(url: &Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    url.into()
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_secs())
}

struct Worker {
    path: PathBuf,
    /// None while the mode is off, so that the model takes no memory.
    judge: Option<(Judge, String, Vec<Page>)>,
    news: Sender<News>,
    wake: Box<dyn Fn() + Send>,
}

impl Worker {
    fn run(mut self, jobs: &Receiver<Job>) {
        while let Ok(job) = jobs.recv() {
            match job {
                Job::Begin(task, allowed) => self.begin(task, allowed),
                Job::End => self.judge = None,
                Job::Allow(page) => {
                    if let Some((judge, _, allowed)) = &mut self.judge {
                        judge.allow(&page);
                        allowed.push(page);
                    }
                }
                Job::Look(tab, page) => {
                    if let Some((judge, ..)) = &self.judge {
                        let fits = judge.fits(&page);
                        self.say(News::Verdict(Verdict { tab, page, fits }));
                    }
                }
                Job::Fetch(downloader) => {
                    let is_there = self.fetch(&downloader).is_some();
                    if is_there && let Some((_, task, allowed)) = self.judge.take() {
                        self.begin(task, allowed);
                    }
                    self.say(News::Model(match is_there {
                        true => ModelState::Ready,
                        false => ModelState::Failed,
                    }));
                }
            }
        }
    }

    fn say(&self, news: News) {
        let _ = self.news.send(news);
        (self.wake)();
    }

    fn begin(&mut self, task: String, allowed: Vec<Page>) {
        // The one that is there already is as good.
        let model = match self.judge.take().and_then(|(judge, ..)| judge.into_model()) {
            Some(model) => Some(model),
            None => match std::fs::read(&self.path) {
                Ok(file) => {
                    let model = Model::from_packed(&file);
                    if model.is_none() {
                        // It is fetched again.
                        let _ = std::fs::remove_file(&self.path);
                        self.say(News::Model(ModelState::Missing));
                    }
                    model
                }
                Err(_) => None,
            },
        };
        let mut judge = Judge::new(model, &task);
        for page in &allowed {
            judge.allow(page);
        }
        self.judge = Some((judge, task, allowed));
    }

    fn fetch(&self, downloader: &Downloader) -> Option<()> {
        let last = Cell::new(0);
        MODEL.fetch(downloader, &self.path, &|percent| {
            if last.replace(percent) != percent {
                self.say(News::Model(ModelState::Coming(percent)));
            }
            true
        })
    }
}
