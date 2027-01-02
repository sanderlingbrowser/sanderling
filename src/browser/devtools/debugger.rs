//! The debugger: the scripts of a page, breakpoints, and what a script that stands still knows.
//!
//! Pages have no debugger until the user asks for one, for which the page has to load again. See
//! `inspect::debugger`.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use memchr::memmem;
use serde_json::{Value, json};
use servo::WebViewId;
use vello_cpu::kurbo::{Point, Rect};
use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use super::ui::{
    BAR, BG, BLUE, CHOSEN, Context, GOLD, HOVER, Hits, INK, MINT, MUTED, Paint, RED, ROW, RULE,
    SMALL, Scroll, Split, TEXT, TOOLBAR, Tool, Typed, VIOLET, button, toolbar, type_into,
};
use crate::canvas::Color;
use crate::inspect::{Answer, Event};
use crate::keys;
use crate::text_field::TextField;

/// A page can have any number of scripts. The rest is not listed.
const MOST_FILES: usize = 20_000;
/// Of one document.
const MOST_PARTS: usize = 500;
/// How many lines a document may claim to have before a script.
const MOST_LINES: usize = 5_000_000;
/// Longer ones are shown in one colour.
const LONGEST_COLORED: usize = 16 << 20;
const MOST_MATCHES: usize = 10_000;
const MOST_EVALUATIONS: usize = 30;
const DEEPEST: usize = 20;
const FIELD: f64 = 28.;
const OFF: &str = "The page loads again and then runs slower, until this is stopped.";

// The text of a file

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ink {
    Plain,
    Keyword,
    Text,
    Number,
    Comment,
}

impl Ink {
    fn color(self) -> Color {
        match self {
            Self::Plain => INK,
            Self::Keyword => VIOLET,
            Self::Text => MINT,
            Self::Number => BLUE,
            Self::Comment => MUTED,
        }
    }
}

const KEYWORDS: &[&str] = &[
    "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger",
    "default", "delete", "do", "else", "export", "extends", "false", "finally", "for", "from",
    "function", "get", "if", "import", "in", "instanceof", "let", "new", "null", "of", "return",
    "set", "static", "super", "switch", "this", "throw", "true", "try", "typeof", "undefined",
    "var", "void", "while", "with", "yield",
];

/// Where colouring is in a script, always between two words.
#[derive(Clone, Debug, Default, PartialEq)]
struct Place {
    at: usize,
    /// Whether a slash divides here.
    is_after_value: bool,
    /// Whether the text of a template goes on here.
    is_in_template: bool,
    /// For each template around this place, how many brackets are open in its `${`.
    templates: Vec<u32>,
}

impl Place {
    /// Goes over the next word, and says what it is. The text must go on here.
    fn next(&mut self, text: &str) -> (Range<usize>, Ink) {
        let bytes = text.as_bytes();
        let start = self.at;
        let rest = &bytes[start..];
        let is_in_template = std::mem::take(&mut self.is_in_template);
        let is_after_value = std::mem::replace(&mut self.is_after_value, false);
        let (length, ink) = match rest[0] {
            _ if is_in_template => (self.template(rest), Ink::Text),
            b' ' | b'\t' | b'\n' | b'\r' => {
                self.is_after_value = is_after_value;
                let is_space = |byte: &&u8| matches!(**byte, b' ' | b'\t' | b'\n' | b'\r');
                (rest.iter().take_while(is_space).count(), Ink::Plain)
            }
            b'/' if rest.starts_with(b"//") => {
                self.is_after_value = is_after_value;
                (memchr::memchr2(b'\n', b'\r', rest).unwrap_or(rest.len()), Ink::Comment)
            }
            b'/' if rest.starts_with(b"/*") => {
                self.is_after_value = is_after_value;
                let end = memmem::find(&rest[2..], b"*/").map(|end| end + 4);
                (end.unwrap_or(rest.len()), Ink::Comment)
            }
            b'/' if !is_after_value => match regex(rest) {
                Some(length) => {
                    self.is_after_value = true;
                    (length, Ink::Text)
                }
                None => (1, Ink::Plain),
            },
            quote @ (b'"' | b'\'') => {
                self.is_after_value = true;
                (string(rest, quote), Ink::Text)
            }
            b'`' => (1 + self.template(&rest[1..]), Ink::Text),
            b'0'..=b'9' => {
                self.is_after_value = true;
                let is_part = |byte: &&u8| byte.is_ascii_alphanumeric() || matches!(**byte, b'.' | b'_');
                (rest.iter().take_while(is_part).count(), Ink::Number)
            }
            first if is_name(first) => {
                let length = rest.iter().take_while(|byte| is_name(**byte)).count();
                let is_keyword = KEYWORDS.iter().any(|it| it.as_bytes() == &rest[..length]);
                self.is_after_value = !is_keyword
                    || matches!(&rest[..length], b"this" | b"super" | b"null" | b"true" | b"false" | b"undefined");
                (length, if is_keyword { Ink::Keyword } else { Ink::Plain })
            }
            other => {
                self.is_after_value = matches!(other, b')' | b']' | b'}');
                match (other, self.templates.last_mut()) {
                    (b'{', Some(open)) => *open += 1,
                    (b'}', Some(0)) => {
                        self.templates.pop();
                        self.is_in_template = true;
                    }
                    (b'}', Some(open)) => *open -= 1,
                    _ => {}
                }
                (1, Ink::Plain)
            }
        };
        // At the end of a file there may be nothing left of a template.
        self.at = start + length;
        (start..self.at, ink)
    }

    /// Returns how much of a template's text follows.
    fn template(&mut self, rest: &[u8]) -> usize {
        let mut at = 0;
        while let Some(found) = memchr::memchr3(b'`', b'\\', b'$', &rest[at..]) {
            at += found;
            match (rest[at], rest.get(at + 1)) {
                (b'`', _) => {
                    self.is_after_value = true;
                    return at + 1;
                }
                (b'$', Some(b'{')) => {
                    // Anything deeper is no real script.
                    if self.templates.len() < 100 {
                        self.templates.push(0);
                        return at + 2;
                    }
                    at += 2;
                }
                (b'\\', _) => at = after_escape(rest, at),
                _ => at += 1,
            }
        }
        rest.len()
    }
}

fn is_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'#') || byte >= 0x80
}

/// The place after a backslash and what follows it.
fn after_escape(rest: &[u8], at: usize) -> usize {
    let mut next = (at + 2).min(rest.len());
    while next < rest.len() && (0x80..0xc0).contains(&rest[next]) {
        next += 1;
    }
    next
}

fn string(rest: &[u8], quote: u8) -> usize {
    let mut at = 1;
    while at < rest.len() {
        match rest[at] {
            b'\n' => return at,
            byte if byte == quote => return at + 1,
            b'\\' => at = after_escape(rest, at),
            _ => at += 1,
        }
    }
    rest.len()
}

/// How long the regular expression is that starts here, if it ends on the same line.
fn regex(rest: &[u8]) -> Option<usize> {
    let (mut at, mut is_in_class) = (1, false);
    loop {
        match *rest.get(at)? {
            b'\n' | b'\r' => return None,
            b'\\' => {
                at = after_escape(rest, at);
                continue;
            }
            b'[' => is_in_class = true,
            b']' => is_in_class = false,
            b'/' if !is_in_class => break,
            _ => {}
        }
        at += 1;
    }
    at += 1;
    Some(at + rest[at..].iter().take_while(|byte| byte.is_ascii_alphabetic()).count())
}

/// The text of a file, of which any part can be shown at once.
#[derive(Default)]
struct Source {
    text: String,
    /// Where each line starts.
    lines: Vec<usize>,
    /// In characters, or a few more.
    longest: usize,
    /// Known places for colouring, some thousands of bytes from each other.
    places: Vec<Place>,
}

/// How far the known places are from each other.
const APART: usize = 4096;

impl Source {
    fn new(text: String) -> Self {
        // As scripts count them.
        let bytes = text.as_bytes();
        let mut lines = vec![0];
        for at in memchr::memchr3_iter(b'\n', b'\r', 0xe2, bytes) {
            match &bytes[at..] {
                [b'\r', b'\n', ..] => {}
                [b'\n' | b'\r', ..] => lines.push(at + 1),
                [_, 0x80, 0xa8 | 0xa9, ..] => lines.push(at + 3),
                _ => {}
            }
        }
        let ends = lines.iter().skip(1).copied().chain([bytes.len()]);
        let longest = lines.iter().zip(ends).map(|(start, end)| end - start).max().unwrap_or(0);
        Self { text, lines, longest, places: vec![Place::default()] }
    }

    fn line(&self, line: usize) -> Range<usize> {
        let Some(&start) = self.lines.get(line) else { return 0..0 };
        let end = self.lines.get(line + 1).copied().unwrap_or(self.text.len());
        let text = self.text[start..end].trim_end_matches(['\n', '\r', '\u{2028}', '\u{2029}']);
        start..start + text.len()
    }

    fn line_at(&self, at: usize) -> usize {
        self.lines.partition_point(|start| *start <= at).saturating_sub(1)
    }

