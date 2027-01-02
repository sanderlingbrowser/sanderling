//! The focus mode: asks about pages that do not seem to fit what the user works on. See
//! `crate::focus` for how that is found out.

use std::time::{Duration, Instant};

use sanderling::extensions::Tabs as _;
use sanderling_focus::Page;
use serde::Deserialize;
use serde_json::{Value, json};
use servo::WebViewId;
use url::Url;

use super::Browser;
use super::bookmark_bar::Choice as MenuChoice;
use crate::focus::{Focus, Verdict, Work};
use crate::focus_page;
use crate::menu::Row;
use crate::overlay::Overlay;
use crate::question::{Choice, FocusAnswer, Question};
use crate::settings_page;
use crate::strip::{self, FocusView};

/// A title often changes while a page builds itself. It waits until that has stayed the same.
const SETTLE: Duration = Duration::from_millis(700);
/// How often what plays on a page is stopped while there is a question on it.
const PAUSE_EVERY: Duration = Duration::from_secs(1);
/// Between two pictures of the bird.
const FRAME: Duration = Duration::from_millis(16);
const LONGEST_TITLE: usize = 90;
const PAUSE: &str = "document.querySelectorAll('video, audio').forEach((film) => film.pause())";
/// Sends what a page says about itself: the title and a description.
const ABOUT: &str = r#"(() => {
  if (self !== top) return;
  const found = document.querySelector('meta[name="description" i], meta[property="og:description" i]');
  const heading = document.querySelector("h1")?.textContent;
  const about = [heading, found?.content].filter(Boolean).join(". ").slice(0, 2000).replace(/\s+/g, " ").trim();
  __sanderlingHost(JSON.stringify([document.title.slice(0, 300), about.slice(0, 400)])).catch(() => {});
})()"#;
/// More than that no honest answer has.
const LONGEST_ANSWER: usize = 20_000;
/// An address with more is that of data.
const LONGEST_ADDRESS: usize = 4_000;
const REFRESH: &str = "window.refresh && window.refresh()";

#[derive(Clone, Copy)]
pub enum FocusChoice {
    Open,
    Break,
    EndBreak,
    End,
}

/// What a window knows about the pages in front.
#[derive(Default)]
pub(super) struct Focusing {
    /// The page in front, and since when it has been like that.
    seen: Option<(WebViewId, Url, String, Instant)>,
    /// The same page, once it has been looked at, and for which revision.
    looked: Option<(WebViewId, Url, String, u64)>,
    /// The pages with a question on them.
    asked: Vec<(WebViewId, Page)>,
    paused_at: Option<Instant>,
    /// What the strip and the page of the mode show.
    shown: Option<FocusView>,
    revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Wish {
    Get,
    Begin(String),
    End,
    Break,
    EndBreak,
    Fetch,
    /// Gets what turns speech into text.
    FetchEar,
    Listen,
    /// Everything is said.
    Finish,
    /// Never mind.
    StopListening,
}

impl Browser {
    fn focus_mode(&self) -> &Focus {
        &self.shared.focus
    }

    pub(super) fn focus_view(&self) -> Option<FocusView> {
        let work = self.focus_mode().work()?;
        let left = work.break_left();
        Some(FocusView {
            minutes: left.map_or(work.lasts() / 60, |left| left.div_ceil(60)),
            is_break: left.is_some(),
        })
    }

    pub(super) fn focus_row(&self) -> Row<MenuChoice> {
        let label = match self.focus_mode().is_on() {
            true => "Focus Mode is on…",
            false => "Focus Mode…",
        };
        let is_possible = self.focus_mode().is_possible();
        Row::new(label, is_possible.then_some(MenuChoice::Focus(FocusChoice::Open)))
    }

