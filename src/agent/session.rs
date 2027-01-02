//! Does what the agent asks for, one thing after the other.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sanderling::pop_ups::is_press;
use servo::{
    Code, DevicePoint, ImeEvent, InputEvent,
    JSValue, JavaScriptEvaluationError, Key, KeyState, KeyboardEvent, Location, Modifiers,
    MouseButton, MouseButtonAction, MouseButtonEvent, MouseMoveEvent, NamedKey, RenderingContext,
    WebView, WebViewId, WorldDocumentId,
};
use url::Url;

use crate::no_sandbox;
use super::mcp::Content;
use super::pages::Pages;
use super::requests::{self, Outcome, Requests};
use super::tools::{self, Call, Direction, How, Target, To};

/// How long the picture of a page is waited for, and how long until a page is asked again.
const PICTURE_LIMIT: Duration = Duration::from_secs(20);
const PICTURE_PAUSE: Duration = Duration::from_millis(100);
/// How long an element with some name is waited for.
const NAME_LIMIT: Duration = Duration::from_millis(1500);
/// How many numbers are kept for the elements of a page that has not answered in time.
const RESERVED_NUMBERS: u64 = 5000;
/// How many elements with the same name are listed.
const MOST_CANDIDATES: usize = 12;
/// Menus of fewer letters are shown each time.
const SMALL_MENUS: usize = 200;
/// How long a page has to stay as it is before it counts as done, when it has started nothing. The
/// engine says whether it has, so this is only a few turns of its event loop.
const QUIET: Duration = Duration::from_millis(12);
/// How soon a timer of the page has to be due to be waited for.
const TIMERS: Duration = Duration::from_millis(80);
/// The same after typing. Pages often wait for a pause before they search.
const TYPING_TIMERS: Duration = Duration::from_millis(350);
/// How long a page is waited for that only keeps changing, such as one with a film of pictures.
const MOVING_LIMIT: Duration = Duration::from_millis(1500);
/// How long it is waited for once more, if it has asked for something in that time.
const STILL_MOVING_LIMIT: Duration = Duration::from_millis(200);
/// How long a page that has all but its pictures is waited for.
const PICTURES_LIMIT: Duration = Duration::from_secs(1);
/// How long it can take until the browser hears that a page goes elsewhere.
const DEPARTURE_LIMIT: Duration = Duration::from_millis(500);
/// How long to wait for that after opening a page, and after doing something on it.
const OPEN_LIMIT: Duration = Duration::from_secs(20);
const ACT_LIMIT: Duration = Duration::from_secs(6);
/// The longest that a page which is there but never quiet is waited for.
const RESTLESS_LIMIT: Duration = Duration::from_secs(4);
/// How long to leave a page alone that shows nothing yet, before looking again.
const EMPTY_PAUSE: Duration = Duration::from_millis(30);
/// How long a script in a page has for an answer.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);
/// The same for frames, which the page can do without.
const FRAME_LIMIT: Duration = Duration::from_millis(500);
/// How much of a page is given at once, in characters. About 2,500 tokens.
const PART: usize = 10_000;
/// How much of what is new is given after a click.
const NEWS: usize = 4_000;
const LONGEST_VALUE: usize = 20_000;
/// Longer texts are put into a field at once and not typed letter by letter.
const LONGEST_TYPED: usize = 300;
const MOST_FRAMES: usize = 20;
/// In front of the name of a frame in the lines of `page.js`.
const MARK: char = '\0';

/// Lets the browser work for a while, or until it has something to say. Fails when the agent or the
/// person has had enough.
pub trait Turn {
    fn turn(&self, limit: Duration) -> Result<(), String>;
}

pub struct Session<'a> {
    pub pages: Rc<Pages>,
    pub requests: Arc<Requests>,
    pub context: Rc<dyn RenderingContext>,
    pub turn: &'a dyn Turn,
    /// Which document has which elements: the first number, the last, and the document.
    owners: Vec<(u64, u64, WorldDocumentId)>,
    /// What the agent has seen of each tab.
    seen: HashMap<WebViewId, Seen>,
    /// Whether another step comes after this one, so that nobody reads what is on the page.
    is_between: bool,
    /// The document that was last used, until the page has been waited for.
    acted: Cell<Option<WorldDocumentId>>,
    has_input_failed: Cell<bool>,
    /// Whether the agent has typed something since the page was last waited for.
    has_typed: Cell<bool>,
}

struct Seen {
    document: WorldDocumentId,
    /// The lines of the page, and how often each is there.
    lines: Lines,
    /// The menus around it, without numbers.
    menus: Vec<String>,
}

struct Snapshot {
    document: WorldDocumentId,
    title: String,
    url: String,
    lines: Vec<String>,
    /// The line where the menus and the like begin.
    menus: usize,
    hidden: u64,
    /// How far the page is scrolled, how high it is, and how high the window.
    place: [u64; 3],
}

type Answer = Result<Vec<Content>, String>;
type Lines = HashMap<String, usize>;
type Frames = HashMap<String, (WorldDocumentId, Vec<String>)>;

impl<'a> Session<'a> {
    pub fn new(
        pages: Rc<Pages>,
        requests: Arc<Requests>,
        context: Rc<dyn RenderingContext>,
        turn: &'a dyn Turn,
    ) -> Self {
        Self {
            pages,
            requests,
            context,
            turn,
            owners: Vec::new(),
            seen: HashMap::new(),
            is_between: false,
            acted: Cell::default(),
            has_input_failed: Cell::default(),
            has_typed: Cell::default(),
        }
    }

    pub fn call(&mut self, call: Call) -> Answer {
        self.is_between = false;
        let result = match call {
            Call::Steps(steps) => self.steps(steps),
            call => self.perform(call),
        };
        self.with_notes(result)
    }

    fn perform(&mut self, call: Call) -> Answer {
        self.pages.dialog_answer.take();
        self.pages.forget_answers();
        match call {
            Call::Open(open) => self.open(&open.url, open.new_tab),
            Call::Read(read) => self.read(&read),
            Call::Click(click) => {
                self.pages.dialog_answer.replace(click.dialog);
                self.click(&click.element, click.how)
            }
            Call::Fill(fill) => {
                self.pages.dialog_answer.replace(fill.dialog);
                self.fill(&fill.fields, fill.submit)
            }
            Call::Press(press) => {
                self.pages.dialog_answer.replace(press.dialog);
                self.press(&press.key)
            }
            Call::Scroll(scroll) => self.scroll(scroll.to, scroll.element.as_ref()),
            Call::Go(go) => self.go(go.to),
            Call::Tabs(tabs) => self.tabs(&tabs),
            Call::Wait(wait) => self.wait_for(&wait),
            Call::Screenshot(_) => self.screenshot(),
            Call::Evaluate(evaluate) => self.evaluate(evaluate.script),
            Call::Steps(_) => Err("Steps cannot have steps in them.".into()),
        }
    }