    /// The part of a line that is so many characters wide.
    fn part(&self, line: usize, left: usize, count: usize) -> Range<usize> {
        let range = self.line(line);
        let text = &self.text[range.clone()];
        let start = place_of(text, left, |_| 1);
        let end = start + place_of(&text[start..], count, |_| 1);
        range.start + start..range.start + end
    }

    /// Where a column is that a script tells of.
    fn at_column(&self, line: usize, column: usize) -> usize {
        let range = self.line(line);
        range.start + place_of(&self.text[range], column, char::len_utf16)
    }

    /// Gives the parts of a range with their colours, in order.
    fn colors(&mut self, range: Range<usize>) -> Vec<(Range<usize>, Ink)> {
        if self.text.len() > LONGEST_COLORED {
            return vec![(range, Ink::Plain)];
        }
        let known = self.places.partition_point(|place| place.at <= range.start);
        let mut place = self.places[known.max(1) - 1].clone();
        let mut found: Vec<(Range<usize>, Ink)> = Vec::new();
        while place.at < range.end {
            let last = self.places.last().map_or(0, |place| place.at);
            if place.at >= last + APART {
                self.places.push(place.clone());
            }
            let (word, ink) = place.next(&self.text);
            let word = word.start.max(range.start)..word.end.min(range.end);
            if word.is_empty() {
                continue;
            }
            match found.last_mut() {
                Some((before, same)) if *same == ink => before.end = word.end,
                _ => found.push((word, ink)),
            }
        }
        found
    }

    /// Where something is, whether in capitals or not.
    fn find(&self, what: &str) -> Vec<usize> {
        if what.is_empty() {
            return Vec::new();
        }
        let text = self.text.to_ascii_lowercase();
        let what = what.to_ascii_lowercase();
        memmem::find_iter(text.as_bytes(), what.as_bytes()).take(MOST_MATCHES).collect()
    }
}

/// The position after so many characters, counted by `width`, or the end.
fn place_of(text: &str, count: usize, width: impl Fn(char) -> usize) -> usize {
    // Most scripts are plain, and then a line of a megabyte takes no time.
    let near = count.min(text.len());
    if text.as_bytes()[..near].is_ascii() {
        return near;
    }
    let mut passed = 0;
    for (at, character) in text.char_indices() {
        if passed >= count {
            return at;
        }
        passed += width(character);
    }
    text.len()
}

/// Puts the scripts of a document to where they are in it. Between them are empty lines.
fn compose<'a>(parts: impl IntoIterator<Item = (usize, &'a str)>) -> String {
    let mut parts: Vec<_> = parts.into_iter().filter(|(start, _)| *start < MOST_LINES).collect();
    parts.sort_by_key(|(start, _)| *start);
    let (mut whole, mut line, mut is_empty) = (String::new(), 0, true);
    for (start, text) in parts {
        if start > line {
            whole.extend(std::iter::repeat_n('\n', start - line));
        } else if !is_empty {
            // The same script again, or another one in the last line.
            if start < line || whole.ends_with(text) {
                continue;
            }
            whole.push(' ');
        }
        whole.push_str(text);
        line = start + Source::new(text.to_owned()).lines.len() - 1;
        is_empty = false;
    }
    whole
}

// What the page has

#[derive(Clone, Debug)]
struct Script {
    id: String,
    url: String,
    start: usize,
    /// Whether its text is a part of the file at its address.
    is_in_file: bool,
}

/// What can be opened: all scripts with an address, or one without.
#[derive(Clone, Debug, Default, PartialEq)]
struct File {
    url: String,
    /// Empty if there is an address.
    script: String,
}

impl File {
    fn title(&self) -> &str {
        if self.url.is_empty() {
            return "(evaluated)";
        }
        let path = self.url.split(['?', '#']).next().unwrap_or_default();
        let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
        if name.is_empty() { &self.url } else { name }
    }
}

/// The file that is shown.
#[derive(Default)]
struct Opened {
    file: File,
    /// The scripts in it, by their ids: where they start, and their texts once they are there.
    parts: BTreeMap<String, (usize, Option<String>)>,
    source: Source,
    problem: Option<String>,
    scroll: Scroll,
    /// How many characters are to the left of what shows.
    left: usize,
    /// The line to show once there is a text, and the column.
    goal: Option<(usize, usize)>,
    matches: Vec<usize>,
    /// Which of them is shown.
    chosen: usize,
}

#[derive(Clone, Debug)]
struct Breakpoint {
    url: String,
    line: usize,
    /// Where it has found a statement.
    actual: Option<usize>,
    id: Option<String>,
}

impl Breakpoint {
    fn shown_line(&self) -> usize {
        self.actual.unwrap_or(self.line)
    }
}

struct Frame {
    id: String,
    function: String,
    script: String,
    url: String,
    line: usize,
    column: usize,
    /// What each scope is called, and its object.
    scopes: Vec<(String, Value)>,
    this: Value,
}

struct Pause {
    why: String,
    is_error: bool,
    frames: Vec<Frame>,
    chosen: usize,
}

impl Pause {
    fn frame(&self) -> Option<&Frame> {
        self.frames.get(self.chosen)
    }

    fn read(params: &Value) -> Self {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let number = |value: &Value| value.as_u64().unwrap_or(0) as usize;
        let frames = params["callFrames"].as_array().into_iter().flatten().map(|frame| {
            let scopes = frame["scopeChain"].as_array().into_iter().flatten();
            Frame {
                id: text(&frame["callFrameId"]),
                function: text(&frame["functionName"]),
                script: text(&frame["location"]["scriptId"]),
                url: text(&frame["url"]),
                line: number(&frame["location"]["lineNumber"]),
                column: number(&frame["location"]["columnNumber"]),
                scopes: scopes.map(|it| (capital(&text(&it["type"])), it["object"].clone())).collect(),
                this: frame["this"].clone(),
            }
        });
        let is_error = params["reason"] == "exception";
        let has_hit = params["hitBreakpoints"].as_array().is_some_and(|hits| !hits.is_empty());
        let why = match params["reason"].as_str() {
            Some("exception") => {
                let kind = if params["data"]["uncaught"] == true { "Uncaught" } else { "Caught" };
                format!("{kind}: {}", preview(&params["data"]).0)
            }
            _ if has_hit => "Paused at a breakpoint".into(),
            Some("step") => "Paused after a step".into(),
            _ => "Paused".into(),
        };
        Self { why, is_error, frames: frames.collect(), chosen: 0 }
    }
}

fn capital(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| first.to_uppercase().chain(letters).collect())
}

/// What a value looks like in one line, as in Chrome's protocol.
fn preview(value: &Value) -> (String, Color) {
    let description = || value["description"].as_str().unwrap_or_default();
    let unwritable = value["unserializableValue"].as_str();
    match value["type"].as_str().unwrap_or_default() {
        "undefined" => ("undefined".into(), MUTED),
        "string" => {
            let text = value["value"].as_str().unwrap_or_default();
            // Only a line of it is ever seen.
            let short: String = text.chars().take(500).collect();
            (Value::from(short).to_string(), MINT)
        }
        "number" | "bigint" => match unwritable {
            Some(text) => (text.into(), BLUE),
            None => (value["value"].to_string(), BLUE),
        },
        "boolean" => (value["value"].to_string(), VIOLET),
        "object" if value["subtype"] == "null" => ("null".into(), VIOLET),
        "symbol" => (description().into(), GOLD),
        kind => {
            let line = description().lines().next().unwrap_or_default();
            let color = if value["subtype"] == "error" { RED } else { INK };
            (if line.is_empty() { kind.to_owned() } else { line.to_owned() }, color)
        }
    }
}

/// A line under a value that was opened.
#[derive(Clone, Debug, PartialEq)]
struct Child {
    name: String,
    /// None for one that has to be asked of a getter.
    value: Option<Value>,
    is_faint: bool,
}

/// Reads the answer of `Runtime.getProperties`.
fn children(answer: &Value) -> Vec<Child> {
    let of = |list: &str, is_internal: bool| -> Vec<Child> {
        let found = answer[list].as_array().into_iter().flatten();
        let child = |it: &Value| Child {
            name: it["name"].as_str().unwrap_or_default().to_owned(),
            value: it.get("value").filter(|it| !it.is_null()).cloned(),
            is_faint: is_internal || it["enumerable"] == false,
        };
        found.map(child).collect()
    };
    let mut all = of("result", false);
    all.extend(of("internalProperties", true));
    all
}

fn object_id(value: &Value) -> Option<&str> {
    value["objectId"].as_str()
}

// What shows beside the source

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Section {
    Stack,
    Scopes,
    Watches,
    Evaluated,
    Breakpoints,
}

