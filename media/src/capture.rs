//! Lets a page of an extension have the sound and the picture of a tab, or the picture of the
//! screen or of a window. All of this is in the browser.
//!
//! The browser itself decides who may have what: [`grant`] gives a name that is hard to guess,
//! which one page of one extension can use once for sound and once for the picture, within a few
//! seconds. What a page process says about itself
//! is not trusted: [`Pages`] has what the browser knows about the pages in it.
//!
//! While somebody has the sound of a tab, the tab cannot be heard itself, as in Chrome.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use servo_base::id::{PipelineId, WebViewId};
use servo_media::streams::registry::MediaStreamId;

use crate::output::{Lost, Output};
use crate::resample::Resampler;
use crate::jitter::RATE;
use crate::web_audio::Frame;

/// One picture.
pub struct Shot {
    pub width: u32,
    pub height: u32,
    /// Blue, green, red and alpha of each pixel, without gaps between the rows.
    pub data: Bytes,
}

/// How long a name can be used, as in Chrome.
const LONGEST_WAIT: Duration = Duration::from_secs(10);
/// How many names can wait to be used.
const MOST_GRANTS: usize = 100;
/// How much of the sound of one page can wait. Devices are given a fifth of a second ahead.
const MOST_WAITING: usize = RATE as usize * 2 / 5;
const LEFT_WAITING: usize = RATE as usize / 10;
/// Nobody hears less than this.
const QUIET: f32 = 0.0001;
/// Making filters for higher rates costs more than such a sound is worth.
const HIGHEST_RATE: u32 = 192_000;
/// How long to wait for a picture before saying that there is no new one.
const LONGEST_LOOK: Duration = Duration::from_millis(100);

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// The pages in one process, as the browser knows them.
#[derive(Clone, Default)]
pub struct Pages(Arc<Mutex<HashMap<PipelineId, Page>>>);

#[derive(Clone)]
struct Page {
    webview: WebViewId,
    origin: String,
}

impl Pages {
    /// Call this before the page can do anything.
    pub fn opened(&self, page: PipelineId, webview: WebViewId, origin: String) {
        lock(&self.0).insert(page, Page { webview, origin });
    }

    /// Ends what the page has of other tabs.
    pub fn closed(&self, page: PipelineId) {
        lock(&self.0).remove(&page);
        if CAPTURES.load(Ordering::Relaxed) > 0 {
            for taps in lock(&TAPS).values() {
                let of_page = taps.iter().filter_map(Weak::upgrade).filter(|tap| tap.page == page);
                of_page.for_each(|tap| tap.end());
            }
        }
        end_views(|view| view.page == page);
    }

    pub(crate) fn webview(&self, page: Option<PipelineId>) -> Option<WebViewId> {
        lock(&self.0).get(&page?).map(|page| page.webview)
    }
}

/// What a page can have.
#[derive(Clone)]
pub enum Source {
    Tab(WebViewId),
    /// Something that is not in this browser.
    Outside(Arc<Outside>),
}