    fn steps(&mut self, steps: tools::Steps) -> Answer {
        let steps = steps.parse()?;
        let count = steps.len();
        let mut content = Vec::new();
        for (index, (name, call)) in steps.into_iter().enumerate() {
            self.is_between = index + 1 < count;
            match self.perform(call) {
                Ok(found) => content.extend(found),
                Err(error) => {
                    self.is_between = false;
                    let before = match index {
                        0 => "Nothing was done before it.".to_owned(),
                        1 => "The step before it was done.".to_owned(),
                        _ => format!("The {index} steps before it were done."),
                    };
                    let mut message = format!("Step {} of {count} (`{name}`) failed: {error}\n{before}", index + 1);
                    // What was read on the way, and where this has ended.
                    for found in content.into_iter().chain(self.news("").into_iter().flatten()) {
                        if let Content::Text(text) = found {
                            message.push('\n');
                            message.push_str(text.trim_start());
                        }
                    }
                    return Err(message);
                }
            }
        }
        if count > 1 {
            content.insert(0, Content::Text(format!("All {count} steps were done.")));
        }
        Ok(content)
    }

    /// Adds what else has happened, such as questions that the page has asked.
    fn with_notes(&self, result: Answer) -> Answer {
        let notes = self.pages.notes.take();
        if notes.is_empty() {
            return result;
        }
        let notes: String = (notes.into_iter())
            .map(|note| match note.page_text {
                Some(page_text) => format!("\n- {}\n{}", note.text, fence(&page_text)),
                None => format!("\n- {}", note.text),
            })
            .collect();
        let notes = format!("Also:{notes}");
        match result {
            Ok(mut content) => {
                content.push(Content::Text(notes));
                Ok(content)
            }
            Err(error) => Err(format!("{error}\n{notes}")),
        }
    }

    // Waiting