#[derive(Clone, Debug)]
enum Row {
    Title(Section, &'static str),
    Frame(usize),
    Value {
        depth: usize,
        /// Tells it apart from others, also after a step.
        path: String,
        name: String,
        value: Option<Value>,
        /// Whether it can be opened.
        object: Option<String>,
        is_faint: bool,
        /// Of an expression that can be taken away.
        watch: Option<usize>,
    },
    Breakpoint(usize),
    Note(String),
}

struct Evaluated {
    text: String,
    result: Option<Value>,
}

/// What was asked, for the answers.
enum Asked {
    Source(String),
    Children(String),
    /// The numbers of the pause and of the expression.
    Watch(u64, usize),
    Evaluated(u64),
    Breakpoint(String, usize),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Focus {
    #[default]
    Source,
    Filter,
    Find,
    Evaluate,
}

#[derive(Clone, Debug)]
enum Hit {
    Start,
    Stop,
    Go(&'static str),
    Exceptions,
    Files,
    Find,
    Focus(Focus),
    File(File),
    Gutter,
    Row(usize),
    Remove(usize),
    KeepExpression,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Exceptions {
    #[default]
    Off,
    Uncaught,
    All,
}

impl Exceptions {
    fn state(self) -> &'static str {
        match self {
            Self::Off => "none",
            Self::Uncaught => "uncaught",
            Self::All => "all",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Off => Self::Uncaught,
            Self::Uncaught => Self::All,
            Self::All => Self::Off,
        }
    }
}

pub(super) struct Debugger {
    tab: Option<WebViewId>,
    is_on: bool,
    is_dirty: bool,
    answers: Rc<RefCell<Vec<(Asked, Answer)>>>,
    scripts: HashMap<String, Script>,
    /// What the list shows, in the order in which it came.
    files: Vec<File>,
    known: HashSet<String>,
    opened: Option<Opened>,
    breakpoints: Vec<Breakpoint>,
    exceptions: Exceptions,
    pause: Option<Pause>,
    /// Counts the pauses. Answers for an earlier one come too late.
    pauses: u64,
    /// By the ids of the objects. None while the page is asked.
    children: HashMap<String, Option<Vec<Child>>>,
    /// The paths of the values that are open.
    open: HashSet<String>,
    closed: HashSet<Section>,
    watches: Vec<Evaluated>,
    /// Whether something has come in which there may be more that is open.
    has_new_children: bool,
    evaluated: Vec<(u64, Evaluated)>,
    last_evaluation: u64,
    /// Whether to bring the newest answer into view.
    shows_evaluated: bool,
    note: Option<String>,

    filter: TextField,
    find: TextField,
    expression: TextField,
    focus: Focus,
    shows_files: bool,
    shows_find: bool,
    split: Split,
    file_scroll: Scroll,
    side_scroll: Scroll,
    rows: Vec<Row>,
    pointed: Option<Point>,
    hits: Hits<Hit>,
    file_area: Rect,
    source_area: Rect,
    side_area: Rect,
}

impl Default for Debugger {
    fn default() -> Self {
        Self {
            tab: None,
            is_on: false,
            is_dirty: true,
            answers: Rc::default(),
            scripts: HashMap::new(),
            files: Vec::new(),
            known: HashSet::new(),
            opened: None,
            breakpoints: Vec::new(),
            exceptions: Exceptions::Off,
            pause: None,
            pauses: 0,
            children: HashMap::new(),
            open: HashSet::from(["scope 0".to_owned()]),
            closed: HashSet::new(),
            watches: Vec::new(),
            has_new_children: false,
            evaluated: Vec::new(),
            last_evaluation: 0,
            note: None,
            filter: TextField::default(),
            find: TextField::default(),
            expression: TextField::default(),
            focus: Focus::Source,
            shows_files: true,
            shows_find: false,
            split: Split::new(0.66),
            file_scroll: Scroll::default(),
            side_scroll: Scroll::default(),
            shows_evaluated: false,
            rows: Vec::new(),
            pointed: None,
            hits: Hits::default(),
            file_area: Rect::ZERO,
            source_area: Rect::ZERO,
            side_area: Rect::ZERO,
        }
    }
}

impl Debugger {
    fn ask(&self, ctx: &Context, asked: Asked, method: &str, params: Value) {
        let answers = self.answers.clone();
        ctx.ask(method, params, move |answer| answers.borrow_mut().push((asked, answer)));
    }

    fn tell(&self, ctx: &Context, method: &str, params: Value) {
        ctx.ask(method, params, |_| {});
    }

    fn start(&mut self, ctx: &Context) {
        let Some(page) = ctx.page else { return };
        if !self.is_on {
            self.is_on = true;
            self.tell(ctx, "Debugger.enable", json!({}));
            self.tell(ctx, "Debugger.setPauseOnExceptions", json!({ "state": self.exceptions.state() }));
            for breakpoint in &self.breakpoints {
                self.set_breakpoint(ctx, breakpoint);
            }
        }
        self.note = None;
        page.reload();
    }

    /// Scripts go on, and later pages have no debugger. Breakpoints stay for the next time.
    fn stop(&mut self, ctx: &Context) {
        if std::mem::take(&mut self.is_on) {
            self.tell(ctx, "Debugger.disable", json!({}));
        }
        self.forget_pause();
        for breakpoint in &mut self.breakpoints {
            (breakpoint.id, breakpoint.actual) = (None, None);
        }
    }

    fn set_breakpoint(&self, ctx: &Context, breakpoint: &Breakpoint) {
        let asked = Asked::Breakpoint(breakpoint.url.clone(), breakpoint.line);
        let params = json!({ "url": breakpoint.url, "lineNumber": breakpoint.line });
        self.ask(ctx, asked, "Debugger.setBreakpointByUrl", params);
    }

    /// Sets a breakpoint, or takes the one away that is there.
    fn toggle_breakpoint(&mut self, line: usize, ctx: &Context) {
        let Some(opened) = &self.opened else { return };
        let url = opened.file.url.clone();
        if url.is_empty() {
            self.note = Some("A script without an address cannot have breakpoints".into());
            return;
        }
        let there = |it: &Breakpoint| it.url == url && [it.shown_line(), it.line].contains(&line);
        if let Some(at) = self.breakpoints.iter().position(there) {
            return self.remove_breakpoint(at, ctx);
        }
        let breakpoint = Breakpoint { url, line, actual: None, id: None };
        if self.is_on {
            self.set_breakpoint(ctx, &breakpoint);
        }
        self.breakpoints.push(breakpoint);
    }

    fn remove_breakpoint(&mut self, at: usize, ctx: &Context) {
        self.take_answers();
        if at < self.breakpoints.len()
            && let Some(id) = self.breakpoints.remove(at).id
        {
            self.tell(ctx, "Debugger.removeBreakpoint", json!({ "breakpointId": id }));
        }
    }

    fn go(&mut self, method: &'static str, ctx: &Context) {
        if self.is_on && (self.pause.is_some() || method == "Debugger.pause") {
            self.tell(ctx, method, json!({}));
        }
    }

    fn forget_pause(&mut self) {
        self.pause = None;
        self.pauses += 1;
        self.children.clear();
        self.watches.iter_mut().for_each(|watch| watch.result = None);
    }

    fn forget_page(&mut self) {
        self.forget_pause();
        self.scripts.clear();
        self.files.clear();
        self.known.clear();
        self.breakpoints.iter_mut().for_each(|it| it.actual = None);
        self.evaluated.clear();
        // Its text stays until the new one is there.
        if let Some(opened) = &mut self.opened {
            opened.parts.clear();
        }
    }

    fn add_script(&mut self, params: &Value, ctx: &Context) {
        let Some(id) = params["scriptId"].as_str() else { return };
        if self.scripts.contains_key(id) || self.scripts.len() >= MOST_FILES {
            return;
        }
        let url = params["url"].as_str().unwrap_or_default();
        let kind = params["kind"].as_str().unwrap_or_default();
        let script = Script {
            id: id.into(),
            url: url.into(),
            start: params["startLine"].as_u64().unwrap_or(0) as usize,
            is_in_file: !url.is_empty() && kind != "handler",
        };
        if script.is_in_file && self.known.insert(url.into()) {
            self.files.push(File { url: url.into(), script: String::new() });
        } else if kind == "eval" {
            self.files.push(File { url: String::new(), script: id.into() });
        }
        let is_shown = script.is_in_file && self.opened.as_ref().is_some_and(|it| it.file.url == url);
        self.scripts.insert(id.into(), script.clone());
        if is_shown {
            self.ask_part(&script, ctx);
        }
    }

    fn ask_part(&mut self, script: &Script, ctx: &Context) {
        let Some(opened) = &mut self.opened else { return };
        if opened.parts.len() >= MOST_PARTS {
            return;
        }
        opened.problem = None;
        opened.parts.insert(script.id.clone(), (script.start, None));
        let asked = Asked::Source(script.id.clone());
        self.ask(ctx, asked, "Debugger.getScriptSource", json!({ "scriptId": script.id }));
    }

    fn open(&mut self, file: File, goal: Option<(usize, usize)>, ctx: &Context) {
        if let Some(opened) = self.opened.as_mut().filter(|it| it.file == file) {
            opened.goal = goal;
            return;
        }
        let is_part = |script: &&Script| {
            if file.url.is_empty() { script.id == file.script } else { script.is_in_file && script.url == file.url }
        };
        let mut parts: Vec<_> = self.scripts.values().filter(is_part).cloned().collect();
        parts.sort_by_key(|script| script.start);
        self.opened = Some(Opened { file, goal, ..Opened::default() });
        for script in parts {
            self.ask_part(&script, ctx);
        }
    }