    pub(super) fn open_focus_menu(&mut self) {
        let Some(work) = self.focus_mode().work() else { return };
        self.close_popup();
        let choice = |label: &str, choice| Row::new(label, MenuChoice::Focus(choice));
        let rows = vec![
            Row::new(&short(&work.task, 48), None),
            Row::separator(),
            match work.break_left() {
                Some(_) => choice("End the break", FocusChoice::EndBreak),
                None => choice("Take 5 minutes", FocusChoice::Break),
            },
            choice("Change what I work on…", FocusChoice::Open),
            choice("I'm done", FocusChoice::End),
        ];
        let scale = self.window.scale_factor();
        if let Some(area) = self.with_view(|view, _| view.focus_area()) {
            self.open_menu(rows, strip::scaled(area, scale), false);
        }
    }

    pub(super) fn choose_focus(&mut self, choice: FocusChoice) {
        match choice {
            FocusChoice::Open => self.open_focus_page(),
            FocusChoice::Break => self.focus_mode().take_break(),
            FocusChoice::EndBreak => self.focus_mode().end_break(),
            FocusChoice::End => {
                self.focus_mode().end();
                // It says how it went.
                self.open_focus_page();
            }
        }
        self.redraw_strip();
    }

    fn open_focus_page(&mut self) {
        let is_it = |index: &usize| self.tabs.url_at(*index).is_some_and(|url| is_focus_page(&url));
        if let Some(index) = (0..self.tabs.count()).find(is_it) {
            return self.tabs.activate(index);
        }
        let is_free = self.tabs.url().is_none();
        self.go(focus_page::address(), !is_free, true);
    }

    pub(super) fn answer_focus(&mut self, question: settings_page::Question) {
        let focus = self.focus_mode();
        let downloader = || self.servo.network_manager().downloader();
        match Wish::deserialize(&question.content) {
            Ok(Wish::Get) => {}
            Ok(Wish::Begin(task)) => focus.begin(&task, downloader()),
            Ok(Wish::End) => focus.end(),
            Ok(Wish::Break) => focus.take_break(),
            Ok(Wish::EndBreak) => focus.end_break(),
            Ok(Wish::Fetch) => focus.fetch(downloader()),
            Ok(Wish::FetchEar) => self.shared.ear.fetch(downloader()),
            Ok(Wish::Listen) => self.shared.ear.listen(),
            Ok(Wish::Finish) => self.shared.ear.finish(),
            Ok(Wish::StopListening) => self.shared.ear.stop(),
            Err(error) => return question.answer(json!({ "error": error.to_string() })),
        }
        let about = |work: &Work, seconds: u64| -> Value {
            json!({
                "task": work.task,
                "seconds": seconds,
                "break_left": work.break_left(),
                "asked": work.asked,
                "went_back": work.went_back,
            })
        };
        let last = focus.last().map(|(work, ended)| about(&work, ended.saturating_sub(work.since)));
        let state = json!({
            "work": focus.work().map(|work| about(&work, work.lasts())),
            "last": last,
            "model": focus.model(),
            "ear": self.shared.ear.state(),
        });
        question.answer(state);
        self.redraw_strip();
    }

    /// Takes in what was found out about pages, and looks at the one in front.
    pub(super) fn update_focus(&mut self) {
        if !self.focus_mode().is_possible() {
            return;
        }
        let model = self.focus_mode().model();
        let verdicts = self.focus_mode().take_verdicts(|tab| self.tabs.has(tab));
        let revision = self.focus_mode().revision.get();
        if self.focus_mode().model() != model || revision != self.focusing.revision {
            self.focusing.revision = revision;
            for page in self.tabs.all() {
                if page.url().is_some_and(|url| is_focus_page(&url)) {
                    page.evaluate_javascript(REFRESH, |_| {});
                }
            }
        }
        let view = self.focus_view();
        if view != self.focusing.shown {
            self.focusing.shown = view;
            self.redraw_strip();
        }
        for (tab, url, answer) in self.tabs.focus_answers.take() {
            if let Some(page) = page_from(url, &answer) {
                self.focus_mode().look(tab, page);
            }
        }
        self.drop_old_focus_questions();
        for verdict in verdicts.into_iter().filter(|verdict| !verdict.fits) {
            self.ask_about_work(verdict);
        }
    }