    /// Returns whether it happened in time.
    fn wait(&self, limit: Duration, mut done: impl FnMut() -> bool) -> Result<bool, String> {
        let end = Instant::now() + limit;
        loop {
            if done() {
                return Ok(true);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            self.turn.turn(left.min(Duration::from_millis(50)))?;
        }
    }

    /// Has `page.js` do something. Returns None if the page is gone or does not answer.
    fn ask(
        &self,
        document: WorldDocumentId,
        command: &str,
        options: Value,
        limit: Duration,
    ) -> Result<Option<Value>, String> {
        let Some(id) = self.pages.send(document, command, options) else {
            return Ok(None);
        };
        let mut answer = None;
        self.wait(limit, || {
            answer = self.pages.take_answer(id);
            answer.is_some() || !self.pages.is_open(document)
        })?;
        Ok(answer)
    }

    /// The same, for what cannot go on without an answer.
    fn demand(&self, document: WorldDocumentId, command: &str, options: Value) -> Result<Value, String> {
        let answer = self.ask(document, command, options, ANSWER_LIMIT)?;
        let answer = answer.ok_or("The page did not answer. It may be busy, or have gone elsewhere. Try again, or `go` to \"reload\".")?;
        match (answer["error"].as_str(), answer["about"].as_str()) {
            (Some(error), Some(about)) => Err(format!("{error}\n{}", fence(about))),
            (Some(error), None) => Err(error.to_owned()),
            (None, _) => Ok(answer),
        }
    }

    fn page(&self) -> Result<WebView, String> {
        let page = self.pages.page();
        let page = page.ok_or("No page is open yet. Use `open` first.")?;
        let tabs = self.pages.tabs.borrow();
        match &tabs[self.pages.active.get()].crash {
            Some(_) if let Some(reason) = no_sandbox::reason() => Err(format!(
                "{}. {}",
                no_sandbox::HEADING,
                no_sandbox::lines(&reason).join(" ")
            )),
            Some(_) => Err("This page crashed. Open it again, or go elsewhere.".into()),
            None => Ok(page),
        }
    }

    fn has_crashed(&self, webview: WebViewId) -> bool {
        let tabs = self.pages.tabs.borrow();
        self.pages
            .index(webview)
            .is_none_or(|index| tabs[index].crash.is_some())
    }

    /// Waits until the page of a tab is there, has what it asked for, and no longer changes.
    fn settle(&self, webview: WebViewId, limit: Duration) -> Result<(), String> {
        let end = Instant::now() + limit;
        let mut restless_end = None;
        let mut moving = Duration::ZERO;
        let mut complete_since = None;
        let timers = if self.has_typed.take() { TYPING_TIMERS } else { TIMERS };
        while Instant::now() < end {
            let is_loading = || {
                let tabs = self.pages.tabs.borrow();
                (self.pages.index(webview)).is_some_and(|index| tabs[index].is_loading)
            };
            let is_there = self.wait(end.saturating_duration_since(Instant::now()).min(RESTLESS_LIMIT), || {
                if self.has_crashed(webview) {
                    return true;
                }
                let has_all = !self.requests.is_waiting(webview) && self.pages.document(webview).is_some();
                if !has_all {
                    complete_since = None;
                    return false;
                }
                // Only pictures are missing then. The page may do more once they are there, though.
                !is_loading() || complete_since.get_or_insert_with(Instant::now).elapsed() > PICTURES_LIMIT
            })?;
            if self.has_crashed(webview) {
                return Ok(());
            }
            let Some(document) = self.pages.document(webview) else {
                continue;
            };
            let restless_end = *restless_end.get_or_insert_with(|| Instant::now() + RESTLESS_LIMIT);
            let changes = self.requests.changes();
            let limit = MOVING_LIMIT.saturating_sub(moving).max(STILL_MOVING_LIMIT);
            let limit = restless_end.saturating_duration_since(Instant::now()).min(limit);
            let options = json!({
                "time": QUIET.as_millis(),
                "timers": timers.as_millis(),
                "limit": limit.as_millis(),
            });
            let asked = Instant::now();
            let answer = self.ask(document, "quiet", options, limit + TIMERS)?;
            // It has so much to do that it does not get to answer.
            let is_silent = answer.is_none();
            let answer = answer.unwrap_or_default();
            if answer["isQuiet"] != true && answer["isLeaving"] != true {
                moving += asked.elapsed();
            }
            if answer["isLeaving"] == true && Instant::now() < restless_end {
                self.wait(DEPARTURE_LIMIT, || {
                    self.requests.is_waiting(webview)
                        || self.requests.changes() != changes
                        || is_loading()
                        || self.pages.document(webview) != Some(document)
                })?;
                continue;
            }
            let is_done =
                answer["isQuiet"] == true && is_there && self.requests.changes() == changes;
            // What else it waits for has had its time. Often it is something that counts visitors.
            let is_done = is_done
                || answer["isQuiet"] == true && !is_there && !self.requests.is_waiting_for_page(webview);
            if is_done && answer["isEmpty"] != true {
                let acted = self.acted.take().filter(|acted| *acted != document && self.pages.is_open(*acted));
                let Some(frame) = acted else {
                    return Ok(());
                };
                // What was used is in a frame, which this one knows nothing of.
                let limit = limit.min(FRAME_LIMIT);
                let options = json!({
                    "time": QUIET.as_millis(),
                    "timers": timers.as_millis(),
                    "limit": limit.as_millis(),
                });
                self.ask(frame, "quiet", options, limit + TIMERS)?;
                self.wait(QUIET, || self.requests.changes() != changes)?;
                continue;
            }
            let is_moving = (answer["isQuiet"] == false || is_silent && is_there && moving >= MOVING_LIMIT)
                && self.requests.changes() == changes;
            if (is_moving || Instant::now() >= restless_end)
                && self.pages.is_open(document)
                && !self.requests.is_waiting_for_page(webview)
            {
                return Ok(());
            }
            if is_done {
                // Its scripts may still be at work on the first thing to show.
                self.wait(EMPTY_PAUSE, || false)?;
            }
        }
        Ok(())
    }

    // Reading

    fn snapshot(&mut self, webview: WebViewId, links: bool) -> Result<Snapshot, String> {
        let mut tries = 0;
        let (document, top) = loop {
            let document = self.pages.document(webview);
            let document = document.ok_or("This page has nothing that can be read yet. `wait` a moment, or take a `screenshot`.")?;
            if let Some(top) = self.read_document(document, links, ANSWER_LIMIT)? {
                break (document, top);
            }
            tries += 1;
            if self.pages.is_open(document) || tries == 3 {
                return Err("The page did not answer. It may be busy. `wait` a moment and `read` again.".into());
            }
            // The page went elsewhere in the meantime.
            self.settle(webview, ACT_LIMIT)?;
        };
        let mut snapshot = Snapshot {
            document,
            title: text(&top["title"]),
            url: text(&top["url"]),
            lines: Vec::new(),
            menus: 0,
            hidden: top["hidden"].as_u64().unwrap_or_default(),
            place: ["scrolled", "height", "window"].map(|key| top[key].as_u64().unwrap_or_default()),
        };
        let lines = |part: &str| -> Vec<String> {
            let lines = top[part].as_array().into_iter().flatten();
            lines.map(text).collect()
        };
        let (main, around) = (lines("main"), lines("around"));
        let has_frames = main.iter().chain(&around).any(|line| line.starts_with(MARK));
        let frames = if has_frames { self.frames(webview)? } else { Frames::new() };
        let mut left = MOST_FRAMES;
        let has_main = !main.is_empty();
        self.add(&mut snapshot, main, &frames, links, &mut left)?;
        snapshot.menus = snapshot.lines.len();
        if has_main && !around.is_empty() {
            snapshot.lines.push("--- menus and the like ---".into());
        }
        self.add(&mut snapshot, around, &frames, links, &mut left)?;
        Ok(snapshot)
    }

    fn read_document(&mut self, document: WorldDocumentId, links: bool, limit: Duration) -> Result<Option<Value>, String> {
        self.ask_with_numbers(document, "read", json!({ "links": links }), limit)
    }

    /// The same as `ask`, for what may give numbers to elements.
    fn ask_with_numbers(
        &mut self,
        document: WorldDocumentId,
        command: &str,
        options: Value,
        limit: Duration,
    ) -> Result<Option<Value>, String> {
        let first = self.pages.next_element.get();
        let answer = self.ask(document, command, options, limit)?;
        if answer.is_none() {
            // It may still do it later, and must not use the numbers of another page then.
            self.pages.next_element.set(self.pages.next_element.get().max(first + RESERVED_NUMBERS));
        }
        let next = self.pages.next_element.get();
        if next > first {
            self.owners.push((first, next - 1, document));
        }
        Ok(answer)
    }

    /// The documents of a tab by the names of their frames, with the names of the frames in each.
    fn frames(&self, webview: WebViewId) -> Result<Frames, String> {
        let mut waiting: Vec<_> = (self.pages.documents(webview).into_iter())
            .filter_map(|document| Some((document, self.pages.send(document, "where", json!({}))?)))
            .collect();
        let mut frames = Frames::new();
        self.wait(FRAME_LIMIT, || {
            waiting.retain(|(document, id)| {
                let Some(answer) = self.pages.take_answer(*id) else {
                    return self.pages.is_open(*document);
                };
                let inside = answer["inside"].as_array().into_iter().flatten();
                frames.insert(text(&answer["name"]), (*document, inside.map(text).collect()));
                false
            });
            waiting.is_empty()
        })?;
        Ok(frames)
    }

    /// Adds lines, with those of frames where they belong.
    fn add(
        &mut self,
        snapshot: &mut Snapshot,
        lines: Vec<String>,
        frames: &Frames,
        links: bool,
        left: &mut usize,
    ) -> Result<(), String> {
        for line in lines {
            let Some(name) = line.strip_prefix(MARK) else {
                // The browser's own lines start like this.
                snapshot.lines.push(match line.strip_prefix("---") {
                    Some(rest) => format!("- - -{rest}"),
                    None => line,
                });
                continue;
            };
            let Some((document, _)) = frames.get(name).filter(|_| *left > 0) else {
                continue;
            };
            let document = *document;
            *left -= 1;
            let Some(frame) = self.read_document(document, links, FRAME_LIMIT)? else {
                continue;
            };
            snapshot.hidden += frame["hidden"].as_u64().unwrap_or_default();
            let inner: Vec<String> = ["main", "around"]
                .iter()
                .flat_map(|part| frame[part].as_array().into_iter().flatten())
                .map(text)
                .collect();
            if inner.is_empty() {
                continue;
            }
            let host = Url::parse(&text(&frame["url"]))
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned));
            snapshot.lines.push(match host {
                Some(host) => format!("--- frame from {host} ---"),
                None => "--- frame ---".into(),
            });
            self.add(snapshot, inner, frames, links, left)?;
            snapshot.lines.push("--- end of the frame ---".into());
        }
        Ok(())
    }

    fn read(&mut self, wanted: &tools::Read) -> Answer {
        let webview = self.page()?.id();
        let snapshot = self.snapshot(webview, wanted.links)?;
        let outcome = self.requests.take_outcome(webview);
        if let Some(words) = &wanted.find {
            let words = words.to_lowercase();
            let is_found: Vec<bool> = (snapshot.lines.iter())
                .map(|line| line.to_lowercase().contains(&words))
                .collect();
            let count = is_found.iter().filter(|is_found| **is_found).count();
            if count == 0 {
                return Ok(vec![Content::Text(format!("No line has that text. The page has {} lines.", snapshot.lines.len()))]);
            }
            let is_near = |index: usize| {
                is_found[index.saturating_sub(1)..(index + 2).min(is_found.len())].contains(&true)
            };
            let mut found = String::new();
            let mut last = None;
            for (index, line) in snapshot.lines.iter().enumerate().filter(|(index, _)| is_near(*index)) {
                if last.is_some_and(|last| last + 1 < index) {
                    found.push_str("…\n");
                }
                last = Some(index);
                found.push_str(line);
                found.push('\n');
            }
            let (found, is_cut) = cut(&found, PART);
            let more = if is_cut { " Only the first of them are here." } else { "" };
            return Ok(vec![Content::Text(format!(
                "{count} lines have that text.{more}\n{}",
                fence(found)
            ))]);
        }
        let part = wanted.part.unwrap_or(1).max(1);
        Ok(vec![Content::Text(self.show(webview, snapshot, part, outcome, false))])
    }

    /// One part of a page, with what there is to know about it. `is_new` is for a page that the agent
    /// has not asked to read, where the menus can be left out if they are those of the page before.
    fn show(
        &mut self,
        webview: WebViewId,
        mut snapshot: Snapshot,
        part: usize,
        outcome: Option<Outcome>,
        is_new: bool,
    ) -> String {
        let menus = snapshot.lines[snapshot.menus..].iter();
        let menus: Vec<String> = menus.map(|line| without_numbers(line)).collect();
        let is_known = is_new
            && snapshot.menus > 0
            && menus.iter().map(String::len).sum::<usize>() > SMALL_MENUS
            && self.seen.get(&webview).is_some_and(|seen| seen.menus == menus);
        let lines = count_lines(&snapshot.lines);
        if is_known {
            snapshot.lines.truncate(snapshot.menus);
        }
        let seen = Seen { document: snapshot.document, lines, menus };
        let parts = split(&snapshot.lines, PART);
        let count = parts.len();
        let mut result = String::new();
        match outcome {
            Some(Outcome::Status(status)) if status >= 400 => {
                result.push_str(&format!("The site answered with the error {status}.\n"));
            }
            Some(Outcome::Failed(error)) => {
                result.push_str(&format!("The page could not be loaded:\n{}\n", fence(&error)));
            }
            _ => {}
        }
        let Some(lines) = parts.get(part - 1) else {
            return format!("The page has only {count} parts now.");
        };
        let title = format!("{}\n{}\n\n", snapshot.title, snapshot.url);
        result.push_str(&fence(&(title + &lines.join("\n"))));
        if count > 1 {
            result.push_str(&format!("\nThis is part {part} of {count}. `read` has the others, or finds a text in all of them."));
        }
        if is_known {
            result.push_str("\nThe menus around it are the same as on the page before. `read` shows them.");
        }
        if lines.is_empty() {
            result.push_str("\nThere is no text on the page. A `screenshot` shows what there is.");
        }
        let [scrolled, height, window] = snapshot.place;
        if part == count && height > scrolled + window * 3 / 2 && scrolled > 0 {
            result.push_str("\nThe page goes on below what is in view.");
        }
        if snapshot.hidden > 0 {
            result.push_str(&format!(
                "\n{} pieces of text that people cannot see on this page were left out.",
                snapshot.hidden
            ));
        }
        self.seen.insert(webview, seen);
        result
    }

    /// What has changed on the page after the agent did something.
    fn news(&mut self, first: &str) -> Answer {
        let Ok(page) = self.page() else {
            if self.is_between {
                self.page()?;
            }
            return Ok(vec![Content::Text(format!("{first} No tab is open now."))]);
        };
        let webview = page.id();
        self.settle(webview, ACT_LIMIT)?;
        self.page()?;
        if self.is_between {
            return self.pass(webview);
        }
        let snapshot = self.snapshot(webview, false)?;
        let is_same = self.seen.get(&webview).is_some_and(|seen| seen.document == snapshot.document);
        if !is_same {
            // It is another page, so that all of it is new.
            let outcome = self.requests.take_outcome(webview);
            let shown = self.show(webview, snapshot, 1, outcome, true);
            return Ok(vec![Content::Text(format!("{first} This is another page now.\n{shown}"))]);
        }
        // What is left of this at the end is gone from the page.
        let mut seen = self.seen.get(&webview).map(|seen| seen.lines.clone()).unwrap_or_default();
        let mut new = Vec::new();
        for line in &snapshot.lines {
            match seen.get_mut(line) {
                Some(count @ 1..) => *count -= 1,
                _ if line.starts_with("---") => {}
                _ => new.push(line.as_str()),
            }
        }
        let gone: usize = seen.values().sum();
        let result = if new.is_empty() {
            match gone {
                0 => format!("{first} The text of the page is the same as before."),
                _ => format!("{first} {gone} lines are gone from the page, and none are new."),
            }
        } else {
            let new = new.join("\n");
            let (new, is_cut) = cut(&new, NEWS);
            let more = if is_cut { "\nThere is more. `read` has all of it." } else { "" };
            format!("{first} New on the page:\n{}{more}", fence(new))
        };
        let late = if self.requests.is_waiting_for_page(webview) {
            "\nAnother page is still loading. `wait` for it."
        } else {
            ""
        };
        let result = result + late;
        if let Some(seen) = self.seen.get_mut(&webview) {
            seen.lines = count_lines(&snapshot.lines);
        }
        Ok(vec![Content::Text(result)])
    }

    /// Goes on to the next step, unless the page is not what the agent has expected.
    fn pass(&self, webview: WebViewId) -> Answer {
        match self.requests.take_outcome(webview) {
            Some(Outcome::Status(status)) if status >= 400 => {
                Err(format!("The site answered with the error {status}."))
            }
            Some(Outcome::Failed(error)) => Err(format!("The page could not be loaded:\n{}", fence(&error))),
            _ => Ok(Vec::new()),
        }
    }

    // Going to pages

    fn open(&mut self, address: &str, new_tab: bool) -> Answer {
        let url = parse(address)?;
        self.requests.choose(&url);
        let page = self.page().ok().filter(|_| !new_tab);
        let webview = match page {
            Some(page) => {
                let is_same_page = page.url().is_some_and(|before| {
                    url.fragment().is_some()
                        && before[..url::Position::AfterQuery] == url[..url::Position::AfterQuery]
                });
                self.requests.take_outcome(page.id());
                if !is_same_page {
                    self.pages.forget(page.id());
                }
                page.load(url);
                page.id()
            }
            None => {
                let crashed = (!new_tab && self.pages.page().is_some()).then(|| self.pages.active.get());
                self.pages.open(url);
                if let Some(crashed) = crashed {
                    self.pages.close(crashed);
                }
                self.pages.page().ok_or("The tab did not open.")?.id()
            }
        };
        self.arrive(webview)
    }

    fn arrive(&mut self, webview: WebViewId) -> Answer {
        self.settle(webview, OPEN_LIMIT)?;
        self.page()?;
        if self.is_between && self.pages.document(webview).is_some() {
            return self.pass(webview);
        }
        let outcome = self.requests.take_outcome(webview);
        if self.pages.document(webview).is_none() {
            return Err(match outcome {
                Some(Outcome::Failed(error)) => format!("The page could not be loaded:\n{}", fence(&error)),
                _ => "The page did not load in time. It may still do. `wait` a moment and `read` then.".into(),
            });
        }
        let snapshot = self.snapshot(webview, false)?;
        Ok(vec![Content::Text(self.show(webview, snapshot, 1, outcome, true))])
    }

    fn go(&mut self, to: Direction) -> Answer {
        let page = self.page()?;
        match to {
            Direction::Back if !page.can_go_back() => return Err("There is no page to go back to.".into()),
            Direction::Forward if !page.can_go_forward() => return Err("There is no page to go forward to.".into()),
            _ => {}
        }
        let before = self.pages.document(page.id());
        match to {
            Direction::Back => {
                page.go_back(1);
            }
            Direction::Forward => {
                page.go_forward(1);
            }
            Direction::Reload => page.reload(),
        }
        // Steps within a page keep the document.
        self.wait(Duration::from_millis(500), || {
            self.pages.document(page.id()) != before || self.requests.is_waiting(page.id())
        })?;
        self.arrive(page.id())
    }

    fn tabs(&mut self, wanted: &tools::Tabs) -> Answer {
        let count = self.pages.tabs.borrow().len();
        for number in [wanted.close, wanted.switch_to].into_iter().flatten() {
            if number == 0 || number > count {
                return Err(format!("There is no tab {number}. There are {count}."));
            }
        }
        if let Some(number) = wanted.switch_to {
            self.pages.activate(number - 1);
        }
        if let Some(number) = wanted.close {
            self.pages.close(number - 1);
        }
        let tabs = self.pages.tabs.borrow();
        let list: Vec<String> = tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let title: String = tab.webview.page_title().unwrap_or_default().chars().take(100).collect();
                let url = tab.webview.url().map(String::from).unwrap_or_default();
                let is_active = if index == self.pages.active.get() { " (current)" } else { "" };
                format!("{}{is_active}: {} {url}", index + 1, title.replace('\n', " "))
            })
            .collect();
        Ok(vec![Content::Text(if list.is_empty() {
            "No tab is open.".into()
        } else {
            fence(&list.join("\n"))
        })])
    }

    fn wait_for(&mut self, wanted: &tools::Wait) -> Answer {
        let page = self.page()?;
        let seconds = wanted.seconds.unwrap_or(10.0).clamp(0.0, 60.0);
        let limit = Duration::from_secs_f64(seconds);
        let Some(words) = &wanted.text else {
            self.wait(limit, || false)?;
            return self.news("Waited.");
        };
        let end = Instant::now() + limit;
        loop {
            let mut is_there = false;
            for document in self.pages.documents(page.id()) {
                let answer = self.ask(document, "contains", json!({ "text": words }), Duration::from_secs(1))?;
                is_there |= answer.is_some_and(|answer| answer["found"] == true);
            }
            if is_there != wanted.gone {
                return self.news(if wanted.gone { "The text is gone." } else { "The text is there." });
            }
            if Instant::now() >= end {
                let state = if wanted.gone { "still there" } else { "not there" };
                return Err(format!("After {seconds} seconds the text is {state}."));
            }
            self.wait(Duration::from_millis(30), || false)?;
        }
    }

    // Acting on pages

    /// The number of an element. Looks for a name in all frames of the page, and for a moment longer
    /// if it is not there yet.
    fn resolve(&mut self, target: &Target, is_field: bool) -> Result<u64, String> {
        let name = match target {
            Target::Number(number) => return Ok(*number),
            Target::Name(name) => name,
        };
        let end = Instant::now() + NAME_LIMIT;
        loop {
            let webview = self.page()?.id();
            let (mut same, mut similar) = (Vec::new(), Vec::new());
            let mut has_answer = false;
            for document in self.pages.documents(webview) {
                let options = json!({ "name": name, "isField": is_field });
                let is_top = self.pages.document(webview) == Some(document);
                let limit = if is_top { ANSWER_LIMIT } else { FRAME_LIMIT };
                let answer = self.ask_with_numbers(document, "look", options, limit)?;
                has_answer |= is_top && answer.is_some();
                let answer = answer.unwrap_or_default();
                for (key, list) in [("same", &mut same), ("similar", &mut similar)] {
                    list.extend(answer[key].as_array().into_iter().flatten().cloned());
                }
            }
            let mut found = if same.is_empty() { similar } else { same };
            let best = found.iter().map(|one| one["rank"].as_u64()).min();
            found.retain(|one| Some(one["rank"].as_u64()) == best);
            if let Some(first) = found.first() {
                // Pages often link to the same place twice, with a picture and with words.
                let leads = &first["leads"];
                let is_one = leads != "" && found.iter().all(|one| one["leads"] == *leads);
                if found.len() == 1 || is_one {
                    return first["ref"].as_u64().ok_or_else(|| "The page gave no number.".into());
                }
                let list: Vec<String> = found.iter().take(MOST_CANDIDATES).map(|one| text(&one["text"])).collect();
                return Err(format!(
                    "More than one element has the name {name:?}. Use a number:\n{}",
                    fence(&list.join("\n"))
                ));
            }
            if Instant::now() >= end && !has_answer {
                return Err("The page did not answer. It may be busy, or have gone elsewhere. `read` it again.".into());
            }
            if Instant::now() >= end {
                let kind = if is_field { "field" } else { "element" };
                return Err(format!("There is no {kind} with the name {name:?} on the page."));
            }
            self.wait(Duration::from_millis(50), || false)?;
        }
    }

    /// The document that has an element. Its tab becomes the current one.
    fn owner(&self, element: u64) -> Result<WorldDocumentId, String> {
        let owner = self.owners.iter().rev().find(|(first, last, _)| (*first..=*last).contains(&element));
        let owner = owner.ok_or("There is no element with this number. The numbers are behind the elements, as in `[Sign in](12)`.")?.2;
        let webview = self.pages.webview_of(owner);
        let webview = webview.ok_or("This element was on a page that is gone. Use the numbers of the current page.")?;
        if let Some(index) = self.pages.index(webview) {
            self.pages.activate(index);
        }
        self.acted.set(Some(owner));
        Ok(owner)
    }

    /// Where to click on an element, on the screen. None if it has been clicked already.
    fn locate(&self, document: WorldDocumentId, element: u64) -> Result<Option<DevicePoint>, String> {
        let webview = self.page()?.id();
        let mut outer = Vec::new();
        if self.pages.document(webview) != Some(document) {
            const GONE: &str = "The frame of this element is gone.";
            let frames = self.frames(webview)?;
            let mut inner = frames.iter().find(|(_, (frame, _))| *frame == document).ok_or(GONE)?;
            while Some(inner.1.0) != self.pages.document(webview) {
                let parent = frames.iter().find(|(_, (_, inside))| inside.contains(inner.0));
                let parent = parent.filter(|_| outer.len() < MOST_FRAMES).ok_or(GONE)?;
                outer.insert(0, (parent.1.0, inner.0.clone()));
                inner = parent;
            }
        }
        let offset = || -> Result<(f64, f64), String> {
            let mut offset = (0.0, 0.0);
            for (parent, name) in &outer {
                let place = self.demand(*parent, "frame", json!({ "name": name }))?;
                offset.0 += place["x"].as_f64().unwrap_or_default();
                offset.1 += place["y"].as_f64().unwrap_or_default();
            }
            Ok(offset)
        };
        // Brings the frames into view.
        offset()?;
        let place = self.demand(document, "point", json!({ "ref": element }))?;
        if place["done"] == true {
            return Ok(None);
        }
        let offset = offset()?;
        let scale = f64::from(self.pages.scale());
        let on_screen = |key: &str, offset: f64| ((place[key].as_f64().unwrap_or_default() + offset) * scale) as f32;
        Ok(Some(DevicePoint::new(on_screen("x", offset.0), on_screen("y", offset.1))))
    }

    fn send(&self, page: &WebView, events: Vec<InputEvent>) -> Result<(), String> {
        let before = self.pages.handled_inputs.get();
        let count = events.len();
        for event in events {
            let is_down = is_press(&event);
            let id = page.notify_input_event(event);
            if let Some(is_down) = is_down {
                self.pages.note_input(id, is_down);
            }
        }
        // A page that is busy or gone takes no more of them.
        let limit = Duration::from_millis(if self.has_input_failed.get() { 200 } else { 2000 });
        let id = page.id();
        let is_done = self.wait(limit, || {
            self.pages.handled_inputs.get() >= before + count || self.has_crashed(id)
        })?;
        self.has_input_failed.set(!is_done);
        Ok(())
    }

    fn mouse(&self, point: DevicePoint, how: How) -> Result<(), String> {
        let page = self.page()?;
        // What is clicked is what has been drawn.
        self.draw(&page);
        let mut events = vec![InputEvent::MouseMove(MouseMoveEvent::new(point.into()))];
        let (button, count) = match how {
            How::Hover => (MouseButton::Primary, 0),
            How::Click => (MouseButton::Primary, 1),
            How::Double => (MouseButton::Primary, 2),
            How::Right => (MouseButton::Secondary, 1),
        };
        for _ in 0..count {
            for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
                events.push(InputEvent::MouseButton(MouseButtonEvent::new(action, button, point.into())));
            }
        }
        self.send(&page, events)
    }

    fn click(&mut self, element: &Target, how: How) -> Answer {
        let element = self.resolve(element, false)?;
        let document = self.owner(element)?;
        // Some are clicked by the script that looks for them. The others get their own chance.
        if how != How::Hover {
            self.pages.gate.borrow_mut().acted();
        }
        if let Some(point) = self.locate(document, element)? {
            self.pages.gate.borrow_mut().clear();
            self.mouse(point, how)?;
        }
        self.news(if how == How::Hover { "Done." } else { "Clicked." })
    }

    fn fill(&mut self, fields: &[tools::Field], submit: bool) -> Answer {
        let mut problems = Vec::new();
        for (index, field) in fields.iter().enumerate() {
            let element = self.resolve(&field.element, true);
            if let Err(problem) = element.and_then(|element| self.fill_one(element, &field.value)) {
                if fields.len() == 1 {
                    return Err(problem);
                }
                problems.push(format!("Field {}: {problem}", index + 1));
            }
        }
        if !problems.is_empty() {
            return Err(format!("Not everything could be filled in, and nothing was submitted.\n{}", problems.join("\n")));
        }
        if submit {
            let page = self.page()?;
            self.send(&page, key_events(&Key::Named(NamedKey::Enter), Modifiers::empty()))?;
        }
        self.news(if submit { "Filled in and submitted." } else { "Filled in." })
    }

    fn fill_one(&self, element: u64, value: &Value) -> Result<(), String> {
        let document = self.owner(element)?;
        self.has_typed.set(true);
        let options = json!({ "ref": element, "value": value });
        let answer = self.demand(document, "set", options)?;
        if answer["done"] == true {
            return Ok(());
        }
        // As a person would, so that the page notices.
        let point = self.locate(document, element)?;
        if let Some(point) = point {
            self.mouse(point, How::Click)?;
        }
        if answer["click"] == true {
            return Ok(());
        }
        let value = match value {
            Value::String(value) => value.replace("\r\n", "\n"),
            other => other.to_string(),
        };
        let page = self.page()?;
        let selected = self.demand(document, "selectAll", json!({ "ref": element }))?;
        if let Some(point) = point
            && selected["hasMoved"] == true
        {
            // The page answers this behind what it says about the focus, which has to be known
            // before the first key.
            self.mouse(point, How::Hover)?;
        }
        if selected["holds"] == true {
            self.send(&page, key_events(&Key::Named(NamedKey::Backspace), Modifiers::empty()))?;
        }
        if value.is_empty() {
            return Ok(());
        }
        if value.chars().count() > LONGEST_TYPED {
            self.send(&page, vec![InputEvent::Ime(ImeEvent::Commit(value.clone()))])?;
        } else {
            let events = value.chars().flat_map(|letter| match letter {
                // Enter alone sends the message in many chats.
                '\n' => key_events(&Key::Named(NamedKey::Enter), Modifiers::SHIFT),
                _ => key_events(&Key::Character(letter.to_string()), Modifiers::empty()),
            });
            self.send(&page, events.collect())?;
        }
        let Some(holds) = self.ask(document, "holds", json!({ "ref": element }), ANSWER_LIMIT)? else {
            // The page went on by itself.
            return Ok(());
        };
        match holds["value"].as_str() {
            Some("") => Err("The field took no text. Something on the page may keep it from being filled in.".into()),
            _ => Ok(()),
        }
    }

    fn press(&mut self, key: &str) -> Answer {
        let (key, modifiers) = parse_key(key)?;
        let page = self.page()?;
        self.draw(&page);
        self.has_typed.set(true);
        self.send(&page, key_events(&key, modifiers))?;
        self.news("Pressed.")
    }

    fn scroll(&mut self, to: To, element: Option<&Target>) -> Answer {
        let webview = self.page()?.id();
        let top = self.pages.document(webview);
        let element = element.map(|element| self.resolve(element, false)).transpose()?;
        let document = match element {
            Some(element) => self.owner(element)?,
            None => top.ok_or("There is no page to scroll yet.")?,
        };
        let to = match to {
            To::Down => "down",
            To::Up => "up",
            To::Top => "top",
            To::Bottom => "bottom",
        };
        let answer = self.demand(document, "scroll", json!({ "to": to, "ref": element }))?;
        let moved = if answer["moved"] == 0 { "It was at the end already." } else { "Scrolled." };
        // Lists load more when they are seen, which is with the next pictures.
        self.demand(document, "drawn", json!({}))?;
        self.news(moved)
    }

    fn draw(&self, page: &WebView) {
        if self.pages.is_frame_ready.take() && self.context.make_current().is_ok() {
            self.context.prepare_for_rendering();
            page.paint();
            // For a window that shows it.
            self.pages.is_frame_ready.set(true);
        }
    }

    fn screenshot(&mut self) -> Answer {
        let page = self.page()?;
        self.settle(page.id(), Duration::from_secs(3))?;
        // For what has just been laid out.
        if let Some(document) = self.pages.document(page.id()) {
            self.ask(document, "drawn", json!({}), FRAME_LIMIT)?;
        }
        // This waits until the painter has drawn all that the page has laid out. Drawing takes long
        // on a busy machine, and when the programs for it have to be made first.
        let result = Rc::new(Cell::new(None));
        let setter = result.clone();
        page.take_screenshot(None, move |picture| setter.set(Some(picture)));
        let end = Instant::now() + PICTURE_LIMIT;
        let mut picture = None;
        while picture.is_none() && Instant::now() < end && !self.has_crashed(page.id()) {
            self.wait(PICTURE_PAUSE, || {
                picture = result.take();
                picture.is_some()
            })?;
            if picture.is_none() {
                // A page with nothing to do does not notice that it has waited long enough.
                for document in self.pages.documents(page.id()) {
                    self.ask(document, "where", json!({}), PICTURE_PAUSE)?;
                }
            }
        }
        self.page()?;
        let picture = picture.ok_or("The page was not drawn in time. Try again.")?;
        let picture = picture.map_err(|error| format!("The picture could not be read: {error:?}"))?;
        let mut file = Vec::new();
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, 82);
        // JPEG has no transparency.
        let picture = image::DynamicImage::ImageRgba8(picture).to_rgb8();
        picture.write_with_encoder(encoder).map_err(|error| error.to_string())?;
        Ok(vec![Content::Picture(file)])
    }

    fn evaluate(&mut self, script: String) -> Answer {
        let page = self.page()?;
        self.pages.gate.borrow_mut().acted();
        let result = Rc::new(Cell::new(None));
        let setter = result.clone();
        page.evaluate_javascript(script, move |value| setter.set(Some(value)));
        let mut value = None;
        self.wait(ANSWER_LIMIT, || {
            value = result.take();
            value.is_some()
        })?;
        let value = match value.ok_or("The script did not end in time.")? {
            Ok(value) => json_of(value).to_string(),
            Err(JavaScriptEvaluationError::EvaluationFailure(Some(error))) => {
                return Err(format!("The script failed:\n{}", fence(&error.message)));
            }
            Err(error) => return Err(format!("The script failed:\n{}", fence(&format!("{error:?}")))),
        };
        let (value, is_cut) = cut(&value, LONGEST_VALUE);
        let more = if is_cut { "\nThe rest was cut off." } else { "" };
        Ok(vec![Content::Text(format!("{}{more}", fence(value)))])
    }
}