    fn show_frame(&mut self, chosen: usize, ctx: &Context) {
        let Some(pause) = &mut self.pause else { return };
        let Some(frame) = pause.frames.get(chosen) else { return };
        pause.chosen = chosen;
        let is_in_file = self.scripts.get(&frame.script).is_some_and(|script| script.is_in_file);
        let file = match is_in_file {
            true => File { url: frame.url.clone(), script: String::new() },
            false => File { url: String::new(), script: frame.script.clone() },
        };
        let goal = Some((frame.line, frame.column));
        self.open(file, goal, ctx);
        self.watches.iter_mut().for_each(|watch| watch.result = None);
        for index in 0..self.watches.len() {
            self.ask_watch(index, ctx);
        }
        self.ask_children(ctx);
    }

    fn evaluate(&self, asked: Asked, text: &str, ctx: &Context) {
        if let Some(frame) = self.pause.as_ref().and_then(Pause::frame) {
            let params = json!({ "callFrameId": frame.id, "expression": text });
            self.ask(ctx, asked, "Debugger.evaluateOnCallFrame", params);
        }
    }

    fn ask_watch(&self, index: usize, ctx: &Context) {
        let asked = Asked::Watch(self.pauses, index);
        self.evaluate(asked, &self.watches[index].text, ctx);
    }

    /// Does what was typed into the box below.
    fn submit(&mut self, is_kept: bool, ctx: &Context) {
        let text = self.expression.text().trim().to_owned();
        if text.is_empty() {
            return;
        }
        if is_kept {
            self.watches.push(Evaluated { text, result: None });
            self.ask_watch(self.watches.len() - 1, ctx);
        } else if self.pause.is_some() {
            self.last_evaluation += 1;
            let number = self.last_evaluation;
            self.evaluate(Asked::Evaluated(number), &text, ctx);
            if self.evaluated.len() >= MOST_EVALUATIONS {
                self.evaluated.remove(0);
            }
            self.evaluated.push((number, Evaluated { text, result: None }));
            self.closed.remove(&Section::Evaluated);
            self.shows_evaluated = true;
        } else {
            self.note = Some("There is nothing to ask until a script is paused".into());
            return;
        }
        self.expression.set("");
    }

    /// Asks for what is under the values that are open.
    fn ask_children(&mut self, ctx: &Context) {
        self.take_answers();
        self.has_new_children = false;
        if self.pause.is_none() {
            return;
        }
        let missing: Vec<_> = (self.rows().into_iter())
            .filter_map(|row| match row {
                Row::Value { path, object: Some(object), .. }
                    if self.open.contains(&path) && !self.children.contains_key(&object) =>
                {
                    Some(object)
                }
                _ => None,
            })
            .collect();
        for object in missing {
            self.children.insert(object.clone(), None);
            let params = json!({ "objectId": object });
            self.ask(ctx, Asked::Children(object), "Runtime.getProperties", params);
        }
    }

    fn take_answers(&mut self) {
        let answers = self.answers.take();
        if answers.is_empty() {
            return;
        }
        self.is_dirty = true;
        let mut has_new_source = false;
        for (asked, answer) in answers {
            match asked {
                Asked::Source(id) => {
                    let Some(opened) = &mut self.opened else { continue };
                    // Another file may have been opened in the meantime.
                    let Some((_, text)) = opened.parts.get_mut(&id) else { continue };
                    match answer {
                        Ok(mut answer) => {
                            if let Value::String(source) = answer["scriptSource"].take() {
                                *text = Some(source);
                                has_new_source = true;
                            }
                        }
                        Err(failure) => {
                            // The other parts can still show.
                            *text = Some(String::new());
                            has_new_source = true;
                            opened.problem = Some(failure.message);
                        }
                    }
                }
                Asked::Children(object) => {
                    self.has_new_children = true;
                    if let Some(place) = self.children.get_mut(&object) {
                        *place = Some(match answer {
                            Ok(answer) => children(&answer),
                            Err(failure) => vec![Child { name: failure.message, value: None, is_faint: true }],
                        });
                    }
                }
                Asked::Watch(pause, index) => {
                    if pause == self.pauses
                        && let Some(watch) = self.watches.get_mut(index)
                    {
                        watch.result = Some(result_of(answer));
                    }
                }
                Asked::Evaluated(number) => {
                    if let Some((_, it)) = self.evaluated.iter_mut().find(|(it, _)| *it == number) {
                        it.result = Some(result_of(answer));
                    }
                }
                Asked::Breakpoint(url, line) => {
                    let it = self.breakpoints.iter_mut().find(|it| it.url == url && it.line == line);
                    match (it, answer) {
                        (Some(it), Ok(answer)) => {
                            it.id = answer["breakpointId"].as_str().map(str::to_owned);
                        }
                        (_, Err(failure)) => self.note = Some(failure.message),
                        (None, Ok(_)) => {}
                    }
                }
            }
        }
        if has_new_source && let Some(opened) = &mut self.opened {
            let is_complete = opened.parts.values().all(|(_, text)| text.is_some());
            if is_complete || opened.source.text.is_empty() {
                let parts = opened.parts.values();
                let text = compose(parts.filter_map(|(start, text)| Some((*start, text.as_deref()?))));
                opened.source = Source::new(text);
                self.look();
            }
        }
    }

    /// Looks for what is in the box for that.
    fn look(&mut self) {
        let Some(opened) = &mut self.opened else { return };
        opened.matches = if self.shows_find { opened.source.find(self.find.text()) } else { Vec::new() };
        let from = opened.source.lines.get(opened.scroll_line()).copied().unwrap_or(0);
        opened.chosen = opened.matches.partition_point(|at| *at < from);
        if opened.chosen == opened.matches.len() {
            opened.chosen = 0;
        }
    }

    fn show_match(&mut self, by: isize) {
        let Some(opened) = &mut self.opened else { return };
        let count = opened.matches.len() as isize;
        if count == 0 {
            return;
        }
        opened.chosen = (opened.chosen as isize + by).rem_euclid(count) as usize;
        let at = opened.matches[opened.chosen];
        let line = opened.source.line_at(at);
        let before = &opened.source.text[opened.source.lines[line]..at];
        opened.goal = Some((line, before.encode_utf16().count()));
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let is_open = |section| !self.closed.contains(&section);
        if let Some(pause) = &self.pause {
            rows.push(Row::Title(Section::Stack, "Call stack"));
            if is_open(Section::Stack) {
                rows.extend((0..pause.frames.len()).map(Row::Frame));
            }
            rows.push(Row::Title(Section::Scopes, "Scopes"));
            if is_open(Section::Scopes)
                && let Some(frame) = pause.frame()
            {
                self.add_value(&mut rows, 0, "this".into(), "this", Some(&frame.this), false, None);
                for (index, (name, object)) in frame.scopes.iter().enumerate() {
                    self.add_value(&mut rows, 0, format!("scope {index}"), name, Some(object), false, None);
                }
            }
        }
        if !self.watches.is_empty() {
            rows.push(Row::Title(Section::Watches, "Watch"));
            if is_open(Section::Watches) {
                for (index, watch) in self.watches.iter().enumerate() {
                    let path = format!("watch {}", watch.text);
                    self.add_value(&mut rows, 0, path, &watch.text, watch.result.as_ref(), false, Some(index));
                }
            }
        }
        if !self.evaluated.is_empty() {
            rows.push(Row::Title(Section::Evaluated, "Evaluated"));
            if is_open(Section::Evaluated) {
                for (number, it) in self.evaluated.iter().rev() {
                    let path = format!("evaluated {number}");
                    self.add_value(&mut rows, 0, path, &it.text, it.result.as_ref(), false, None);
                }
            }
        }
        rows.push(Row::Title(Section::Breakpoints, "Breakpoints"));
        if is_open(Section::Breakpoints) {
            if self.breakpoints.is_empty() {
                rows.push(Row::Note("Press a line number to add one".into()));
            }
            rows.extend((0..self.breakpoints.len()).map(Row::Breakpoint));
        }
        rows
    }

    #[expect(clippy::too_many_arguments)]
    fn add_value(
        &self,
        rows: &mut Vec<Row>,
        depth: usize,
        path: String,
        name: &str,
        value: Option<&Value>,
        is_faint: bool,
        watch: Option<usize>,
    ) {
        // Objects of an earlier pause cannot be asked about.
        let object = value.and_then(object_id).filter(|_| self.pause.is_some() && depth < DEEPEST);
        let known = object.filter(|_| self.open.contains(&path)).map(|it| self.children.get(it));
        rows.push(Row::Value {
            depth,
            path: path.clone(),
            name: name.to_owned(),
            value: value.cloned(),
            object: object.map(str::to_owned),
            is_faint,
            watch,
        });
        match known {
            None => {}
            Some(Some(Some(children))) => {
                for child in children {
                    let path = format!("{path}\n{}", child.name);
                    self.add_value(rows, depth + 1, path, &child.name, child.value.as_ref(), child.is_faint, None);
                }
            }
            Some(_) => rows.push(Row::Note("…".into())),
        }
    }

    // Drawing

