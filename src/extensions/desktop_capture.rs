//! `chrome.desktopCapture`, and what pages of extensions have as `getDisplayMedia`: the picture of
//! a tab, a window or the screen. The user chooses which each time, or nothing at all.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use sanderling_capture::{Access, Layout, Permission, Picture, Screen, SourceKind};
use sanderling_media::capture::{self, Gone, Grab, Outside, Shot, Source, Surface};
use serde_json::{Value, json};
use servo::{StringRequest, WebViewId};

use super::library::short_name;
use super::permissions::{Question, Wish};
use super::{Extensions, Installed};

/// Before the ID of an extension in its address.
const ORIGIN: &str = "chrome-extension://";

/// What an extension wants to capture.
pub struct CaptureWish {
    /// What it calls this itself.
    number: u64,
    surfaces: Vec<Surface>,
    wants_sound: bool,
    request: StringRequest,
}

/// Something that the user can choose.
pub struct CaptureChoice {
    pub name: String,
    target: Target,
}

enum Target {
    Tab(WebViewId),
    Outside(sanderling_capture::Source),
}

impl CaptureChoice {
    pub fn surface(&self) -> Surface {
        match &self.target {
            Target::Tab(_) => Surface::Tab,
            Target::Outside(source) => surface(source),
        }
    }
}

fn surface(source: &sanderling_capture::Source) -> Surface {
    match source.kind {
        SourceKind::Screen => Surface::Screen,
        SourceKind::Window => Surface::Window,
    }
}

/// Shares the newest picture with the thread of the system.
struct Grabber {
    news: Arc<Mutex<News>>,
    _screen: Screen,
}

#[derive(Default)]
struct News {
    shot: Option<Shot>,
    has_ended: bool,
}

fn lock(news: &Mutex<News>) -> MutexGuard<'_, News> {
    news.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Grabber {
    fn open(id: &str, (width, height): (u32, u32)) -> Option<Self> {
        let news = Arc::<Mutex<News>>::default();
        let (pictures, end) = (news.clone(), news.clone());
        let show = move |picture: Picture| {
            if picture.layout == Layout::Bgra {
                let Picture { width, height, data, .. } = picture;
                lock(&pictures).shot = Some(Shot { width, height, data: data.into() });
            }
        };
        let screen = Screen::open(
            id,
            sanderling_capture::Wish { width, height, frame_rate: 30.0 },
            true,
            show,
            move |_| lock(&end).has_ended = true,
        );
        let screen = screen.inspect_err(|error| eprintln!("sanderling: could not capture: {error}"));
        Some(Self { news, _screen: screen.ok()? })
    }
}

impl Grab for Grabber {
    fn grab(&mut self) -> Result<Option<Shot>, Gone> {
        let mut news = lock(&self.news);
        if news.has_ended { Err(Gone) } else { Ok(news.shot.take()) }
    }
}

/// The screens and windows, if the system lets us see them.
fn sources() -> Vec<sanderling_capture::Source> {
    if sanderling_capture::permission(Access::Screen) == Permission::NotAsked {
        sanderling_capture::ask(Access::Screen, |_| {});
    }
    sanderling_capture::sources(false).unwrap_or_default()
}

impl Extensions {
    /// The number of the first extension that waits for the user to choose, and its name.
    pub fn capture_question(&self) -> Option<(u64, String)> {
        let questions = self.questions.borrow();
        let is_capture = |question: &&Question| matches!(question.wish, Wish::Capture(_));
        let question = questions.iter().find(is_capture)?;
        let installed = self.get(&question.extension_id)?;
        Some((question.id, short_name(&installed.extension.name)))
    }

