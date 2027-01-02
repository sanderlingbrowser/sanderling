//! Adding extensions from files, switching them on and off, and removing them, with the questions
//! that this needs. The browser draws these itself, so that no page can answer them.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::PoisonError;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::NAME;
use sanderling::extensions::{Candidate, Icon, Notification, Opener, Staged, Update};
use serde_json::Value;
use servo::{EventLoopWaker, Sites};

use super::Browser;
use super::extension_panels::QUESTION;
use crate::files;
use crate::notices::Wish;

/// The endings of files that can be added.
const ENDINGS: [&str; 2] = ["crx", "zip"];
/// A click right after the question has appeared was meant for something else.
const CALM: Duration = Duration::from_millis(500);
/// The number of the card, among those of the browser's questions. The others are numbers.
const CARD: &str = "extension";

/// A card about an extension.
pub(super) struct Card {
    notification: Rc<Notification>,
    /// What the first button does.
    act: Act,
    since: Instant,
}

enum Act {
    Add(Box<Candidate>),
    /// To a version that wants more.
    Update(Box<Update>),
    /// By its id.
    Remove(String),
    /// The same, for one that was switched off because of what the store says about it.
    RemoveMarked(String),
    /// It only says something.
    Nothing,
}

impl Card {
    fn new(title: String, message: String, icon: Option<Icon>, act: Act) -> Self {
        let buttons: &[&str] = match act {
            Act::Add(_) => &["Add", "Cancel"],
            Act::Update(_) => &["Update", "Not now"],
            Act::Remove(_) => &["Remove", "Cancel"],
            Act::RemoveMarked(_) => &["Remove", "Keep it off"],
            Act::Nothing => &[],
        };
        Self {
            notification: Rc::new(Notification {
                extension_id: QUESTION.into(),
                id: CARD.into(),
                source: NAME.into(),
                title,
                message,
                context: String::new(),
                icon,
                progress: None,
                buttons: buttons.iter().map(|&label| label.to_owned()).collect(),
            }),
            act,
            since: Instant::now(),
        }
    }

    pub(super) fn notification(&self) -> Rc<Notification> {
        self.notification.clone()
    }
}

impl Browser {
    /// Private windows leave nothing behind, so nothing can be added there.
    fn can_change_extensions(&self) -> bool {
        self.data.is_some()
    }

    /// All extensions, for the page about them.
    pub(super) fn extension_list(&self) -> Value {
        self.extensions.list()
    }

    /// Does what the page about extensions asks for: `"add"`, or `turn_on`, `turn_off`, `remove`,
    /// `options` or `forget_programs` with an id. `"look"` and `move_from` are about other browsers,
    /// `"update"` looks for newer versions, and `"store"` opens the Chrome Web Store.
    pub(super) fn extension_wish(&mut self, wish: &Value) {
        if !self.can_change_extensions() {
            return;
        }
        if wish == "add" {
            return self.choose_extension();
        }
        if wish == "store" {
            return self.open_store();
        }
        if wish == "update" {
            if let Some(updater) = &self.shared.extension_updates {
                updater.check();
            }
            return;
        }
        if wish == "look" {
            return self.look_for_extensions();
        }
        if let Some(profile) = wish["move_from"].as_u64() {
            let profile = usize::try_from(profile).unwrap_or(usize::MAX);
            return self.move_extensions(profile, wish["id"].as_str());
        }
        let id = |name: &str| wish[name].as_str().map(str::to_owned);
        if let Some(id) = id("turn_on") {
            self.switch_extension(&id, true);
        } else if let Some(id) = id("turn_off") {
            self.switch_extension(&id, false);
        } else if let Some(id) = id("remove") {
            self.ask_to_remove(&id);
        } else if let Some(id) = id("forget_programs") {
            if let Err(error) = self.extensions.forget_programs(&id) {
                self.say("The choice could not be forgotten", error);
            }
            self.shared.are_settings_stale.set(true);
        } else if let Some((_, Some(page))) =
            id("options").and_then(|id| self.extensions.about(&id))
        {
            self.tabs.open(Some(page), true);
        }
    }

    /// Lets the user choose the file of an extension.
    fn choose_extension(&self) {
        files::open_kind(&self.window, "Extensions", &ENDINGS, self.reader());
    }

    /// Reads a file that is known already. The question follows.
    pub(super) fn open_extension(&self, path: &Path) {
        let (read, path) = (self.reader(), path.to_owned());
        thread::spawn(move || read(path));
    }