    fn draw_off(&mut self, g: &mut Paint, area: Rect) {
        let middle = area.center().y;
        let label = "Reload and debug";
        let width = g.width(label, TEXT) + 28.;
        let x = area.x0 + ((area.width() - width) / 2.).max(8.);
        let place = Rect::new(x, middle - 32., x + width, middle - 4.);
        g.round(place, 6., MINT);
        g.label(label, x + 14., middle - 13., TEXT, BG);
        self.hits.add(place, Hit::Start);
        let width = g.width(OFF, SMALL).min(area.width() - 16.);
        let x = area.x0 + (area.width() - width) / 2.;
        g.cell(OFF, Rect::new(x, middle + 4., area.x1 - 8., middle + 22.), SMALL, MUTED);
    }

    fn draw_bar(&mut self, g: &mut Paint, bar: Rect) {
        let is_paused = self.pause.is_some();
        let mut x = bar.x0 + 2.;
        let step = if is_paused { INK } else { MUTED };
        let exceptions = match self.exceptions {
            Exceptions::Off => "Errors: off",
            Exceptions::Uncaught => "Errors: uncaught",
            Exceptions::All => "Errors: all",
        };
        let color = if self.exceptions == Exceptions::Off { MUTED } else { GOLD };
        let first = if is_paused { ("Resume", MINT, "Debugger.resume") } else { ("Pause", INK, "Debugger.pause") };
        for (text, color, hit) in [
            (first.0, first.1, Hit::Go(first.2)),
            ("Over", step, Hit::Go("Debugger.stepOver")),
            ("Into", step, Hit::Go("Debugger.stepInto")),
            ("Out", step, Hit::Go("Debugger.stepOut")),
            ("Stop", RED, Hit::Stop),
            (exceptions, color, Hit::Exceptions),
        ] {
            let place = button(g, text, x, bar, color);
            self.hits.add(place, hit);
            x = place.x1;
        }
        let text = self.pause.as_ref().map(|pause| (pause.why.as_str(), pause.is_error));
        if let Some((why, is_error)) = text {
            let place = Rect::new(x + 8., bar.y0, bar.x1 - 6., bar.y1);
            g.cell(why, place, 12., if is_error { RED } else { GOLD });
        }
    }

    fn draw_files(&mut self, g: &mut Paint, area: Rect) {
        g.fill(area, BG);
        let field = Rect::new(area.x0 + 4., area.y0 + 2., area.x1 - 4., area.y0 + 2. + FIELD);
        g.field(&self.filter, field, "Filter", self.focus == Focus::Filter);
        self.hits.add(field, Hit::Focus(Focus::Filter));
        let list = Rect::new(area.x0, field.y1 + 2., area.x1, area.y1.max(field.y1 + 2.));
        self.file_area = list;
        let wanted = self.filter.text().to_ascii_lowercase();
        let files: Vec<&File> = (self.files.iter())
            .filter(|file| wanted.is_empty() || file.url.to_ascii_lowercase().contains(&wanted))
            .collect();
        self.file_scroll.fit(files.len() as f64 * ROW, list.height());
        let (scroll, hits, pointed) = (self.file_scroll, &mut self.hits, self.pointed);
        let shown = self.opened.as_ref().map(|opened| &opened.file);
        g.within(list, |g| {
            for index in scroll.rows(ROW, files.len()) {
                let file = files[index];
                let y = list.y0 + index as f64 * ROW - scroll.offset;
                let row = Rect::new(list.x0, y, list.x1, y + ROW);
                if shown == Some(file) {
                    g.fill(row, CHOSEN);
                } else if pointed.is_some_and(|point| row.contains(point)) {
                    g.fill(row, HOVER);
                }
                let x = g.cell(file.title(), row.inset((-8., 0.)), 12., INK);
                let host = host_of(&file.url);
                g.cell(host, Rect { x0: x + 8., x1: row.x1 - 8., ..row }, SMALL, MUTED);
                hits.add(row.intersect(list), Hit::File(file.clone()));
            }
        });
        g.scrollbar(list, &scroll);
        if files.is_empty() {
            let row = Rect::new(list.x0 + 8., list.y0, list.x1, list.y0 + ROW);
            g.cell("No scripts", row, 12., MUTED);
        }
    }

    fn draw_source(&mut self, g: &mut Paint, area: Rect) {
        let (bar, mut area) = toolbar(g, area);
        let color = if self.shows_files { MINT } else { MUTED };
        let files = button(g, "Files", bar.x0, bar, color);
        self.hits.add(files, Hit::Files);
        let width = g.width("Find", 12.) + 16.;
        let find = button(g, "Find", bar.x1 - width, bar, if self.shows_find { MINT } else { MUTED });
        self.hits.add(find, Hit::Find);
        let name = self.opened.as_ref().map(|it| match it.file.url.as_str() {
            "" => it.file.title(),
            url => url,
        });
        let text = self.note.as_deref().or(name).unwrap_or("Choose a file");
        let color = if self.note.is_some() { GOLD } else { MUTED };
        g.cell(text, Rect::new(files.x1 + 4., bar.y0, find.x0 - 4., bar.y1), 12., color);

        if self.shows_find {
            let row = Rect::new(area.x0, area.y0, area.x1, (area.y0 + FIELD + 4.).min(area.y1));
            let count = self.opened.as_ref().map_or(0, |it| it.matches.len());
            let place = self.opened.as_ref().map_or(0, |it| it.chosen);
            let text = if count == 0 { "None".into() } else { format!("{} of {count}", place + 1) };
            let width = g.width(&text, 12.);
            let field = Rect::new(row.x0 + 4., row.y0 + 2., row.x1 - width - 14., row.y1 - 2.);
            g.field(&self.find, field, "Find in this file", self.focus == Focus::Find);
            self.hits.add(field, Hit::Focus(Focus::Find));
            g.cell(&text, Rect { x0: field.x1 + 6., x1: row.x1, ..row }, 12., MUTED);
            area.y0 = row.y1;
        }
        self.source_area = area;
        let Some(opened) = &mut self.opened else { return };
        if opened.source.text.is_empty() {
            let text = opened.problem.as_deref().unwrap_or("Loading…");
            g.cell(text, Rect::new(area.x0 + 8., area.y0, area.x1, area.y0 + 30.), 12., MUTED);
            return;
        }
        let paused = self.pause.as_ref().and_then(Pause::frame).filter(|frame| {
            let file = &opened.file;
            if file.url.is_empty() { file.script == frame.script } else { file.url == frame.url }
        });
        let paused = paused.map(|frame| (frame.line, frame.column));
        let breakpoints: HashMap<usize, bool> = (self.breakpoints.iter())
            .filter(|it| !it.url.is_empty() && it.url == opened.file.url)
            .map(|it| (it.shown_line(), it.actual.is_some()))
            .collect();
        let gutter = opened.draw(g, area, paused, &breakpoints, self.find.text().len());
        self.hits.add(gutter, Hit::Gutter);
    }

    fn draw_side(&mut self, g: &mut Paint, area: Rect) {
        g.fill(area, BG);
        let field = Rect::new(area.x0 + 4., area.y1 - FIELD - 2., area.x1 - 58., area.y1 - 2.);
        let list = Rect::new(area.x0, area.y0, area.x1, (field.y0 - 2.).max(area.y0));
        g.block(area.x0, list.y1, area.width(), 1., RULE);
        g.field(&self.expression, field, "Evaluate", self.focus == Focus::Evaluate);
        self.hits.add(field, Hit::Focus(Focus::Evaluate));
        let bar = Rect::new(field.x1, field.y0, area.x1, field.y1);
        let keep = button(g, "Watch", field.x1 + 1., bar, MINT);
        self.hits.add(keep, Hit::KeepExpression);

        self.side_area = list;
        self.rows = self.rows();
        self.side_scroll.fit(self.rows.len() as f64 * ROW, list.height());
        if std::mem::take(&mut self.shows_evaluated) {
            let is_title = |row: &Row| matches!(row, Row::Title(Section::Evaluated, _));
            if let Some(first) = self.rows.iter().position(is_title) {
                let rows = self.evaluated.len().min(4) + 1;
                self.side_scroll.show(first as f64 * ROW, (first + rows) as f64 * ROW);
                self.side_scroll.fit(self.rows.len() as f64 * ROW, list.height());
            }
        }
        let scroll = self.side_scroll;
        g.within(list, |g| {
            for index in scroll.rows(ROW, self.rows.len()) {
                let y = list.y0 + index as f64 * ROW - scroll.offset;
                let place = Rect::new(list.x0, y, list.x1, y + ROW);
                self.draw_row(g, index, place);
                self.hits.add(place.intersect(list), Hit::Row(index));
                let row = &self.rows[index];
                if matches!(row, Row::Breakpoint(_) | Row::Value { watch: Some(_), .. }) {
                    let cross = Rect::new(place.x1 - 26., y, place.x1 - 8., y + ROW);
                    let color = if self.pointed.is_some_and(|it| cross.contains(it)) { INK } else { MUTED };
                    let center = cross.center();
                    g.lines(center, &[&[(-3., -3.), (3., 3.)], &[(-3., 3.), (3., -3.)]], color);
                    self.hits.add(cross.intersect(list), Hit::Remove(index));
                }
            }
        });
        g.scrollbar(list, &scroll);
    }

