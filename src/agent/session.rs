//! Does what the agent asks for, one thing after the other.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sanderling::pop_ups::is_press;
use servo::{
    Code, DeviceIntPoint, DeviceIntRect, DeviceIntSize, DevicePoint, ImeEvent, InputEvent,
    JSValue, JavaScriptEvaluationError, Key, KeyState, KeyboardEvent, Location, Modifiers,
    MouseButton, MouseButtonAction, MouseButtonEvent, MouseMoveEvent, NamedKey, RenderingContext,
    WebView, WebViewId, WorldDocumentId,
};
use url::Url;

use super::mcp::Content;
use super::pages::Pages;
use super::requests::{self, Outcome, Requests};
use super::tools::{self, Call, Direction, How, To};

/// How long a page has to stay as it is before it counts as done.
const QUIET: Duration = Duration::from_millis(80);
/// How long to wait for that after opening a page, and after doing something on it.
const OPEN_LIMIT: Duration = Duration::from_secs(20);
const ACT_LIMIT: Duration = Duration::from_secs(6);
/// The longest that a page which is there but never quiet is waited for.
const RESTLESS_LIMIT: Duration = Duration::from_secs(4);
/// How long to leave a page alone that shows nothing yet, before looking again.
const EMPTY_PAUSE: Duration = Duration::from_millis(100);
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
    /// Goes around what pages say. They cannot know it, and so cannot pretend to end it.
    pub mark: String,
    /// Which document has which elements: the first number, the last, and the document.
    owners: Vec<(u64, u64, WorldDocumentId)>,
    /// The lines of each tab's page that the agent has seen, and how often each is there.
    seen: HashMap<WebViewId, Lines>,
    has_input_failed: Cell<bool>,
}