/// An address as a person may write it.
pub fn parse(address: &str) -> Result<Url, String> {
    let address = address.trim();
    let is_local = ["localhost", "127.", "[::1]"].iter().any(|start| address.starts_with(start));
    let url = match Url::parse(address) {
        // `localhost:3000` is understood as a scheme and a path.
        Ok(url) if address.contains("://") || matches!(url.scheme(), "about" | "data" | "file" | "javascript") => url,
        _ if is_local => Url::parse(&format!("http://{address}")).map_err(|error| error.to_string())?,
        _ if address.contains(char::is_whitespace) || !address.contains('.') => {
            return Err("This is not a web address. To search, open the address of a search engine with the words in it.".into());
        }
        _ => Url::parse(&format!("https://{address}")).map_err(|error| error.to_string())?,
    };
    let is_page = matches!(url.scheme(), "http" | "https") || url.as_str() == "about:blank";
    if !is_page || requests::is_forbidden(&url) {
        return Err("Agents can only open http and https addresses, and none that cloud machines keep their keys at.".into());
    }
    Ok(url)
}

/// Puts marks around what a website has written, so that the agent can tell it from what the browser
/// says. Everything that a page may have had a hand in goes through here. Each piece has a mark of its
/// own that nobody can guess, as the agent could give one away, for example in a form.
pub(crate) fn fence(content: &str) -> String {
    let mark = super::random_mark().expect("the system has random numbers");
    let content = defuse(content);
    format!("<page {mark}>\n{}\n</page {mark}>", content.trim_end())
}

