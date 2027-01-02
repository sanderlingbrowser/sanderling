//! Asks before a page goes that has something in it that is not saved, such as a form that is half
//! filled in. Pages say so with `beforeunload`, and are only heard if the user has done something with
//! them, or every page could hold on to its visitors.
//!
//! When a page itself leads elsewhere, or is loaded again, the engine notices. It does not when a tab
//! closes or the user goes elsewhere, so the page is asked here.

use std::cell::RefCell;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{AllowOrDenyRequest, EventLoopWaker, JSValue, WebViewId};
use url::Url;

use super::Browser;
use crate::overlay::Overlay;
use crate::question::{Choice, Question};
use crate::tabs::TabId;

/// A page that is busy for longer than this is not waited for.
const PATIENCE: Duration = Duration::from_secs(1);

/// Who wants the same again after this time has read the question, and means it. Sooner, it can be a
/// double click or a key that is held down.
const SECOND_TIME: Duration = Duration::from_millis(600);

const WOULD_LOSE: &str = r#"(() => {
  try {
    if (!navigator.userActivation.hasBeenActive) return false;
    const event = document.createEvent("BeforeUnloadEvent");
    event.initEvent("beforeunload", false, true);
    window.dispatchEvent(event);
    return event.defaultPrevented || event.returnValue !== "";
  } catch {
    return false;
  }
})()"#;

/// What the user wants to do.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Leaving {
    Close(Vec<TabId>),
    Load(TabId, Url),
    /// Back, or forward if it is true.
    Step(TabId, bool),
    Window,
    Restart,
}

struct Wish {
    number: u64,
    what: Leaving,
    /// The pages that have not answered yet.
    waiting: Vec<WebViewId>,
    unsaved: Vec<WebViewId>,
    until: Instant,
    /// When the question came.
    asked_at: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Leavings {
    wishes: Vec<Wish>,
    last: u64,
    answers: Rc<RefCell<Vec<(u64, WebViewId, bool)>>>,
    /// Pages that want to go elsewhere by themselves. They stand still until they hear.
    held: Vec<(u64, WebViewId, AllowOrDenyRequest)>,
}

impl Browser {
    /// Does that, unless a page would lose something and the user wants to stay then. Does it at once
    /// if the question is there already, so that no page can hold on to its tab.
    pub(super) fn leave(&mut self, what: Leaving) {
        if let Some(index) = self
            .leavings
            .wishes
            .iter()
            .position(|wish| wish.what == what)
        {
            let asked_at = self.leavings.wishes[index].asked_at;
            if asked_at.is_some_and(|asked_at| asked_at.elapsed() > SECOND_TIME) {
                let wish = self.leavings.wishes.remove(index);
                self.drop_question(wish.number);
                self.leave_now(wish.what);
            }
            return;
        }
        let pages = match &what {
            Leaving::Close(tabs) => self.tabs.used_pages(Some(tabs)),
            Leaving::Load(tab, _) | Leaving::Step(tab, _) => self.tabs.used_pages(Some(&[*tab])),
            Leaving::Window | Leaving::Restart => self.tabs.used_pages(None),
        };
        if pages.is_empty() {
            return self.leave_now(what);
        }
        self.leavings.last += 1;
        let number = self.leavings.last;
        for page in &pages {
            let id = page.id();
            let answers = self.leavings.answers.clone();
            page.evaluate_javascript(WOULD_LOSE, move |answer| {
                let would_lose = matches!(answer, Ok(JSValue::Boolean(true)));
                answers.borrow_mut().push((number, id, would_lose));
            });
        }
        self.leavings.wishes.push(Wish {
            number,
            what,
            waiting: pages.iter().map(|page| page.id()).collect(),
            unsaved: Vec::new(),
            until: Instant::now() + PATIENCE,
            asked_at: None,
        });
        let waker = self.waker.clone_box();
        thread::spawn(move || {
            thread::sleep(PATIENCE + Duration::from_millis(10));
            waker.wake();
        });
    }

    /// Closes tabs, see [`Self::leave`].
    pub(super) fn close_tabs(&mut self, indices: impl IntoIterator<Item = usize>) {
        let tabs: Vec<_> = (indices.into_iter())
            .filter_map(|index| self.tabs.id_at(index))
            .collect();
        if !tabs.is_empty() {
            self.leave(Leaving::Close(tabs));
        }
    }