    fn draw_row(&self, g: &mut Paint, index: usize, place: Rect) {
        let inside = Rect { x0: place.x0 + 8., x1: place.x1 - 8., ..place };
        let row = &self.rows[index];
        if self.pointed.is_some_and(|point| place.contains(point)) && !matches!(row, Row::Title(..)) {
            g.fill(place, HOVER);
        }
        match row {
            Row::Title(section, text) => {
                g.fill(place, BAR);
                let is_open = !self.closed.contains(section);
                g.arrow(Point::new(place.x0 + 10., place.center().y), is_open, MUTED);
                g.cell(text, Rect { x0: place.x0 + 20., ..inside }, 12., MUTED);
            }
            Row::Frame(frame) => {
                let Some(pause) = &self.pause else { return };
                let Some(it) = pause.frames.get(*frame) else { return };
                if pause.chosen == *frame {
                    g.fill(place, CHOSEN);
                }
                let name = if it.function.is_empty() { "(anonymous)" } else { &it.function };
                let x = g.cell(name, inside, 12., INK);
                let file = File { url: it.url.clone(), script: String::new() };
                let at = format!("{}:{}", file.title(), it.line + 1);
                g.cell(&at, Rect { x0: x + 10., ..inside }, SMALL, MUTED);
            }
            Row::Value { depth, path, name, value, object, is_faint, watch } => {
                let x = place.x0 + 10. + *depth as f64 * 12.;
                if object.is_some() {
                    g.arrow(Point::new(x, place.center().y), self.open.contains(path), MUTED);
                }
                let end = if watch.is_some() { place.x1 - 28. } else { inside.x1 };
                // The value should show also if the name is long.
                let most = x + 10. + (end - x) * 0.6;
                let color = if *is_faint { MUTED } else { BLUE };
                let x = g.cell(name, Rect { x0: x + 10., x1: most, ..place }, 12., color);
                let (text, color) = match value {
                    Some(value) => preview(value),
                    None if watch.is_some() => ("not available".into(), MUTED),
                    None => ("(…)".into(), MUTED),
                };
                // A scope is not a value.
                if !(*depth == 0 && path.starts_with("scope ")) {
                    g.cell(&text, Rect { x0: x + 10., x1: end, ..place }, 12., color);
                }
            }
            Row::Breakpoint(at) => {
                let Some(it) = self.breakpoints.get(*at) else { return };
                let center = Point::new(place.x0 + 13., place.center().y);
                let color = if it.actual.is_some() { RED } else { MUTED };
                g.round(Rect::from_center_size(center, (8., 8.)), 4., color);
                let file = File { url: it.url.clone(), script: String::new() };
                let text = format!("{}:{}", file.title(), it.shown_line() + 1);
                g.cell(&text, Rect::new(place.x0 + 22., place.y0, place.x1 - 28., place.y1), 12., INK);
            }
            Row::Note(text) => {
                g.cell(text, Rect { x0: place.x0 + 20., ..inside }, 12., MUTED);
            }
        }
    }

    fn press_row(&mut self, index: usize, ctx: &Context) {
        match self.rows.get(index).cloned() {
            Some(Row::Title(section, _)) => {
                if !self.closed.remove(&section) {
                    self.closed.insert(section);
                }
            }
            Some(Row::Frame(frame)) => self.show_frame(frame, ctx),
            Some(Row::Value { path, object: Some(_), .. }) => {
                if !self.open.remove(&path) {
                    self.open.insert(path);
                }
                self.ask_children(ctx);
            }
            Some(Row::Breakpoint(at)) => {
                if let Some(it) = self.breakpoints.get(at) {
                    let file = File { url: it.url.clone(), script: String::new() };
                    self.open(file, Some((it.shown_line(), 0)), ctx);
                }
            }
            _ => {}
        }
    }

    fn field(&mut self) -> Option<&mut TextField> {
        match self.focus {
            Focus::Source => None,
            Focus::Filter => Some(&mut self.filter),
            Focus::Find => Some(&mut self.find),
            Focus::Evaluate => Some(&mut self.expression),
        }
    }

    fn show_find(&mut self, shows: bool) {
        self.shows_find = shows;
        self.focus = if shows { Focus::Find } else { Focus::Source };
        if shows {
            self.find.select_all();
        }
        self.look();
    }

    /// What is between the source and the list of files if both show.
    fn places(&self, area: Rect) -> (Option<Rect>, Option<Rect>) {
        if !self.shows_files {
            return (None, Some(area));
        }
        // On a narrow dock, one is in place of the other.
        if area.width() < 420. {
            return (Some(area), None);
        }
        let x = area.x0 + (area.width() * 0.3).clamp(150., 260.).round();
        (Some(Rect { x1: x, ..area }), Some(Rect { x0: x + 1., ..area }))
    }
}

impl Opened {
    fn scroll_line(&self) -> usize {
        (self.scroll.offset / ROW) as usize
    }

    /// Returns where the line numbers are.
    fn draw(
        &mut self,
        g: &mut Paint,
        area: Rect,
        paused: Option<(usize, usize)>,
        breakpoints: &HashMap<usize, bool>,
        match_length: usize,
    ) -> Rect {
        let count = self.source.lines.len();
        self.scroll.fit(count as f64 * ROW, area.height());
        let digits = count.to_string().len().max(3);
        let gutter = Rect { x1: area.x0 + g.width("0", SMALL) * digits as f64 + 22., ..area };
        let text = Rect { x0: gutter.x1 + 6., ..area };
        // About how many characters fit, and enough of them also if they are narrow.
        let letter = g.width("n", 12.).max(1.);
        let fitting = (text.width() / letter).max(1.) as usize;
        if let Some((line, column)) = self.goal.take() {
            let top = line as f64 * ROW;
            let margin = (area.height() / 3.).min(80.);
            self.scroll.show((top - margin).max(0.), top + ROW + margin);
            self.scroll.fit(count as f64 * ROW, area.height());
            let is_near = column < self.left + fitting * 4 / 5 && column >= self.left;
            if !is_near {
                self.left = if column < fitting * 4 / 5 { 0 } else { column - fitting / 4 };
            }
        }
        self.left = self.left.min(self.source.longest.saturating_sub(fitting / 2));
        let most = fitting * 3 + 8;
        let (scroll, left) = (self.scroll, self.left);
        g.within(area, |g| {
            for line in scroll.rows(ROW, count) {
                let y = area.y0 + line as f64 * ROW - scroll.offset;
                let row = Rect::new(text.x0, y, area.x1, y + ROW);
                let part = self.source.part(line, left, most);
                let is_paused = paused.is_some_and(|(it, _)| it == line);
                if is_paused {
                    g.fill(Rect { x0: gutter.x1, ..row }, Color::from_rgb8(58, 52, 30));
                }
                let mut marks = Vec::new();
                if let Some((_, column)) = paused.filter(|_| is_paused) {
                    let at = self.source.at_column(line, column);
                    let word = self.source.text[at..].chars().next().map_or(0, char::len_utf8);
                    marks.push((at..at + word, GOLD));
                }
                if match_length > 0 {
                    let first = self.matches.partition_point(|at| *at + match_length <= part.start);
                    let seen = self.matches[first..].iter().enumerate();
                    for (index, at) in seen.take_while(|(_, at)| **at < part.end).take(100) {
                        let is_chosen = first + index == self.chosen;
                        let color = if is_chosen { Color::from_rgb8(110, 88, 30) } else { RULE };
                        marks.push((*at..at + match_length, color));
                    }
                }
                for (range, color) in marks {
                    let range = range.start.max(part.start)..range.end.min(part.end);
                    if range.is_empty() || !self.source.text.is_char_boundary(range.end) {
                        continue;
                    }
                    let x = g.width(&printable(&self.source.text[part.start..range.start]), 12.);
                    let width = g.width(&printable(&self.source.text[range]), 12.).max(3.);
                    match color == GOLD {
                        true => g.block(text.x0 + x, y + ROW - 3., width, 2., color),
                        false => g.block(text.x0 + x, y + 1., width, ROW - 2., color),
                    }
                }
                let mut x = text.x0;
                for (range, ink) in self.source.colors(part) {
                    if x > area.x1 {
                        break;
                    }
                    let word = printable(&self.source.text[range]);
                    x = g.label(&word, x, row.center().y + 4.3, 12., ink.color());
                }
            }
            // Over the text, which may have started further left.
            g.fill(gutter, BAR);
            for line in scroll.rows(ROW, count) {
                let y = area.y0 + line as f64 * ROW - scroll.offset;
                let number = (line + 1).to_string();
                let mut color = MUTED;
                if let Some(is_found) = breakpoints.get(&line) {
                    let place = Rect::new(gutter.x0 + 2., y + 2., gutter.x1 - 3., y + ROW - 2.);
                    g.round(place, 3., if *is_found { RED } else { RULE });
                    color = if *is_found { BG } else { INK };
                }
                let x = gutter.x1 - 8. - g.width(&number, SMALL);
                g.label(&number, x, y + ROW / 2. + 4., SMALL, color);
            }
        });
        g.scrollbar(area, &scroll);
        gutter
    }
}

/// Text for one line. Tabs are two spaces wide.
fn printable(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\t' => clean.push_str("  "),
            // They would turn the order of what follows around, so that code looks like other code.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => clean.push('\u{fffd}'),
            _ if character.is_control() => clean.push(' '),
            _ => clean.push(character),
        }
    }
    clean
}

fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or("", |(_, rest)| rest);
    rest.split('/').next().unwrap_or_default()
}

