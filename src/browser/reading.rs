//! Turns the page of a tab into a book and back, and answers the book. See `crate::reader` for what
//! it shows.

use std::collections::HashSet;
use std::time::Duration;

use sanderling::extensions::Tabs as _;
use sanderling_voice::{Phase, State};
use serde::Deserialize;
use serde_json::{Value, json};
use servo::{JSValue, WebViewId};
use url::Url;

use super::Browser;
use crate::reader::{self, Aloud, EXTRACT, Look, Place, Story};
use crate::settings_page::Question;

const NOTE_FOR: Duration = Duration::from_secs(6);

/// What a page has said when it was asked for its story.
pub(super) struct Answer {
    tab: WebViewId,
    page: Url,
    story: Option<String>,
}

/// What the book asks for.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Wish {
    Get,
    Keep(Place),
    Look(Look),
    Leave,
    Aloud(AloudWish),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AloudWish {
    /// From this part of the story on, or from the title.
    Read(Option<usize>),
    Download,
    Pause,
    Resume,
    Stop,
    Next,
    Previous,
    Speed,
}

/// A book that is read aloud.
pub(super) struct Reader {
    tab: WebViewId,
    page: Url,
    aloud: Aloud,
    /// What the book knows of it.
    told: Option<Value>,
}

impl Browser {
    /// Whether the page can be read as a book, or is one. Nobody knows yet whether it has a story.
    pub(super) fn can_read(&self) -> bool {
        let url = self.tabs.shown_url();
        self.tabs.page().is_some()
            && url.is_some_and(|url| matches!(url.scheme(), "http" | "https"))
    }

    /// Shows the story of the page as a book, or the page again.
    pub(super) fn toggle_reader(&mut self) {
        if !self.can_read() {
            return;
        }
        if self.tabs.reader() == Some(true) {
            return self.leave_reader();
        }
        let (Some(page), Some(url)) = (self.tabs.page(), self.tabs.url()) else {
            return;
        };
        let tab = page.id();
        let (answer, window) = (self.story_answer.clone(), self.window.clone());
        page.evaluate_javascript(format!("({EXTRACT})()"), move |story| {
            let story = match story {
                Ok(JSValue::String(story)) => Some(story),
                _ => None,
            };
            *answer.borrow_mut() = Some(Answer {
                tab,
                page: url,
                story,
            });
            window.request_redraw();
        });
    }

    /// Opens the book once the page has said what is in it.
    pub(super) fn update_reading(&mut self) {
        let Some(answer) = self.story_answer.take() else {
            return;
        };
        // The user has gone on in the meantime.
        let is_here = self.tabs.page().is_some_and(|page| page.id() == answer.tab);
        if !is_here || self.tabs.url().as_ref() != Some(&answer.page) {
            return;
        }
        let Some(story) =
            (answer.story.as_deref()).and_then(|story| Story::read(story, &answer.page))
        else {
            self.show_for(
                NOTE_FOR,
                false,
                "Read Mode found no story on this page.",
                vec!["OK"],
                Vec::new(),
            );
            return;
        };
        let address = reader::address(&answer.page);
        let Some(page) = reader::source(&address) else {
            return;
        };
        let shown = self.shown_books();
        let mut reading = self.shared.reading.borrow_mut();
        reading.keep_only(&shown);
        reading.add(page, story);
        drop(reading);
        // Also in a private window, as it is from there.
        self.tabs.load(address);
        self.focus_address(false);
    }

    /// The pages whose stories are in the tabs of all windows, or one step away.
    fn shown_books(&self) -> HashSet<Url> {
        let windows = self.shared.windows.list();
        let pages = windows.iter().flat_map(|(_, tabs)| tabs.all());
        let urls = pages.flat_map(|page| self.tabs.history_of(page.id()).0);
        urls.filter_map(|url| reader::source(&url)).collect()
    }

    fn leave_reader(&mut self) {
        let Some(page) = self.tabs.shown_url() else {
            return;
        };
        // The page is still there as it was left, if that is not long ago.
        if self.tabs.is_before(&page) {
            self.back();
        } else {
            self.tabs.load(page);
        }
    }

    pub(super) fn answer_reader(&mut self, question: Question) {
        let wish = match Wish::deserialize(&question.content) {
            Ok(wish) => wish,
            Err(error) => return question.answer(json!({ "error": error.to_string() })),
        };
        let tab = self.tabs.get(question.tab);
        let page = tab.and_then(|tab| reader::source(&tab.url()?));
        let Some(page) = page else {
            return question.answer(json!({ "error": "There is no book in this tab." }));
        };
        let answer = match wish {
            Wish::Get => {
                if let Some(reader) = &mut self.book_reader {
                    reader.told = None;
                }
                self.book(&page)
            }
            Wish::Aloud(wish) => {
                self.read_book(question.tab, page, wish);
                Value::Null
            }
            Wish::Keep(place) => {
                if self.keeps_history() {
                    self.shared.reading.borrow_mut().set_place(&page, place);
                }
                Value::Null
            }
            Wish::Look(look) => {
                self.shared.reading.borrow_mut().set_look(look);
                Value::Null
            }
            Wish::Leave => {
                if self
                    .tabs
                    .page()
                    .is_some_and(|page| page.id() == question.tab)
                {
                    self.leave_reader();
                }
                Value::Null
            }
        };
        question.answer(answer);
    }