    fn leave_now(&mut self, what: Leaving) {
        match what {
            Leaving::Close(tabs) => {
                for tab in tabs.into_iter().rev() {
                    if let Some(index) = self.tabs.index_of(tab) {
                        self.tabs.close(index);
                    }
                }
            }
            // The user may be in another tab by now.
            Leaving::Load(tab, url) => {
                if self.tabs.id_at(self.tabs.active_index()) == Some(tab) {
                    self.load_now(url);
                }
            }
            Leaving::Step(tab, is_forward) => {
                if self.tabs.id_at(self.tabs.active_index()) == Some(tab) {
                    self.step_now(is_forward);
                }
            }
            Leaving::Window => self.is_closing = true,
            Leaving::Restart => self.restart(),
        }
    }

    pub(super) fn update_leaving(&mut self) {
        for (number, page, would_lose) in self.leavings.answers.take() {
            let wish = self
                .leavings
                .wishes
                .iter_mut()
                .find(|wish| wish.number == number);
            if let Some(wish) = wish.filter(|wish| wish.waiting.contains(&page)) {
                wish.waiting.retain(|other| *other != page);
                if would_lose {
                    wish.unsaved.push(page);
                }
            }
        }
        let now = Instant::now();
        let mut index = 0;
        while let Some(wish) = self.leavings.wishes.get_mut(index) {
            wish.unsaved.retain(|page| self.tabs.has(*page));
            let is_known = wish.waiting.is_empty() || wish.until <= now;
            if is_known && wish.unsaved.is_empty() {
                let wish = self.leavings.wishes.remove(index);
                self.drop_question(wish.number);
                self.leave_now(wish.what);
                continue;
            }
            index += 1;
            if is_known && wish.asked_at.is_none() {
                wish.asked_at = Some(now);
                let (number, page) = (wish.number, wish.unsaved[0]);
                let question = question(&wish.what, wish.unsaved.len(), number);
                // The user has to see what the question is about.
                if let Some(tab) = self.tabs.index(page) {
                    self.tabs.activate(tab);
                }
                self.show_question(page, question);
            }
        }

        for (page, request) in self.tabs.unload_requests.take() {
            self.leavings.last += 1;
            let number = self.leavings.last;
            self.leavings.held.push((number, page, request));
            self.show_question(page, text(number, "Leave this page?", 1, "Leave", "Stay"));
        }
        // Dropping the others lets them go.
        self.leavings
            .held
            .retain(|(_, page, _)| self.tabs.has(*page));
    }

    fn show_question(&mut self, page: WebViewId, question: Question) {
        if let Some(page) = self.tabs.page().filter(|it| it.id() == page)
            && self.tabs.is_fullscreen.get()
        {
            page.exit_fullscreen();
        }
        let room = self.room();
        let context = self.context.clone();
        let overlay = Overlay::ask(Some(page), question, context, &mut self.fonts, room);
        self.overlays.push(overlay);
        self.window.request_redraw();
    }

    fn drop_question(&mut self, number: u64) {
        self.overlays
            .retain(|overlay| overlay.leaving() != Some(number));
    }

    /// The user has decided.
    pub(super) fn leaving_answered(&mut self, number: u64, leaves: bool) {
        let held = self
            .leavings
            .held
            .iter()
            .position(|(held, ..)| *held == number);
        if let Some(index) = held {
            let (_, _, request) = self.leavings.held.remove(index);
            return if leaves {
                request.allow()
            } else {
                request.deny()
            };
        }
        let wish = self
            .leavings
            .wishes
            .iter()
            .position(|wish| wish.number == number);
        if let Some(index) = wish {
            let wish = self.leavings.wishes.remove(index);
            if leaves {
                self.leave_now(wish.what);
            }
        }
    }
}

fn question(what: &Leaving, unsaved: usize, number: u64) -> Question {
    let (title, leave, stay) = match what {
        Leaving::Close(tabs) if tabs.len() > 1 => ("Close these tabs?", "Close", "Cancel"),
        Leaving::Close(_) => ("Close this tab?", "Close", "Cancel"),
        Leaving::Load(..) | Leaving::Step(..) => ("Leave this page?", "Leave", "Stay"),
        Leaving::Window => ("Close the window?", "Close", "Cancel"),
        Leaving::Restart => ("Restart now?", "Restart", "Cancel"),
    };
    text(number, title, unsaved, leave, stay)
}

fn text(
    number: u64,
    title: &str,
    unsaved: usize,
    leave: &'static str,
    stay: &'static str,
) -> Question {
    let text = match unsaved {
        1 => "What you have entered on this page may not be saved.".to_owned(),
        count => {
            format!("What you have entered on {count} pages may not be saved. This is one of them.")
        }
    };
    Question {
        title: title.into(),
        text,
        groups: Vec::new(),
        choices: vec![
            (leave, Choice::Leave(number, true)),
            (stay, Choice::Leave(number, false)),
        ],
    }
}