    /// A question goes when its page goes, and when the mode ends.
    fn drop_old_focus_questions(&mut self) {
        let mut asked = std::mem::take(&mut self.focusing.asked);
        asked.retain(|(tab, page)| {
            let is_there = self.tabs.url_of(*tab).is_some_and(|url| is_same(&url, &page.url));
            is_there && self.focus_mode().minds(&page.url)
        });
        let count = self.overlays.len();
        self.overlays.retain(|overlay| {
            !overlay.is_about_focus() || asked.iter().any(|(tab, _)| Some(*tab) == overlay.page)
        });
        if self.overlays.len() != count {
            self.window.request_redraw();
        }
        self.focusing.asked = asked;
    }

    fn ask_about_work(&mut self, verdict: Verdict) {
        let Verdict { tab, page, .. } = verdict;
        let is_there = self.tabs.url_of(tab).is_some_and(|url| is_same(&url, &page.url));
        let is_asked = self.focusing.asked.iter().any(|(asked, _)| *asked == tab);
        let Some(work) = self.focus_mode().work() else { return };
        if !is_there || is_asked || !self.focus_mode().minds(&page.url) {
            return;
        }
        self.focus_mode().note_question();
        self.leave_full_screen_for(tab);
        let question = question(&work, &page);
        let (context, room) = (self.context.clone(), self.room());
        let overlay = Overlay::ask(Some(tab), question, context, &mut self.fonts, room);
        self.overlays.push(overlay);
        self.focusing.asked.push((tab, page));
        // If somebody has the figure on, it comes and looks too.
        self.nudge_companion();
        self.focusing.paused_at = None;
        // The keys are for the question now.
        self.focus = None;
        self.window.request_redraw();
    }

    pub(super) fn focus_answered(&mut self, tab: WebViewId, answer: FocusAnswer) {
        let Some(index) = self.focusing.asked.iter().position(|(asked, _)| *asked == tab) else {
            return;
        };
        let (_, page) = self.focusing.asked.remove(index);
        match answer {
            FocusAnswer::Fits => self.focus_mode().allow(page),
            FocusAnswer::Break => self.focus_mode().take_break(),
            FocusAnswer::Back => {
                self.focus_mode().note_return();
                if self.tabs.steps(false).is_some() {
                    self.back();
                } else if self.tabs.count() > 1 {
                    self.close_tabs([self.tabs.active_index()]);
                } else {
                    self.load(focus_page::address());
                }
            }
        }
        self.redraw_strip();
    }