    fn book(&self, page: &Url) -> Value {
        let reading = self.shared.reading.borrow();
        match reading.story(page) {
            Some(story) => json!({
                "story": story,
                "address": page,
                "look": reading.look(),
                "place": reading.place(page),
                "is_audible": self.shared.voice.is_some() && story.aloud().is_some(),
            }),
            None => json!({ "gone": page }),
        }
    }

    fn read_book(&mut self, tab: WebViewId, page: Url, wish: AloudWish) {
        if let AloudWish::Read(block) = wish {
            let aloud = self
                .shared
                .reading
                .borrow()
                .story(&page)
                .and_then(Story::aloud);
            let Some(aloud) = aloud else { return };
            self.end_book();
            let Some(voice) = &self.shared.voice else {
                return;
            };
            // The bar for selected text belongs to something else.
            self.shared.read_by.set(None);
            self.shared.book_read_by.set(Some(self.id));
            self.choose_voice();
            voice.read(aloud.texts(), aloud.from(block));
            self.book_reader = Some(Reader {
                tab,
                page,
                aloud,
                told: None,
            });
            return self.update_book_reader();
        }
        // Only the book that is read has a say.
        let is_read = self
            .book_reader
            .as_ref()
            .is_some_and(|reader| reader.tab == tab);
        if !is_read || self.shared.book_read_by.get() != Some(self.id) {
            return;
        }
        let Some(voice) = &self.shared.voice else {
            return;
        };
        let paragraph = voice.state().place.map_or(0, |place| place.paragraph);
        match wish {
            AloudWish::Read(_) => {}
            AloudWish::Download => voice.download(),
            AloudWish::Pause => voice.pause(),
            AloudWish::Resume => voice.resume(),
            AloudWish::Stop => voice.stop(),
            AloudWish::Next => voice.go_to(paragraph + 1),
            AloudWish::Previous => voice.go_to(paragraph.saturating_sub(1)),
            AloudWish::Speed => self.change_reading_speed(),
        }
        self.update_book_reader();
    }

    /// Tells the book how far the voice is, and ends the reading when the book has gone.
    pub(super) fn update_book_reader(&mut self) {
        let Some(reader) = &mut self.book_reader else {
            return;
        };
        let is_ours = self.shared.book_read_by.get() == Some(self.id);
        let tab = self.tabs.get(reader.tab);
        let tab = tab.filter(|tab| {
            tab.url().and_then(|url| reader::source(&url)).as_ref() == Some(&reader.page)
        });
        let (Some(tab), Some(voice), true) = (tab, &self.shared.voice, is_ours) else {
            return self.end_book();
        };
        let Some(news) = tell(&voice.state(), &reader.aloud) else {
            return self.end_book();
        };
        if reader.told.as_ref() != Some(&news) {
            tab.evaluate_javascript(format!("window.heard?.({news})"), |_| {});
            reader.told = Some(news);
        }
    }

    /// Ends the reading of a book that this window has started.
    pub(super) fn end_book(&mut self) {
        let Some(reader) = self.book_reader.take() else {
            return;
        };
        if self.shared.book_read_by.get() == Some(self.id) {
            self.shared.book_read_by.set(None);
            if let Some(voice) = &self.shared.voice {
                voice.stop();
            }
        }
        let tab = self.tabs.get(reader.tab);
        if let Some(tab) =
            tab.filter(|tab| tab.url().is_some_and(|url| reader::source(&url).is_some()))
        {
            tab.evaluate_javascript("window.heard?.(null)", |_| {});
        }
    }

    /// The history has forgotten this page.
    pub(super) fn forget_reading(&self, page: &str) {
        if let Ok(page) = Url::parse(page) {
            self.shared.reading.borrow_mut().forget_page(&page);
        }
    }
}

/// What the book shows of the voice. None once nothing is read any more.
fn tell(state: &State, aloud: &Aloud) -> Option<Value> {
    let place = state.place.as_ref();
    let at = place.and_then(|place| aloud.place(place.paragraph, &place.sentence));
    Some(match &state.phase {
        Phase::Idle | Phase::Finished => return None,
        Phase::NeedsDownload { bytes } => {
            json!({ "phase": "needs_download", "size": bytes / 1_000_000 })
        }
        Phase::Downloading { done, total } => {
            json!({ "phase": "downloading", "percent": done * 100 / (*total).max(1) })
        }
        Phase::Preparing => json!({ "phase": "preparing", "at": at, "speed": state.speed }),
        Phase::Speaking => json!({ "phase": "speaking", "at": at, "speed": state.speed }),
        Phase::Paused => json!({ "phase": "paused", "at": at, "speed": state.speed }),
        Phase::Failed(error) => json!({ "phase": "failed", "error": error }),
    })
}