struct Snapshot {
    title: String,
    url: String,
    lines: Vec<String>,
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
        mark: String,
    ) -> Self {
        Self {
            pages,
            requests,
            context,
            turn,
            mark,
            owners: Vec::new(),
            seen: HashMap::new(),
            has_input_failed: Cell::default(),
        }
    }

    pub fn call(&mut self, call: Call) -> Answer {
        self.pages.dialog_answer.take();
        self.pages.forget_answers();
        let result = match call {
            Call::Open(open) => self.open(&open.url, open.new_tab),
            Call::Read(read) => self.read(&read),
            Call::Click(click) => {
                self.pages.dialog_answer.replace(click.dialog);
                self.click(click.element, click.how)
            }
            Call::Fill(fill) => {
                self.pages.dialog_answer.replace(fill.dialog);
                self.fill(&fill.fields, fill.submit)
            }
            Call::Press(press) => {
                self.pages.dialog_answer.replace(press.dialog);
                self.press(&press.key)
            }
            Call::Scroll(scroll) => self.scroll(scroll.to, scroll.element),
            Call::Go(go) => self.go(go.to),
            Call::Tabs(tabs) => self.tabs(&tabs),
            Call::Wait(wait) => self.wait_for(&wait),
            Call::Screenshot(_) => self.screenshot(),
            Call::Evaluate(evaluate) => self.evaluate(evaluate.script),
        };
        let notes = self.pages.notes.take();
        if notes.is_empty() {
            return result;
        }
        // The page has written some of these.
        let notes = format!("Also:\n- {}", notes.join("\n- "));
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
        match answer["error"].as_str() {
            Some(error) => Err(error.to_owned()),
            None => Ok(answer),
        }
    }

    fn page(&self) -> Result<WebView, String> {
        let page = self.pages.page();
        let page = page.ok_or("No page is open yet. Use `open` first.")?;
        let tabs = self.pages.tabs.borrow();
        match &tabs[self.pages.active.get()].crash {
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
        while Instant::now() < end {
            let is_loading = || {
                let tabs = self.pages.tabs.borrow();
                (self.pages.index(webview)).is_some_and(|index| tabs[index].is_loading)
            };
            let is_there = self.wait(end.saturating_duration_since(Instant::now()).min(RESTLESS_LIMIT), || {
                self.has_crashed(webview)
                    || !self.requests.is_waiting(webview)
                        && !is_loading()
                        && self.pages.document(webview).is_some()
            })?;
            if self.has_crashed(webview) {
                return Ok(());
            }
            let Some(document) = self.pages.document(webview) else {
                continue;
            };
            let restless_end = *restless_end.get_or_insert_with(|| Instant::now() + RESTLESS_LIMIT);
            let changes = self.requests.changes();
            let limit = restless_end.saturating_duration_since(Instant::now());
            let options = json!({ "time": QUIET.as_millis(), "limit": limit.as_millis() });
            let answer = self.ask(document, "quiet", options, limit + QUIET)?;
            let answer = answer.unwrap_or_default();
            let is_done =
                answer["isQuiet"] == true && is_there && self.requests.changes() == changes;
            if is_done && answer["isEmpty"] != true {
                return Ok(());
            }
            if Instant::now() >= restless_end && self.pages.is_open(document) {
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
        let top = loop {
            let document = self.pages.document(webview);
            let document = document.ok_or("This page has nothing that can be read yet. `wait` a moment, or take a `screenshot`.")?;
            if let Some(top) = self.read_document(document, links, ANSWER_LIMIT)? {
                break top;
            }
            tries += 1;
            if self.pages.is_open(document) || tries == 3 {
                return Err("The page did not answer. It may be busy. `wait` a moment and `read` again.".into());
            }
            // The page went elsewhere in the meantime.
            self.settle(webview, ACT_LIMIT)?;
        };
        let mut snapshot = Snapshot {
            title: text(&top["title"]),
            url: text(&top["url"]),
            lines: Vec::new(),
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
        if has_main && !around.is_empty() {
            snapshot.lines.push("--- menus and the like ---".into());
        }
        self.add(&mut snapshot, around, &frames, links, &mut left)?;
        Ok(snapshot)
    }

    fn read_document(&mut self, document: WorldDocumentId, links: bool, limit: Duration) -> Result<Option<Value>, String> {
        let first = self.pages.next_element.get();
        let answer = self.ask(document, "read", json!({ "links": links }), limit)?;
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
                snapshot.lines.push(line);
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
                self.fence(found)
            ))]);
        }
        let part = wanted.part.unwrap_or(1).max(1);
        Ok(vec![Content::Text(self.show(webview, snapshot, part, outcome))])
    }

    /// One part of a page, with what there is to know about it.
    fn show(&mut self, webview: WebViewId, snapshot: Snapshot, part: usize, outcome: Option<Outcome>) -> String {
        let parts = split(&snapshot.lines, PART);
        let count = parts.len();
        let mut result = String::new();
        match outcome {
            Some(Outcome::Status(status)) if status >= 400 => {
                result.push_str(&format!("The site answered with the error {status}.\n"));
            }
            Some(Outcome::Failed(error)) => {
                result.push_str(&format!("The page could not be loaded: {error}\n"));
            }
            _ => {}
        }
        let Some(lines) = parts.get(part - 1) else {
            return format!("The page has only {count} parts now.");
        };
        let title = format!("{}\n{}\n\n", snapshot.title, snapshot.url);
        result.push_str(&self.fence(&(title + &lines.join("\n"))));
        if count > 1 {
            result.push_str(&format!("\nThis is part {part} of {count}. `read` has the others, or finds a text in all of them."));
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
        self.seen.insert(webview, count_lines(snapshot.lines));
        result
    }

    fn fence(&self, content: &str) -> String {
        format!("<page {0}>\n{1}\n</page {0}>", self.mark, content.trim_end())
    }

    /// What has changed on the page after the agent did something.
    fn news(&mut self, before: Option<WorldDocumentId>, first: &str) -> Answer {
        let Ok(page) = self.page() else {
            return Ok(vec![Content::Text(format!("{first} No tab is open now."))]);
        };
        let webview = page.id();
        self.settle(webview, ACT_LIMIT)?;
        self.page()?;
        if self.pages.document(webview) != before || before.is_none() {
            // It is another page, so that all of it is new.
            let outcome = self.requests.take_outcome(webview);
            let snapshot = self.snapshot(webview, false)?;
            let shown = self.show(webview, snapshot, 1, outcome);
            return Ok(vec![Content::Text(format!("{first} This is another page now.\n{shown}"))]);
        }
        let snapshot = self.snapshot(webview, false)?;
        // What is left of this at the end is gone from the page.
        let mut seen = self.seen.remove(&webview).unwrap_or_default();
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
            format!("{first} New on the page:\n{}{more}", self.fence(new))
        };
        self.seen.insert(webview, count_lines(snapshot.lines));
        Ok(vec![Content::Text(result)])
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
        let outcome = self.requests.take_outcome(webview);
        if self.pages.document(webview).is_none() {
            return Err(match outcome {
                Some(Outcome::Failed(error)) => format!("The page could not be loaded: {error}"),
                _ => "The page did not load in time. It may still do. `wait` a moment and `read` then.".into(),
            });
        }
        let snapshot = self.snapshot(webview, false)?;
        Ok(vec![Content::Text(self.show(webview, snapshot, 1, outcome))])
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
            self.fence(&list.join("\n"))
        })])
    }

    fn wait_for(&mut self, wanted: &tools::Wait) -> Answer {
        let page = self.page()?;
        let seconds = wanted.seconds.unwrap_or(10.0).clamp(0.0, 60.0);
        let limit = Duration::from_secs_f64(seconds);
        let before = self.pages.document(page.id());
        let Some(words) = &wanted.text else {
            self.wait(limit, || false)?;
            return self.news(before, "Waited.");
        };
        let end = Instant::now() + limit;
        loop {
            let mut is_there = false;
            for document in self.pages.documents(page.id()) {
                let answer = self.ask(document, "contains", json!({ "text": words }), Duration::from_secs(1))?;
                is_there |= answer.is_some_and(|answer| answer["found"] == true);
            }
            if is_there != wanted.gone {
                return self.news(before, if wanted.gone { "The text is gone." } else { "The text is there." });
            }
            if Instant::now() >= end {
                let state = if wanted.gone { "still there" } else { "not there" };
                return Err(format!("After {seconds} seconds the text is {state}."));
            }
            self.wait(Duration::from_millis(100), || false)?;
        }
    }

    // Acting on pages

    /// The document that has an element. Its tab becomes the current one.
    fn owner(&self, element: u64) -> Result<WorldDocumentId, String> {
        let owner = self.owners.iter().rev().find(|(first, last, _)| (*first..=*last).contains(&element));
        let owner = owner.ok_or("There is no element with this number. The numbers are behind the elements, as in `[Sign in](12)`.")?.2;
        let webview = self.pages.webview_of(owner);
        let webview = webview.ok_or("This element was on a page that is gone. Use the numbers of the current page.")?;
        if let Some(index) = self.pages.index(webview) {
            self.pages.activate(index);
        }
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

    fn click(&mut self, element: u64, how: How) -> Answer {
        let document = self.owner(element)?;
        let before = self.pages.document(self.page()?.id());
        // Some are clicked by the script that looks for them. The others get their own chance.
        if how != How::Hover {
            self.pages.gate.borrow_mut().acted();
        }
        if let Some(point) = self.locate(document, element)? {
            self.pages.gate.borrow_mut().clear();
            self.mouse(point, how)?;
        }
        self.news(before, if how == How::Hover { "Done." } else { "Clicked." })
    }

    fn fill(&mut self, fields: &[tools::Field], submit: bool) -> Answer {
        let mut before = None;
        let mut problems = Vec::new();
        for field in fields {
            let document = self.owner(field.element)?;
            before = self.pages.document(self.page()?.id());
            if let Err(problem) = self.fill_one(document, field) {
                if fields.len() == 1 {
                    return Err(problem);
                }
                problems.push(format!("Field {}: {problem}", field.element));
            }
        }
        if !problems.is_empty() {
            return Err(format!("Not everything could be filled in, and nothing was submitted.\n{}", problems.join("\n")));
        }
        if submit {
            let page = self.page()?;
            self.send(&page, key_events(&Key::Named(NamedKey::Enter), Modifiers::empty()))?;
        }
        self.news(before, if submit { "Filled in and submitted." } else { "Filled in." })
    }

    fn fill_one(&self, document: WorldDocumentId, field: &tools::Field) -> Result<(), String> {
        let element = field.element;
        let options = json!({ "ref": element, "value": field.value });
        let answer = self.demand(document, "set", options)?;
        if answer["done"] == true {
            return Ok(());
        }
        // As a person would, so that the page notices.
        if let Some(point) = self.locate(document, element)? {
            self.mouse(point, How::Click)?;
        }
        if answer["click"] == true {
            return Ok(());
        }
        let value = match &field.value {
            Value::String(value) => value.replace("\r\n", "\n"),
            other => other.to_string(),
        };
        let page = self.page()?;
        let selected = self.demand(document, "selectAll", json!({ "ref": element }))?;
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
        let before = self.pages.document(page.id());
        self.draw(&page);
        self.send(&page, key_events(&key, modifiers))?;
        self.news(before, "Pressed.")
    }

    fn scroll(&mut self, to: To, element: Option<u64>) -> Answer {
        let webview = self.page()?.id();
        let top = self.pages.document(webview);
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
        // Lists load more when they are seen, a moment later.
        self.wait(Duration::from_millis(100), || false)?;
        self.news(top, moved)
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
        self.wait(Duration::from_millis(50), || false)?;
        self.context.make_current().map_err(|error| format!("Nothing can be drawn: {error:?}"))?;
        self.context.prepare_for_rendering();
        page.paint();
        let size = self.context.size();
        let area = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::zero(),
            DeviceIntSize::new(size.width as i32, size.height as i32),
        );
        let picture = self.context.read_to_image(area).ok_or("The picture could not be read.")?;
        self.pages.is_frame_ready.set(true);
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
                return Err(format!("The script failed: {}", error.message));
            }
            Err(error) => return Err(format!("The script failed: {error:?}")),
        };
        let (value, is_cut) = cut(&value, LONGEST_VALUE);
        let more = if is_cut { "\nThe rest was cut off." } else { "" };
        Ok(vec![Content::Text(format!("{}{more}", self.fence(value)))])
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

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn count_lines(lines: Vec<String>) -> Lines {
    let mut counts = Lines::new();
    for line in lines {
        *counts.entry(line).or_default() += 1;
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

fn json_of(value: JSValue) -> Value {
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
    fn parts() {
        let lines: Vec<String> = ["aaaa", "bbbb", "cccc"].map(String::from).into();
        assert_eq!(split(&lines, 10), [&lines[..2], &lines[2..]]);
        assert_eq!(split(&lines, 2).len(), 3);
        assert_eq!(split(&[], 10).len(), 1);
    }
}