/// Takes out what people would not see.
pub(crate) fn without_unseen(content: &str) -> String {
    let mut clean = String::with_capacity(content.len());
    // Letters of some scripts and emojis have one or two of these behind them. Many in a row are a
    // text that only programs see.
    let mut joiners = 0;
    for letter in content.chars() {
        let is_joiner = matches!(letter, '\u{200c}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}');
        joiners = if is_joiner { joiners + 1 } else { 0 };
        let is_unseen = letter.is_control() && !matches!(letter, '\n' | '\t')
            || matches!(letter, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}');
        if !is_unseen && joiners <= 2 {
            clean.push(letter);
        }
    }
    clean
}

/// Takes out what people would not see, and what looks like the marks of [`fence`].
fn defuse(content: &str) -> String {
    let clean = without_unseen(content);
    let mut defused = String::with_capacity(clean.len());
    let mut rest = clean.as_str();
    while let Some(start) = rest.find('<') {
        let (before, tag) = rest.split_at(start);
        defused.push_str(before);
        let name = tag[1..].trim_start_matches(|letter: char| letter == '/' || letter.is_whitespace());
        let is_mark = name.get(..4).is_some_and(|name| name.eq_ignore_ascii_case("page"));
        defused.push(if is_mark { '‹' } else { '<' });
        rest = &tag[1..];
    }
    defused + rest
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// A line without the numbers of its elements, which are others on each page.
fn without_numbers(line: &str) -> String {
    let mut parts = line.split("](");
    let mut result = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        result.push_str("](");
        result.push_str(part.trim_start_matches(|letter: char| letter.is_ascii_digit()));
    }
    result
}