/// The screen, or a window of any program.
pub struct Outside {
    pub surface: Surface,
    /// For the user.
    pub name: String,
    /// Starts it, with pictures not much larger than this. Is called from another thread.
    pub open: Box<dyn Fn((u32, u32)) -> Option<Box<dyn Grab>> + Send + Sync>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Surface {
    Tab,
    Window,
    Screen,
}

/// Gives one picture after the other.
pub trait Grab: Send {
    /// None if there is nothing to see now.
    fn grab(&mut self) -> Result<Option<Shot>, Gone>;
}

/// The window was closed, or the screen is not there any more.
pub struct Gone;

struct Grant {
    name: String,
    source: Source,
    /// Of the page that may use it.
    origin: String,
    since: Instant,
    /// The page that has used one of the two.
    page: Option<PipelineId>,
    has_sound: bool,
    has_picture: bool,
}

static GRANTS: Mutex<VecDeque<Grant>> = Mutex::new(VecDeque::new());

/// Lets a page of this origin have this. Call this only after checking that it may. Returns the
/// name that the page has to give.
pub fn grant(source: Source, origin: String) -> String {
    // It comes from the random numbers of the system.
    let name = MediaStreamId::new().id().simple().to_string();
    let mut grants = lock(&GRANTS);
    grants.retain(|grant| grant.since.elapsed() < LONGEST_WAIT);
    if grants.len() >= MOST_GRANTS {
        grants.pop_front();
    }
    grants.push_back(Grant {
        name: name.clone(),
        source,
        origin,
        since: Instant::now(),
        page: None,
        has_sound: false,
        has_picture: false,
    });
    name
}

/// Uses up one of the two that the name is good for.
fn use_grant(
    name: &str,
    page: PipelineId,
    pages: &Pages,
    used: fn(&mut Grant) -> &mut bool,
) -> Option<(Source, String)> {
    let origin = lock(&pages.0).get(&page)?.origin.clone();
    let mut grants = lock(&GRANTS);
    let grant = grants.iter_mut().find(|grant| {
        grant.name == name
            && grant.origin == origin
            && grant.since.elapsed() < LONGEST_WAIT
            && grant.page.is_none_or(|first| first == page)
    })?;
    grant.page = Some(page);
    if std::mem::replace(used(grant), true) {
        return None;
    }
    Some((grant.source.clone(), origin))
}

/// None if this page may not have it, or it has no sound.
pub(crate) fn open(name: &str, page: PipelineId, pages: &Pages) -> Option<Arc<Tap>> {
    let (source, origin) = use_grant(name, page, pages, |grant| &mut grant.has_sound)?;
    let Source::Tab(source) = source else { return None };
    let mut taps = lock(&TAPS);
    let of_tab = taps.entry(source).or_default();
    of_tab.retain(|tap| tap.strong_count() > 0);
    // One at a time, as in Chrome.
    let is_taken = |tap: &Weak<Tap>| tap.upgrade().is_some_and(|tap| !tap.has_ended());
    if of_tab.iter().any(is_taken) {
        return None;
    }
    let tap = Arc::new(Tap {
        page,
        origin,
        has_ended: AtomicBool::new(false),
        sources: Mutex::default(),
        clock: Mutex::new((Instant::now(), 0)),
    });
    of_tab.push(Arc::downgrade(&tap));
    CAPTURES.fetch_add(1, Ordering::Relaxed);
    note_change();
    Some(tap)
}

/// Whether somebody has the sound or the picture of this tab.
pub fn is_captured(webview: WebViewId) -> bool {
    CAPTURES.load(Ordering::Relaxed) > 0 && tap_of(webview).is_some() || is_seen(webview)
}

/// Call this when the tab is gone, or nobody may have its sound any more.
pub fn end(webview: WebViewId) {
    lock(&GRANTS).retain(|grant| !matches!(grant.source, Source::Tab(tab) if tab == webview));
    lock(&HEARD).remove(&webview);
    let taps = lock(&TAPS).remove(&webview).unwrap_or_default();
    for tap in taps.iter().filter_map(Weak::upgrade) {
        tap.end();
    }
    end_views(|view| view.is_of(webview));
}

/// Call this when pages of this origin may not have any more.
pub fn end_of(origin: &str) {
    lock(&GRANTS).retain(|grant| grant.origin != origin);
    for tap in lock(&TAPS).values().flatten().filter_map(Weak::upgrade) {
        if tap.origin == origin {
            tap.end();
        }
    }
    end_views(|view| view.origin == origin);
}

/// How many views there are.
static VIEWS_OPEN: AtomicUsize = AtomicUsize::new(0);
static VIEWS: Mutex<Vec<Weak<View>>> = Mutex::new(Vec::new());

/// The picture of something, for one page.
pub(crate) struct View {
    id: u64,
    page: PipelineId,
    origin: String,
    source: Source,
    has_ended: AtomicBool,
    /// Of a tab. The newest, and how many there were.
    shot: Mutex<(Option<Arc<Shot>>, u64)>,
    is_new: Condvar,
}

fn views() -> Vec<Arc<View>> {
    if VIEWS_OPEN.load(Ordering::Relaxed) == 0 {
        return Vec::new();
    }
    let views = lock(&VIEWS).iter().filter_map(Weak::upgrade).collect::<Vec<_>>();
    views.into_iter().filter(|view| !view.has_ended()).collect()
}

fn end_views(which: impl Fn(&View) -> bool) {
    for view in views().iter().filter(|view| which(view)) {
        view.has_ended.store(true, Ordering::Relaxed);
        view.is_new.notify_all();
        note_change();
    }
}

/// None if this page may not have it.
pub(crate) fn open_view(name: &str, page: PipelineId, pages: &Pages) -> Option<Arc<View>> {
    static IDS: AtomicU64 = AtomicU64::new(0);
    let (source, origin) = use_grant(name, page, pages, |grant| &mut grant.has_picture)?;
    if let Source::Tab(tab) = source
        && is_seen(tab)
    {
        return None;
    }
    let view = Arc::new(View {
        id: IDS.fetch_add(1, Ordering::Relaxed),
        page,
        origin,
        source,
        has_ended: AtomicBool::new(false),
        shot: Mutex::default(),
        is_new: Condvar::new(),
    });
    let mut views = lock(&VIEWS);
    views.retain(|view| view.strong_count() > 0);
    views.push(Arc::downgrade(&view));
    VIEWS_OPEN.fetch_add(1, Ordering::Relaxed);
    drop(views);
    note_change();
    Some(view)
}

/// Whether [`show`] wants the pictures of this tab.
pub fn is_seen(tab: WebViewId) -> bool {
    views().iter().any(|view| view.is_of(tab))
}

/// Call this with each new picture of a tab that [`is_seen`].
pub fn show(tab: WebViewId, shot: Shot) {
    let shot = Arc::new(shot);
    for view in views().iter().filter(|view| view.is_of(tab)) {
        let (last, count) = &mut *lock(&view.shot);
        *last = Some(shot.clone());
        *count += 1;
        view.is_new.notify_all();
    }
}

/// What is captured outside of the browser, so that the user can see and end it.
pub struct Watched {
    /// For [`stop`].
    pub id: u64,
    /// Of the extension.
    pub origin: String,
    pub surface: Surface,
    pub name: String,
}

pub fn outside() -> Vec<Watched> {
    let watched = |view: &Arc<View>| {
        let Source::Outside(outside) = &view.source else { return None };
        Some(Watched {
            id: view.id,
            origin: view.origin.clone(),
            surface: outside.surface,
            name: outside.name.clone(),
        })
    };
    views().iter().filter_map(watched).collect()
}

pub fn stop(id: u64) {
    end_views(|view| view.id == id);
}

impl Drop for View {
    fn drop(&mut self) {
        VIEWS_OPEN.fetch_sub(1, Ordering::Relaxed);
        note_change();
    }
}

impl View {
    pub(crate) fn has_ended(&self) -> bool {
        self.has_ended.load(Ordering::Relaxed)
    }