    /// What there is for it now.
    pub fn capture_choices(&self, id: u64) -> Vec<CaptureChoice> {
        let questions = self.questions.borrow();
        let question = questions.iter().find(|question| question.id == id);
        let Some(Wish::Capture(wish)) = question.map(|question| &question.wish) else {
            return Vec::new();
        };
        let mut choices = Vec::new();
        if wish.surfaces.contains(&Surface::Tab) {
            let active = self.active().map(|tab| tab.id());
            let mut tabs = self.tabs();
            // The one that the user sees first.
            tabs.sort_by_key(|tab| Some(tab.id()) != active);
            choices.extend(tabs.iter().filter(|tab| !capture::is_captured(tab.id())).map(|tab| {
                let title = tab.page_title().filter(|title| !title.trim().is_empty());
                let name = title.or_else(|| Some(tab.url()?.to_string()));
                CaptureChoice { name: name.unwrap_or_default(), target: Target::Tab(tab.id()) }
            }));
        }
        if wish.surfaces.iter().any(|surface| *surface != Surface::Tab) {
            let mut sources = sources();
            sources.retain(|source| wish.surfaces.contains(&surface(source)));
            choices.extend(sources.into_iter().map(|source| CaptureChoice {
                name: source.title.clone(),
                target: Target::Outside(source),
            }));
        }
        choices
    }

    /// The user has chosen, or wants nothing captured.
    pub fn answer_capture(&self, id: u64, choice: Option<CaptureChoice>) {
        let question = {
            let mut questions = self.questions.borrow_mut();
            let index = questions.iter().position(|question| question.id == id);
            index.map(|index| questions.remove(index))
        };
        let Some(Question { extension_id, wish: Wish::Capture(wish), .. }) = question else {
            return;
        };
        let (mut name, mut has_sound) = (String::new(), false);
        if let Some(choice) = choice
            && self.get(&extension_id).is_some()
        {
            let source = match choice.target {
                Target::Tab(tab) => {
                    has_sound = wish.wants_sound;
                    Source::Tab(tab)
                }
                Target::Outside(source) => Source::Outside(Arc::new(Outside {
                    surface: surface(&source),
                    name: choice.name,
                    open: Box::new(move |most| Some(Box::new(Grabber::open(&source.id, most)?))),
                })),
            };
            name = capture::grant(source, format!("{ORIGIN}{extension_id}"));
        }
        let value = json!({ "id": name, "audio": has_sound });
        wish.request.success(json!({ "value": value }).to_string());
    }

    /// The names of extensions that capture a window or the screen now, and what, with a number
    /// for [`capture::stop`].
    pub fn screen_captures(&self) -> Vec<(u64, String, Surface, String)> {
        let captures = capture::outside().into_iter();
        let describe = captures.filter_map(|watched| {
            let installed = self.get(watched.origin.strip_prefix(ORIGIN)?)?;
            let extension = short_name(&installed.extension.name);
            Some((watched.id, extension, watched.surface, watched.name))
        });
        describe.collect()
    }

    /// Asks the user what an extension may capture.
    pub(super) fn ask_for_capture(
        &self,
        installed: &Installed,
        details: &Value,
        request: StringRequest,
    ) {
        let has = |name: &str| {
            let sources = details["sources"].as_array();
            sources.is_some_and(|sources| sources.iter().any(|source| source == name))
        };
        let surfaces = [
            ("tab", Surface::Tab),
            ("window", Surface::Window),
            ("screen", Surface::Screen),
        ];
        let surfaces: Vec<_> =
            surfaces.iter().filter(|(name, _)| has(name)).map(|(_, surface)| *surface).collect();
        if surfaces.is_empty() {
            return request.failure("At least one source type must be specified.".into());
        }
        let mut questions = self.questions.borrow_mut();
        let is_same = |question: &Question| {
            question.extension_id == installed.extension.id
                && matches!(question.wish, Wish::Capture(_))
        };
        if questions.iter().any(is_same) {
            return request.failure("The user is choosing already.".into());
        }
        let id = self.last_question.get() + 1;
        self.last_question.set(id);
        questions.push(Question {
            id,
            extension_id: installed.extension.id.clone(),
            wish: Wish::Capture(CaptureWish {
                number: details["number"].as_u64().unwrap_or(0),
                surfaces,
                wants_sound: has("audio"),
                request,
            }),
            asked_at: Instant::now(),
        });
        self.notifications_changed.set(true);
    }

    /// The extension does not want it any more.
    pub(super) fn cancel_capture(&self, installed: &Installed, number: u64) {
        let is_it = |question: &Question| {
            question.extension_id == installed.extension.id
                && matches!(&question.wish, Wish::Capture(wish) if wish.number == number)
        };
        let id = self.questions.borrow().iter().find(|question| is_it(question)).map(|it| it.id);
        if let Some(id) = id {
            self.answer_capture(id, None);
            self.notifications_changed.set(true);
        }
    }
}