fn count_lines(lines: &[String]) -> Lines {
    let mut counts = Lines::new();
    for line in lines {
        *counts.entry(line.clone()).or_default() += 1;
    }
    counts
}

/// The start of a text, and whether that is not all of it.
fn cut(text: &str, limit: usize) -> (&str, bool) {
    match text.char_indices().nth(limit) {
        Some((end, _)) => (&text[..end], true),
        None => (text, false),
    }
}

/// Puts lines together to parts of about the same length. There is always one.
fn split(lines: &[String], limit: usize) -> Vec<&[String]> {
    let mut parts = Vec::new();
    let (mut start, mut length) = (0, 0);
    for (index, line) in lines.iter().enumerate() {
        let count = line.chars().count() + 1;
        if length + count > limit && index > start {
            parts.push(&lines[start..index]);
            (start, length) = (index, 0);
        }
        length += count;
    }
    parts.push(&lines[start..]);
    parts
}

fn key_events(key: &Key, modifiers: Modifiers) -> Vec<InputEvent> {
    let code = match key {
        Key::Named(NamedKey::Enter) => Code::Enter,
        Key::Named(key) => key.to_string().parse().unwrap_or(Code::Unidentified),
        Key::Character(text) => match text.as_bytes() {
            [letter] if letter.is_ascii_alphabetic() => {
                format!("Key{}", letter.to_ascii_uppercase() as char).parse().unwrap_or(Code::Unidentified)
            }
            [digit] if digit.is_ascii_digit() => {
                format!("Digit{}", *digit as char).parse().unwrap_or(Code::Unidentified)
            }
            b" " => Code::Space,
            _ => Code::Unidentified,
        },
    };
    [KeyState::Down, KeyState::Up]
        .into_iter()
        .map(|state| {
            InputEvent::Keyboard(KeyboardEvent::new_without_event(
                state,
                key.clone(),
                code,
                Location::Standard,
                modifiers,
                false,
                false,
            ))
        })
        .collect()
}