    /// Reads a file on another thread, for `update_extensions`.
    fn reader(&self) -> impl FnOnce(PathBuf) + Send + 'static {
        self.opener_for(|opener, path: PathBuf| opener.open(&path))
    }

    /// Has `open` make a candidate on another thread, for `update_extensions`.
    pub(super) fn opener_for<T>(
        &self,
        open: impl FnOnce(&Opener, T) -> Result<Candidate, String> + Send + 'static,
    ) -> impl FnOnce(T) + Send + 'static {
        let opened = self.opened_extensions.clone();
        let (opener, waker) = (self.extensions.opener(), self.waker.clone());
        move |from| {
            let result = open(&opener, from);
            let mut opened = opened.lock().unwrap_or_else(PoisonError::into_inner);
            opened.push(result);
            waker.wake();
        }
    }

    /// Takes in files that have been read, and extensions that have come or gone.
    pub(super) fn update_extensions(&mut self) {
        self.update_moves();
        let opened = std::mem::take(
            &mut *self
                .opened_extensions
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for result in opened {
            let question = result.and_then(|candidate| {
                let question = self.extensions.install_question(&candidate)?;
                Ok((candidate, question))
            });
            match question {
                Ok((candidate, question)) => self.show_card(Card::new(
                    question.title,
                    question.message,
                    question.icon.map(Icon::File),
                    Act::Add(Box::new(candidate)),
                )),
                Err(error) => self.say("The extension was not added", error),
            }
        }
        self.update_updates();
        let changes = self.extensions.changes();
        if std::mem::replace(&mut self.seen_extension_changes, changes) != changes {
            // It may be the page of one that is gone.
            self.close_popup();
            self.shortcuts = self.extensions.shortcuts();
            self.update_buttons();
            self.shared.are_settings_stale.set(true);
            // One that has come may want to know them.
            if self.extensions.wants_bookmarks() {
                self.bookmarks_changed();
            }
        }
    }

    /// Takes in newer versions of extensions. The window in front asks about those that want more.
    fn update_updates(&mut self) {
        let shared = self.shared.clone();
        let Some(updater) = &shared.extension_updates else {
            return;
        };
        updater.help(&self.extensions);
        if updater.take_news() {
            self.shared.are_settings_stale.set(true);
        }
        while let Some((id, mark)) = updater.take_mark() {
            let about = self.extensions.name_and_icon(&id);
            match self.extensions.set_mark(&id, mark) {
                Ok(true) => {
                    let (Some((name, icon)), Some(mark)) = (about, mark) else {
                        continue;
                    };
                    self.store.warnings.push(Card::new(
                        format!("{name} was turned off"),
                        mark.describe().into(),
                        icon.map(Icon::File),
                        Act::RemoveMarked(id),
                    ));
                }
                Ok(false) => {}
                Err(error) => eprintln!("sanderling: updates of extensions: {error}"),
            }
        }
        if self.extension_card.is_none()
            && let Some(warning) = self.store.warnings.pop()
        {
            self.show_card(warning);
        }
        // One question at a time.
        while self.extension_card.is_none()
            && self.shared.windows.current() == self.id
            && let Some(update) = updater.take_update()
        {
            match self.extensions.stage_update(update) {
                Ok(Some(Staged::Asks(question, update))) => self.show_card(Card::new(
                    question.title,
                    question.message,
                    question.icon.map(Icon::File),
                    Act::Update(Box::new(update)),
                )),
                Ok(_) => {}
                Err(error) => eprintln!("sanderling: updates of extensions: {error}"),
            }
        }
    }

    fn switch_extension(&mut self, id: &str, is_on: bool) {
        let result = if is_on {
            self.extensions.turn_on(id)
        } else {
            self.extensions.turn_off(id)
        };
        if let Err(error) = result {
            let what = if is_on { "on" } else { "off" };
            self.say(&format!("The extension could not be turned {what}"), error);
        }
    }

    pub(super) fn turn_off_extension(&mut self, id: &str) {
        self.switch_extension(id, false);
    }

    pub(super) fn remove_extension(&self, id: &str) -> Result<(), String> {
        self.extensions.remove(id, &self.forgetter())
    }

    /// Deletes what the engine has saved for an extension's pages.
    pub(super) fn forgetter(&self) -> impl Fn(&str) -> bool {
        let servo = self.servo.clone();
        move |id| {
            let sites = servo.site_data_manager();
            sites.forget(&Sites::Extension(id.to_owned()))
        }
    }

    pub(super) fn ask_to_remove(&mut self, id: &str) {
        let Some((name, icon)) = self.extensions.name_and_icon(id) else {
            return;
        };
        self.show_card(Card::new(
            format!("Remove {name}?"),
            "Its settings and everything it has saved here are deleted too.".into(),
            icon.map(Icon::File),
            Act::Remove(id.to_owned()),
        ));
    }

    pub(super) fn say(&mut self, title: &str, message: String) {
        self.show_card(Card::new(title.into(), message, None, Act::Nothing));
    }

    pub(super) fn show_card(&mut self, card: Card) {
        self.extension_card = Some(card);
        self.update_notices();
    }

    /// The user has clicked something on the card. Returns false if it is about something else.
    pub(super) fn click_card(&mut self, id: &str, wish: &Wish) -> bool {
        if id != CARD {
            return false;
        }
        let is_calm = |card: &Card| card.since.elapsed() >= CALM;
        let is_answer = matches!(wish, Wish::Button(_) | Wish::Close);
        if !is_answer || !self.extension_card.as_ref().is_some_and(is_calm) {
            return true;
        }
        let card = self.extension_card.take();
        if let (Some(card), Wish::Button(0)) = (card, wish) {
            match card.act {
                Act::Add(candidate) => {
                    if let Err(error) = self.extensions.add_candidate(*candidate) {
                        self.say("The extension was not added", error);
                    }
                }
                Act::Update(update) => {
                    if let Err(error) = self.extensions.accept_update(*update) {
                        self.say("The extension was not updated", error);
                    }
                }
                Act::Remove(id) | Act::RemoveMarked(id) => {
                    if let Err(error) = self.remove_extension(&id) {
                        self.say("The extension could not be removed", error);
                    }
                }
                Act::Nothing => {}
            }
        }
        self.update_notices();
        self.waker.wake();
        true
    }
}