    fn is_of(&self, webview: WebViewId) -> bool {
        matches!(self.source, Source::Tab(tab) if tab == webview)
    }

    pub(crate) fn surface(&self) -> Surface {
        match &self.source {
            Source::Tab(_) => Surface::Tab,
            Source::Outside(outside) => outside.surface,
        }
    }

    /// For what is outside. None if it is gone already.
    pub(crate) fn grabber(&self, most: (u32, u32)) -> Option<Option<Box<dyn Grab>>> {
        match &self.source {
            Source::Tab(_) => Some(None),
            Source::Outside(outside) => (outside.open)(most).map(Some),
        }
    }

    /// The next picture of the tab, if there is one soon. `seen` is the number of the last one.
    pub(crate) fn next(&self, seen: &mut u64) -> Option<Arc<Shot>> {
        let shot = lock(&self.shot);
        let is_old = |(_, count): &mut (_, u64)| *count == *seen && !self.has_ended();
        let waited = self.is_new.wait_timeout_while(shot, LONGEST_LOOK, is_old);
        let (shot, _) = waited.unwrap_or_else(|error| error.into_inner());
        if shot.1 == *seen {
            return None;
        }
        *seen = shot.1;
        shot.0.clone()
    }
}

/// Goes up whenever [`is_captured`] may have another answer.
static CHANGES: AtomicU64 = AtomicU64::new(0);
type Waker = Box<dyn Fn() + Send>;
static WAKER: Mutex<Option<Waker>> = Mutex::new(None);

pub fn changes() -> u64 {
    CHANGES.load(Ordering::Acquire)
}

/// Calls this from any thread when [`changes`] has another answer. It must not do more than wake
/// somebody.
pub fn set_waker(waker: Waker) {
    *lock(&WAKER) = Some(waker);
}

fn note_change() {
    CHANGES.fetch_add(1, Ordering::Release);
    if let Some(waker) = &*lock(&WAKER) {
        waker();
    }
}

/// How long a tab that has gone quiet still counts as playing something.
const PAUSE: Duration = Duration::from_secs(2);
/// When each tab was last heard.
static HEARD: LazyLock<Mutex<HashMap<WebViewId, Instant>>> = LazyLock::new(Mutex::default);

/// Whether this tab plays something, also if it cannot be heard because it is captured.
pub fn is_audible(webview: WebViewId) -> bool {
    lock(&HEARD).get(&webview).is_some_and(|at| at.elapsed() < PAUSE)
}

/// How many taps there are, so that nothing costs anything while there are none.
static CAPTURES: AtomicUsize = AtomicUsize::new(0);
static TAPS: LazyLock<Mutex<HashMap<WebViewId, Vec<Weak<Tap>>>>> = LazyLock::new(Mutex::default);

fn tap_of(webview: WebViewId) -> Option<Arc<Tap>> {
    let taps = lock(&TAPS);
    let mut of_tab = taps.get(&webview)?.iter().filter_map(Weak::upgrade);
    of_tab.find(|tap| !tap.has_ended())
}

/// All sound of one tab, for one page. The tab can be heard again when it is dropped.
pub(crate) struct Tap {
    /// Who has it.
    page: PipelineId,
    origin: String,
    has_ended: AtomicBool,
    sources: Mutex<HashMap<u64, Player>>,
    /// Since when it runs, and how many frames were taken since then.
    clock: Mutex<(Instant, u64)>,
}

/// What plays in the tab.
struct Player {
    rate: u32,
    resampler: Resampler,
    ready: VecDeque<Frame>,
    is_running: bool,
}

impl Drop for Tap {
    fn drop(&mut self) {
        CAPTURES.fetch_sub(1, Ordering::Relaxed);
        note_change();
    }
}

impl Tap {
    fn end(&self) {
        self.has_ended.store(true, Ordering::Relaxed);
        note_change();
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.has_ended.load(Ordering::Relaxed)
    }