/// The value of an expression, or what it has thrown.
fn result_of(answer: Answer) -> Value {
    match answer {
        Ok(mut answer) => {
            let is_thrown = answer.get("exceptionDetails").is_some();
            let mut value = answer["result"].take();
            if is_thrown {
                let text = format!("Uncaught {}", preview(&value).0);
                value = json!({ "type": "object", "subtype": "error", "description": text });
            }
            value
        }
        Err(failure) => json!({ "type": "object", "subtype": "error", "description": failure.message }),
    }
}

impl Tool for Debugger {
    fn draw(&mut self, g: &mut Paint, area: Rect) {
        self.take_answers();
        self.is_dirty = false;
        self.hits.clear();
        (self.file_area, self.source_area, self.side_area) = (Rect::ZERO, Rect::ZERO, Rect::ZERO);
        g.fill(area, BG);
        if !self.is_on {
            return self.draw_off(g, area);
        }
        let (bar, area) = toolbar(g, area);
        self.draw_bar(g, bar);
        if area.height() < TOOLBAR {
            return;
        }
        let (main, side) = self.split.place(g, area);
        let (files, source) = self.places(main);
        if let Some(source) = source {
            self.draw_source(g, source);
        }
        if let Some(mut files) = files {
            if source.is_none() {
                let (bar, rest) = toolbar(g, files);
                let place = button(g, "Files", bar.x0, bar, MINT);
                self.hits.add(place, Hit::Files);
                files = rest;
            } else {
                g.block(files.x1, files.y0, 1., files.height(), RULE);
            }
            self.draw_files(g, files);
        }
        self.draw_side(g, side);
    }

    fn is_dirty(&self) -> bool {
        self.is_dirty || !self.answers.borrow().is_empty()
    }

    fn page_changed(&mut self, ctx: &Context) {
        let tab = ctx.page.map(|page| page.id());
        self.is_dirty = true;
        if tab == self.tab {
            // The events of the new page have come, and some of them earlier than this.
            return;
        }
        if let Some(before) = self.tab.filter(|_| self.is_on) {
            ctx.inspector.call(before, "Debugger.disable", json!({}), |_| {});
        }
        let (exceptions, split) = (self.exceptions, self.split);
        *self = Self { tab, exceptions, split, ..Self::default() };
    }

    fn event(&mut self, event: &Event, ctx: &Context) {
        if !self.is_on || Some(event.tab) != self.tab {
            return;
        }
        let params = &event.params;
        match event.method.as_str() {
            "Debugger.scriptParsed" => self.add_script(params, ctx),
            "Runtime.executionContextsCleared" => self.forget_page(),
            "Debugger.breakpointResolved" => {
                self.take_answers();
                let id = params["breakpointId"].as_str();
                let line = params["location"]["lineNumber"].as_u64();
                for it in self.breakpoints.iter_mut().filter(|it| it.id.as_deref() == id) {
                    it.actual = line.map(|line| line as usize);
                }
            }
            "Debugger.paused" => {
                self.forget_pause();
                self.pause = Some(Pause::read(params));
                // The source is what matters now.
                if self.source_area.width() == 0. {
                    self.shows_files = false;
                }
                self.show_frame(0, ctx);
            }
            "Debugger.resumed" => self.forget_pause(),
            _ => return,
        }
        self.is_dirty = true;
        ctx.window.request_redraw();
    }

    fn press(&mut self, point: Point, ctx: &Context) {
        self.is_dirty = true;
        if self.is_on && self.split.press(point) {
            return;
        }
        let hit = self.hits.at(point);
        self.note = None;
        if !matches!(hit, Some(Hit::Focus(_) | Hit::KeepExpression)) {
            self.focus = Focus::Source;
        }
        match hit {
            Some(Hit::Start) => self.start(ctx),
            Some(Hit::Stop) => self.stop(ctx),
            Some(Hit::Go(method)) => self.go(method, ctx),
            Some(Hit::Exceptions) => {
                self.exceptions = self.exceptions.next();
                let params = json!({ "state": self.exceptions.state() });
                self.tell(ctx, "Debugger.setPauseOnExceptions", params);
            }
            Some(Hit::Files) => self.shows_files = !self.shows_files,
            Some(Hit::Find) => self.show_find(!self.shows_find),
            Some(Hit::Focus(focus)) => self.focus = focus,
            Some(Hit::File(file)) => {
                self.open(file, None, ctx);
                if self.source_area.width() == 0. {
                    self.shows_files = false;
                }
            }
            Some(Hit::Gutter) => {
                let Some(opened) = &self.opened else { return };
                let line = ((point.y - self.source_area.y0 + opened.scroll.offset) / ROW) as usize;
                if line < opened.source.lines.len() {
                    self.toggle_breakpoint(line, ctx);
                }
            }
            Some(Hit::Row(row)) => self.press_row(row, ctx),
            Some(Hit::Remove(row)) => match self.rows.get(row) {
                Some(Row::Breakpoint(at)) => self.remove_breakpoint(*at, ctx),
                Some(Row::Value { watch: Some(at), .. }) if *at < self.watches.len() => {
                    self.watches.remove(*at);
                    // The numbers of the others have changed, and answers go by them.
                    self.pauses += 1;
                    for index in 0..self.watches.len() {
                        self.ask_watch(index, ctx);
                    }
                }
                _ => {}
            },
            Some(Hit::KeepExpression) => self.submit(true, ctx),
            None => {}
        }
    }

    fn point(&mut self, point: Option<Point>, ctx: &Context) {
        if let Some(point) = point
            && self.split.drag(point)
        {
            self.is_dirty = true;
            return;
        }
        let row = |point: Option<Point>| {
            self.hits.find(point?).filter(|(_, hit)| !matches!(hit, Hit::Gutter)).map(|(place, _)| place)
        };
        if row(point) != row(self.pointed) {
            self.is_dirty = true;
        }
        self.pointed = point;
        // Values inside of others that were open before a step.
        self.take_answers();
        if self.has_new_children {
            self.ask_children(ctx);
        }
    }

    fn release(&mut self, _: &Context) {
        self.split.release();
    }

    fn scroll(&mut self, point: Point, by: (f64, f64), _: &Context) {
        if self.file_area.contains(point) {
            self.is_dirty |= self.file_scroll.by(by.1);
        } else if self.side_area.contains(point) {
            self.is_dirty |= self.side_scroll.by(by.1);
        } else if self.source_area.contains(point)
            && let Some(opened) = &mut self.opened
        {
            self.is_dirty |= opened.scroll.by(by.1);
            let left = opened.left.saturating_add_signed((-by.0 / 7.).round() as isize);
            let left = left.min(opened.source.longest);
            self.is_dirty |= left != opened.left;
            opened.left = left;
        }
    }

    fn key(&mut self, event: &KeyEvent, ctx: &Context) -> bool {
        if !self.is_on {
            return false;
        }
        self.is_dirty = true;
        let step = match event.logical_key {
            Key::Named(NamedKey::F8) if self.pause.is_some() => Some("Debugger.resume"),
            Key::Named(NamedKey::F8) => Some("Debugger.pause"),
            Key::Named(NamedKey::F10) => Some("Debugger.stepOver"),
            Key::Named(NamedKey::F11) if ctx.modifiers.shift_key() => Some("Debugger.stepOut"),
            // The whole screen is for this key otherwise.
            Key::Named(NamedKey::F11) if self.pause.is_some() => Some("Debugger.stepInto"),
            _ => None,
        };
        if let Some(step) = step {
            self.go(step, ctx);
            return true;
        }
        if keys::has_command(ctx.modifiers)
            && matches!(&event.logical_key, Key::Character(key) if key.eq_ignore_ascii_case("f"))
        {
            self.show_find(true);
            return true;
        }
        let focus = self.focus;
        if focus == Focus::Evaluate && super::super::is_paste(&event.logical_key, ctx.modifiers) {
            // Code from somebody else could take over an account here as in the console, which
            // explains that.
            self.note = Some("Code cannot be pasted here, only into the console".into());
            return true;
        }
        let Some(field) = self.field() else {
            let page = self.source_area.height() - ROW;
            let by = match event.logical_key {
                Key::Named(NamedKey::ArrowUp) => ROW,
                Key::Named(NamedKey::ArrowDown) => -ROW,
                Key::Named(NamedKey::PageUp) => page,
                Key::Named(NamedKey::PageDown) => -page,
                Key::Named(NamedKey::Home) => f64::MAX,
                Key::Named(NamedKey::End) => f64::MIN,
                _ => return false,
            };
            if let Some(opened) = &mut self.opened {
                opened.scroll.by(by);
            }
            return true;
        };
        match (type_into(field, event, ctx.modifiers), focus) {
            (Typed::Cancelled, Focus::Find) => self.show_find(false),
            (Typed::Cancelled, _) => self.focus = Focus::Source,
            (Typed::Done, Focus::Find) => {
                self.show_match(if ctx.modifiers.shift_key() { -1 } else { 1 });
            }
            (Typed::Done, Focus::Evaluate) => self.submit(ctx.modifiers.shift_key(), ctx),
            (Typed::Changed, Focus::Find) => {
                self.look();
                self.show_match(0);
            }
            (Typed::Changed, Focus::Filter) => self.file_scroll.offset = 0.,
            _ => {}
        }
        true
    }