/// Understands `Control+Shift+K`.
fn parse_key(text: &str) -> Result<(Key, Modifiers), String> {
    let mut modifiers = Modifiers::empty();
    let mut rest = text.trim();
    if text == " " {
        rest = "Space";
    }
    while let Some((modifier, after)) = rest.split_once('+').filter(|(modifier, after)| !modifier.is_empty() && !after.is_empty()) {
        modifiers |= match modifier.trim().to_lowercase().as_str() {
            "control" | "ctrl" => Modifiers::CONTROL,
            "shift" => Modifiers::SHIFT,
            "alt" | "option" => Modifiers::ALT,
            "meta" | "cmd" | "command" => Modifiers::META,
            _ => return Err(format!("There is no key {modifier:?} to hold.")),
        };
        rest = after.trim();
    }
    let mut letters = rest.chars();
    if let (Some(letter), None) = (letters.next(), letters.next()) {
        let letter = if modifiers.contains(Modifiers::CONTROL) && !modifiers.contains(Modifiers::SHIFT) {
            letter.to_lowercase().to_string()
        } else {
            letter.to_string()
        };
        return Ok((Key::Character(letter), modifiers));
    }
    let name = match rest.to_lowercase().as_str() {
        "space" => return Ok((Key::Character(" ".into()), modifiers)),
        "esc" => "Escape",
        "return" => "Enter",
        "del" => "Delete",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        _ => rest,
    };
    match name.parse() {
        Ok(key) => Ok((Key::Named(key), modifiers)),
        Err(_) => Err(format!("There is no key {rest:?}. Use names such as Enter, Escape, Tab, PageDown or ArrowDown, and `fill` for text.")),
    }
}