    /// Looks at the page in front once it has settled. Returns when to come again.
    pub(super) fn tick_focus(&mut self) -> Option<Instant> {
        let work = self.focus_mode().work()?;
        let now = Instant::now();
        // For the minutes on the button.
        let whole = match work.break_left() {
            Some(left) => left % 60,
            None => 60 - work.lasts() % 60,
        };
        let mut next = now + Duration::from_secs(whole.max(1));
        if !self.focusing.asked.is_empty() {
            let pauses_at = self.focusing.paused_at.map_or(now, |at| at + PAUSE_EVERY);
            if pauses_at <= now {
                self.focusing.paused_at = Some(now);
                for (tab, _) in &self.focusing.asked {
                    self.tabs.run_for_focus(*tab, PAUSE);
                }
            }
            next = next.min(pauses_at.max(now + PAUSE_EVERY));
            if self.overlays.iter().any(|overlay| overlay.is_moving() && overlay.page == self.tabs.page().map(|page| page.id())) {
                self.window.request_redraw();
                next = next.min(now + FRAME);
            }
        }
        let (Some(page), Some(url)) = (self.tabs.page(), self.tabs.url()) else {
            return Some(next);
        };
        if !self.focus_mode().minds(&url) {
            return Some(next);
        }
        let (tab, title) = (page.id(), self.tabs.title_of(page.id()));
        let is_seen = matches!(&self.focusing.seen, Some((seen, at, name, _))
            if *seen == tab && *at == url && *name == title);
        if !is_seen {
            self.focusing.seen = Some((tab, url.clone(), title.clone(), now));
        }
        let revision = self.focus_mode().revision.get();
        let is_looked_at = matches!(&self.focusing.looked, Some((looked, at, name, of))
            if *looked == tab && *at == url && *name == title && *of == revision);
        if is_looked_at || title.is_empty() {
            return Some(next);
        }
        let settles_at = self.focusing.seen.as_ref().map_or(now, |(.., since)| *since + SETTLE);
        if settles_at > now {
            return Some(next.min(settles_at));
        }
        self.focusing.looked = Some((tab, url, title, revision));
        self.tabs.run_for_focus(tab, ABOUT);
        Some(next)
    }
}

fn is_focus_page(url: &Url) -> bool {
    settings_page::is_own(url) && url.host_str() == Some(focus_page::HOST)
}

/// Whether both lead to the same page. Where it is scrolled to does not count.
fn is_same(one: &Url, other: &Url) -> bool {
    one[..url::Position::AfterQuery] == other[..url::Position::AfterQuery]
}

/// Takes in what a page says. All of it may be made up.
fn page_from(url: Url, answer: &str) -> Option<Page> {
    if answer.len() > LONGEST_ANSWER || url.as_str().len() > LONGEST_ADDRESS {
        return None;
    }
    let (title, about) = serde_json::from_str::<(String, String)>(answer).ok()?;
    Some(Page { url, title: short(&title, 300), about: short(&about, 400) })
}

/// On one line, and without letters that do something to the text around them.
fn short(text: &str, most: usize) -> String {
    let is_fine = |letter: &char| {
        !matches!(letter, '\u{200e}' | '\u{200f}' | '\u{61c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            && (letter.is_whitespace() || !letter.is_control())
    };
    let text: String = text.chars().filter(is_fine).collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text,
    }
}

/// Said in turn, so that it does not sound like a machine.
const TITLES: [&str; 4] = [
    "Is this for your work?",
    "Quick check: part of your work?",
    "A little detour?",
    "Does this help with your work?",
];

fn question(work: &Work, page: &Page) -> Question {
    let site = page.url.host_str().unwrap_or_default();
    let name = match page.title.trim() {
        "" => site.to_owned(),
        title => short(title, LONGEST_TITLE),
    };
    Question {
        title: TITLES[work.asked as usize % TITLES.len()].into(),
        text: format!("You're working on “{}”.\n\nThis looks like something else:\n“{name}” ({site})", short(&work.task, 160)),
        groups: Vec::new(),
        choices: vec![
            ("Back to work", Choice::Focus(FocusAnswer::Back)),
            ("Take 5 minutes", Choice::Focus(FocusAnswer::Break)),
            ("Yes, it's for my work", Choice::Focus(FocusAnswer::Fits)),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_are_short() {
        let page = Page {
            url: Url::parse("https://a.test/b").unwrap(),
            title: "A title\n that goes on ".repeat(30),
            about: String::new(),
        };
        let mut work = Work::default();
        work.task = "An essay".into();
        let question = question(&work, &page);
        assert!(question.text.contains("An essay") && question.text.contains("(a.test)"));
        assert!(question.text.len() < 250 && question.text.matches('\n').count() == 3);
        assert_eq!(short("éé é", 2), "éé…");
        assert_eq!(short("a\u{202e}b\u{7}\n c\u{200f}", 9), "ab c");
    }

    #[test]
    fn answers_of_pages_have_limits() {
        let url = || Url::parse("https://a.test/").unwrap();
        let long = "x".repeat(5000);
        let page = page_from(url(), &format!(r#"["{long}", "{long}"]"#)).unwrap();
        assert!(page.title.chars().count() == 301 && page.about.chars().count() == 401);
        assert!(page_from(url(), &format!(r#"["{}", ""]"#, long.repeat(5))).is_none());
        assert!(page_from(url(), r#"["a"]"#).is_none() && page_from(url(), "").is_none());
        let far = Url::parse(&format!("https://a.test/{long}")).unwrap();
        assert!(page_from(far, r#"["a", "b"]"#).is_none());
    }
}