    fn wants_key(&self, event: &KeyEvent, modifiers: winit::keyboard::ModifiersState) -> bool {
        let is_step = event.logical_key == Key::Named(NamedKey::F11) && self.pause.is_some();
        self.is_on && (is_step || super::ui::is_find(event, modifiers))
    }

    fn insert(&mut self, text: &str, _: &Context) {
        if let Some(field) = self.field() {
            field.insert(text);
            self.is_dirty = true;
            if self.focus == Focus::Find {
                self.look();
                self.show_match(0);
            }
        }
    }

    fn blur(&mut self, _: &Context) {
        self.is_dirty = true;
    }

    fn status(&self) -> Option<String> {
        let pause = self.pause.as_ref()?;
        Some(format!("{}. F8 goes on, F10 and F11 take a step", pause.why.lines().next()?))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn inks(text: &str) -> Vec<(String, Ink)> {
        let mut source = Source::new(text.into());
        let colors = source.colors(0..text.len());
        colors.into_iter().map(|(range, ink)| (text[range].to_owned(), ink)).collect()
    }

    fn all_of(text: &str, wanted: Ink) -> Vec<String> {
        inks(text).into_iter().filter(|(_, ink)| *ink == wanted).map(|(text, _)| text).collect()
    }

    #[test]
    fn scripts_are_coloured() {
        let text = "const a = 'it\\'s' + 0x1f; // end\n/* two\nlines */ return b";
        assert_eq!(all_of(text, Ink::Keyword), ["const", "return"]);
        assert_eq!(all_of(text, Ink::Text), ["'it\\'s'"]);
        assert_eq!(all_of(text, Ink::Number), ["0x1f"]);
        assert_eq!(all_of(text, Ink::Comment), ["// end", "/* two\nlines */"]);
        assert_eq!(all_of("a / b / c", Ink::Text), [""; 0]);
        assert_eq!(all_of("x = /[/\"]+/g.test(y) / 2", Ink::Text), ["/[/\"]+/g"]);
        assert_eq!(all_of("return /a/", Ink::Text), ["/a/"]);
        let template = "`one ${ { a: `in ${1} ner` }.a } two` + 3";
        assert_eq!(all_of(template, Ink::Number), ["1", "3"]);
        assert_eq!(all_of(template, Ink::Text), ["`one ${", "`in ${", " ner`", " two`"]);
        // Each of these ends somewhere in the middle.
        for broken in ["'", "`", "`${", "/*", "/", "\\", "'\\", "'\\é", "`\\", "é", "}", "`${}"] {
            let whole: String = inks(broken).into_iter().map(|(text, _)| text).collect();
            assert_eq!(whole, broken);
        }
    }

    #[test]
    fn a_part_has_the_same_colours_as_in_the_whole() {
        let text = "let a = `x ${b / 2} y`; /* c */ f('d', /e/);\n".repeat(2000);
        let mut whole = Source::new(text.clone());
        let all = whole.colors(0..text.len());
        assert!(whole.places.len() > 10);
        for start in [0, 5000, 41_234, 80_001] {
            let mut source = Source::new(text.clone());
            let part = source.colors(start..start + 60);
            for known in [source.colors(start..start + 60), whole.colors(start..start + 60)] {
                assert_eq!(part, known);
            }
            for (range, ink) in part {
                let there = all.iter().find(|(it, _)| it.contains(&range.start)).unwrap();
                assert_eq!(there.1, ink);
            }
        }
    }

    #[test]
    fn long_files_show_at_once() {
        let line = "a=b+1;".repeat(20_000);
        let text = format!("{}é{line}", format!("{line}\n").repeat(40));
        let start = Instant::now();
        let mut source = Source::new(text);
        let last = source.lines.len() - 1;
        assert_eq!(last, 40);
        let part = source.part(last, 100_000, 200);
        assert_eq!(source.text[part.clone()].len(), 200);
        source.colors(part.clone());
        let first = start.elapsed();
        let start = Instant::now();
        for _ in 0..40 {
            source.colors(part.clone());
            source.part(last, 100_000, 200);
        }
        let later = start.elapsed();
        assert!(first.as_secs() < 5 && later.as_secs() < 2, "{first:?}, {later:?}");
    }

    #[test]
    fn lines_and_columns_are_those_of_scripts() {
        let source = Source::new("a\r\nb\u{2028}é😀c\n".into());
        assert_eq!(source.lines.len(), 4);
        assert_eq!(&source.text[source.line(0)], "a");
        assert_eq!(&source.text[source.line(2)], "é😀c");
        assert_eq!(source.line(3).len(), 0);
        // The face counts as two.
        assert_eq!(source.text[source.at_column(2, 3)..].chars().next(), Some('c'));
        assert_eq!(source.at_column(2, 99), source.line(2).end);
        assert_eq!(&source.text[source.part(2, 1, 1)], "😀");
        assert_eq!(source.line_at(source.line(2).start), 2);
        assert_eq!(source.find("B"), [3]);
        assert!(source.find("").is_empty());
    }

    #[test]
    fn scripts_of_a_document_are_where_they_were() {
        let whole = compose([(5, "c"), (2, "a\nb"), (3, "d"), (2, "again")]);
        assert_eq!(whole, "\n\na\nb d\n\nc");
        assert_eq!(compose([(0, "one"), (0, "one"), (0, "two")]), "one two");
        assert_eq!(compose([(usize::MAX, "far")]), "");
    }

    #[test]
    fn values_are_short() {
        let text = |value| preview(&value).0;
        assert_eq!(text(json!({ "type": "string", "value": "a\nb" })), "\"a\\nb\"");
        assert_eq!(text(json!({ "type": "number", "value": 3 })), "3");
        assert_eq!(text(json!({ "type": "number", "unserializableValue": "NaN" })), "NaN");
        assert_eq!(text(json!({ "type": "object", "subtype": "null", "value": null })), "null");
        let error = json!({ "type": "object", "subtype": "error", "description": "Error: x\n at y" });
        assert_eq!(text(error), "Error: x");
        let answer = json!({
            "result": [{ "name": "a", "value": { "type": "undefined" } }, { "name": "b", "get": {} }],
            "internalProperties": [{ "name": "[[Prototype]]", "value": { "type": "object" } }],
        });
        let found = children(&answer);
        assert_eq!(found.len(), 3);
        assert!(found[0].value.is_some() && found[1].value.is_none() && found[2].is_faint);
        assert_eq!(printable("a\tb\u{202e}\r"), "a  b\u{fffd} ");
    }

    #[test]
    fn files_have_short_names() {
        let title = |url: &str| File { url: url.into(), script: String::new() }.title().to_owned();
        assert_eq!(title("https://a.com/js/app.js?v=1"), "app.js");
        assert_eq!(title("https://a.com/"), "a.com");
        assert_eq!(host_of("https://a.com/js/app.js"), "a.com");
    }

    #[test]
    fn open_values_show_what_is_in_them() {
        let mut tool = Debugger { is_on: true, ..Debugger::default() };
        let scope = json!({ "type": "object", "objectId": "debugger:1.1.0" });
        tool.pause = Some(Pause::read(&json!({
            "reason": "other",
            "hitBreakpoints": ["1:0:0:a.js"],
            "callFrames": [{
                "callFrameId": "1.1.0", "functionName": "f", "url": "a.js",
                "location": { "scriptId": "1.0", "lineNumber": 4, "columnNumber": 2 },
                "scopeChain": [{ "type": "local", "object": scope }],
                "this": { "type": "undefined" },
            }],
        })));
        assert_eq!(tool.pause.as_ref().unwrap().why, "Paused at a breakpoint");
        let names = |tool: &Debugger| -> Vec<String> {
            let name = |row| match row {
                Row::Value { name, .. } => Some(name),
                Row::Note(text) => Some(text),
                _ => None,
            };
            tool.rows().into_iter().filter_map(name).collect()
        };
        assert_eq!(names(&tool)[..3], ["this", "Local", "…"]);
        let answer = json!({ "result": [{ "name": "x", "value": { "type": "number", "value": 1 } }] });
        tool.children.insert("debugger:1.1.0".into(), None);
        tool.answers.borrow_mut().push((Asked::Children("debugger:1.1.0".into()), Ok(answer)));
        assert!(tool.is_dirty());
        tool.take_answers();
        assert_eq!(names(&tool)[..3], ["this", "Local", "x"]);
        // An answer for an earlier pause.
        tool.watches.push(Evaluated { text: "x".into(), result: None });
        tool.forget_pause();
        tool.answers.borrow_mut().push((Asked::Watch(0, 0), Ok(json!({ "result": {} }))));
        tool.take_answers();
        assert!(tool.watches[0].result.is_none());
    }
}