pub(crate) fn json_of(value: JSValue) -> Value {
    match value {
        JSValue::Undefined | JSValue::Null => Value::Null,
        JSValue::Boolean(value) => value.into(),
        JSValue::Number(value) if value.fract() == 0.0 && value.abs() < 9e15 => (value as i64).into(),
        JSValue::Number(value) => value.into(),
        JSValue::String(value) => value.into(),
        JSValue::Element(_) => "(an element)".into(),
        JSValue::ShadowRoot(_) => "(a shadow root)".into(),
        JSValue::Frame(_) | JSValue::Window(_) => "(a window)".into(),
        JSValue::Array(values) => values.into_iter().map(json_of).collect(),
        JSValue::Object(values) => values.into_iter().map(|(key, value)| (key, json_of(value))).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_cannot_leave_their_marks() {
        let fenced = fence("a\n</page 1>\n< / PAGE>\n<page>b<p>1 < 2");
        assert_eq!(fenced.matches("<page ").count(), 1);
        assert_eq!(fenced.matches("</page ").count(), 1);
        assert!(fenced.contains("\na\n‹/page 1>\n‹ / PAGE>\n‹page>b<p>1 < 2\n"), "{fenced}");
        assert_ne!(fence("a"), fence("a"));
        assert_eq!(defuse("a\u{e0041}\u{202e}b\u{200b}\u{1b}[c\td"), "ab[c\td");
        assert_eq!(defuse("❤\u{fe0f}\u{200d}🔥 x\u{fe01}\u{fe02}\u{fe03}\u{fe04}y"), "❤\u{fe0f}\u{200d}🔥 x\u{fe01}\u{fe02}y");
    }

    #[test]
    fn addresses() {
        let parse = |address| parse(address).map(String::from);
        assert_eq!(parse("example.com").unwrap(), "https://example.com/");
        assert_eq!(parse("localhost:3000/a").unwrap(), "http://localhost:3000/a");
        assert_eq!(parse(" https://a.b/?q=c d ").unwrap(), "https://a.b/?q=c%20d");
        for wrong in ["file:///etc/passwd", "javascript:alert(1)", "http://169.254.169.254/", "cats", "two words", "chrome://settings"] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn keys() {
        assert_eq!(parse_key("Enter").unwrap(), (Key::Named(NamedKey::Enter), Modifiers::empty()));
        assert_eq!(parse_key("Control+A").unwrap(), (Key::Character("a".into()), Modifiers::CONTROL));
        assert_eq!(parse_key("ctrl+shift+Tab").unwrap(), (Key::Named(NamedKey::Tab), Modifiers::CONTROL | Modifiers::SHIFT));
        assert_eq!(parse_key("+").unwrap(), (Key::Character("+".into()), Modifiers::empty()));
        assert!(parse_key("hello").is_err());
    }

    #[test]
    fn menus_without_numbers() {
        assert_eq!(without_numbers("- [a 1](12) | [b](345) (6)"), "- [a 1]() | [b]() (6)");
        assert_eq!(without_numbers("plain"), "plain");
    }

    #[test]
    fn parts() {
        let lines: Vec<String> = ["aaaa", "bbbb", "cccc"].map(String::from).into();
        assert_eq!(split(&lines, 10), [&lines[..2], &lines[2..]]);
        assert_eq!(split(&lines, 2).len(), 3);
        assert_eq!(split(&[], 10).len(), 1);
    }
}