    /// What was heard since the last time, but at most a second.
    pub(crate) fn read(&self) -> Vec<Frame> {
        let count = {
            let (since, taken) = &mut *lock(&self.clock);
            let all = (since.elapsed().as_secs_f64() * f64::from(RATE)) as u64;
            let new = all.saturating_sub(*taken);
            *taken = all;
            new.min(u64::from(RATE)) as usize
        };
        let mut mixed = vec![[0.0; 2]; count];
        for source in lock(&self.sources).values_mut().filter(|source| source.is_running) {
            let there = count.min(source.ready.len());
            for (mixed, frame) in mixed.iter_mut().zip(source.ready.drain(..there)) {
                mixed[0] += frame[0];
                mixed[1] += frame[1];
            }
        }
        mixed
    }

    fn push(&self, from: &Tapped, frames: &[Frame]) {
        if from.rate > HIGHEST_RATE {
            return;
        }
        let mut sources = lock(&self.sources);
        let source = sources.entry(from.id).or_insert_with(|| Player {
            rate: from.rate,
            resampler: Resampler::new(from.rate, RATE),
            ready: VecDeque::new(),
            is_running: from.is_running,
        });
        debug_assert_eq!(source.rate, from.rate);
        source.resampler.push(frames, &mut source.ready);
        if source.ready.len() > MOST_WAITING {
            let extra = source.ready.len() - LEFT_WAITING;
            source.ready.drain(..extra);
        }
    }
}

/// A device for the sound of a page. What it plays can also go to a [`Tap`].
pub(crate) struct Tapped {
    device: Box<dyn Output>,
    webview: Option<WebViewId>,
    rate: u32,
    id: u64,
    is_running: bool,
    tap: Weak<Tap>,
    /// When it was last noted that something could be heard.
    noted_at: Option<Instant>,
}

impl Tapped {
    pub(crate) fn new(device: Box<dyn Output>, rate: u32, webview: Option<WebViewId>) -> Self {
        static IDS: AtomicU64 = AtomicU64::new(0);
        let id = IDS.fetch_add(1, Ordering::Relaxed);
        Self { device, webview, rate, id, is_running: false, tap: Weak::new(), noted_at: None }
    }

    fn change(&self, change: impl FnOnce(&mut Player)) {
        if let Some(tap) = self.tap.upgrade()
            && let Some(source) = lock(&tap.sources).get_mut(&self.id)
        {
            change(source);
        }
    }
}

impl Drop for Tapped {
    fn drop(&mut self) {
        if let Some(tap) = self.tap.upgrade() {
            lock(&tap.sources).remove(&self.id);
        }
    }
}

impl Output for Tapped {
    fn room(&mut self) -> Result<usize, Lost> {
        self.device.room()
    }

    fn write(&mut self, frames: &[Frame]) -> Result<(), Lost> {
        if let Some(webview) = self.webview
            && self.noted_at.is_none_or(|at| at.elapsed() > PAUSE / 4)
            && frames.iter().flatten().any(|sample| sample.abs() > QUIET)
        {
            let now = Instant::now();
            self.noted_at = Some(now);
            lock(&HEARD).insert(webview, now);
        }
        if CAPTURES.load(Ordering::Relaxed) > 0
            && let Some(webview) = self.webview
            && let Some(tap) = tap_of(webview)
        {
            self.tap = Arc::downgrade(&tap);
            tap.push(self, frames);
            // The device still says how fast the sound goes.
            return self.device.write(&vec![[0.0; 2]; frames.len()]);
        }
        self.device.write(frames)
    }

    fn delay(&mut self) -> Duration {
        self.device.delay()
    }

    fn start(&mut self) {
        self.is_running = true;
        self.change(|source| source.is_running = true);
        self.device.start();
    }

    fn stop(&mut self) {
        self.is_running = false;
        self.change(|source| source.is_running = false);
        self.device.stop();
    }

    fn clear(&mut self) {
        self.change(|source| source.ready.clear());
        self.device.clear();
    }
}
