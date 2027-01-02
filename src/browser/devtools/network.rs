//! The network monitor: a table of what the page has asked for, and all about the chosen request.
//! Everything in here comes from servers and pages, and is only shown or copied.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use servo::WebViewId;
use vello_cpu::kurbo::{Point, Rect};
use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use super::ui::{
    BAR, BLUE, CHOSEN, Context, GOLD, HOVER, Hits, INK, MINT, MUTED, Paint, RED, ROW, RULE, SMALL,
    Scroll, Split, TEXT, TOOLBAR, Tool, Typed, VIOLET, type_into,
};
use crate::canvas::Color;
use crate::inspect::Event;
use crate::keys;
use crate::text_field::TextField;

/// More than this, and the oldest go, many at once.
const MOST_ROWS: usize = 10_000;
const MOST_FRAMES: usize = 500;
/// How much of a body is shown. Copying takes all.
const LONGEST_SHOWN: usize = 512 * 1024;
/// The totals.
const FOOT: f64 = 22.;
const HEAD: f64 = 22.;
/// The height of a line of buttons.
const LINE: f64 = 26.;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Group {
    #[default]
    All,
    Fetch,
    Doc,
    Css,
    Js,
    Font,
    Img,
    Media,
    Ws,
    Other,
}

const GROUPS: [(Group, &str); 10] = [
    (Group::All, "All"),
    (Group::Fetch, "Fetch/XHR"),
    (Group::Doc, "Doc"),
    (Group::Css, "CSS"),
    (Group::Js, "JS"),
    (Group::Font, "Font"),
    (Group::Img, "Img"),
    (Group::Media, "Media"),
    (Group::Ws, "WS"),
    (Group::Other, "Other"),
];

impl Group {
    fn of(kind: &str) -> Self {
        match kind {
            "Fetch" | "XHR" | "EventSource" => Self::Fetch,
            "Document" => Self::Doc,
            "Stylesheet" => Self::Css,
            "Script" => Self::Js,
            "Font" => Self::Font,
            "Image" => Self::Img,
            "Media" | "TextTrack" => Self::Media,
            "WebSocket" => Self::Ws,
            _ => Self::Other,
        }
    }

    fn color(self) -> Color {
        match self {
            Self::Doc => BLUE,
            Self::Css => VIOLET,
            Self::Js => GOLD,
            Self::Fetch | Self::Ws => MINT,
            _ => MUTED,
        }
    }
}

type Headers = Vec<(String, String)>;

#[derive(Clone, Debug, Default, PartialEq)]
enum Status {
    #[default]
    Pending,
    Code(u16),
    Blocked,
    Failed,
    Cancelled,
}

/// Something that a WebSocket has said.
#[derive(Clone, Debug)]
struct Frame {
    is_from_page: bool,
    is_text: bool,
    data: String,
    length: u64,
    time: f64,
}

#[derive(Clone, Debug, Default)]
struct Row {
    id: String,
    url: String,
    name: String,
    /// In small letters, to look for things in.
    haystack: String,
    method: String,
    kind: String,
    group: Group,
    status: Status,
    status_text: String,
    mime: String,
    protocol: String,
    /// Where it came from, if not from the network.
    source: Option<&'static str>,
    error: String,
    request: Headers,
    /// Whether `request` is what was really sent.
    is_sent: bool,
    response: Headers,
    has_post: bool,
    is_redirect: bool,
    /// Whether this is the page of the tab.
    is_page: bool,
    start: f64,
    sent: Option<f64>,
    answered: Option<f64>,
    end: Option<f64>,
    transferred: Option<u64>,
    decoded: Option<u64>,
    frames: Vec<Frame>,
}

impl Row {
    fn time(&self) -> Option<f64> {
        Some(self.end? - self.start)
    }

    fn status(&self) -> (String, Color) {
        match &self.status {
            Status::Pending if self.group == Group::Ws => ("(open)".into(), MUTED),
            Status::Pending => ("(pending)".into(), MUTED),
            Status::Code(code @ 400..) => (code.to_string(), RED),
            Status::Code(code @ 300..) => (code.to_string(), GOLD),
            Status::Code(0) => ("ok".into(), INK),
            Status::Code(code) => (code.to_string(), INK),
            Status::Blocked => ("(blocked)".into(), RED),
            Status::Failed => ("(failed)".into(), RED),
            Status::Cancelled => ("(canceled)".into(), MUTED),
        }
    }

    fn size(&self) -> String {
        match (self.source, self.transferred) {
            (Some(source), _) => format!("({source})"),
            (_, Some(size)) => bytes(size),
            _ => "–".into(),
        }
    }
}

fn text_of<'a>(value: &'a Value, name: &str) -> &'a str {
    value.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn headers_of(value: &Value) -> Headers {
    let all = value.get("headers").and_then(Value::as_object).into_iter().flatten();
    all.flat_map(|(name, value)| {
        let lines = value.as_str().unwrap_or_default().split('\n');
        lines.map(|line| (name.clone(), line.to_owned()))
    })
    .collect()
}

fn header<'a>(headers: &'a Headers, name: &'a str) -> impl Iterator<Item = &'a str> {
    let is_meant = move |(other, _): &&(String, String)| other.eq_ignore_ascii_case(name);
    headers.iter().filter(is_meant).map(|(_, value)| value.as_str())
}

/// The last part of an address, as people know files.
fn name_of(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("data:") {
        return format!("data:{}", rest.chars().take(60).collect::<String>());
    }
    let Some((_, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (path, query) = match path.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path, None),
    };
    let last = path.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    let name = if last.is_empty() { host } else { last };
    match query {
        Some(query) => format!("{name}?{query}"),
        None => name.to_owned(),
    }
}

/// All requests, as the events tell them.
#[derive(Default)]
struct Log {
    rows: Vec<Row>,
    /// The last row of each request. There is one for each address that it went to.
    by_id: HashMap<String, usize>,
    /// The frame of the whole tab.
    main_frame: String,
    is_paused: bool,
    preserves: bool,
    /// Of the last event.
    now: f64,
}

impl Log {
    fn clear(&mut self) {
        self.rows.clear();
        self.by_id.clear();
    }

    fn keep(&mut self, mut is_kept: impl FnMut(usize, &Row) -> bool) {
        let mut index = 0;
        self.rows.retain(|row| {
            index += 1;
            is_kept(index - 1, row)
        });
        self.by_id.clear();
        for (index, row) in self.rows.iter().enumerate() {
            self.by_id.insert(row.id.clone(), index);
        }
    }

    fn row(&mut self, params: &Value) -> Option<&mut Row> {
        let index = *self.by_id.get(text_of(params, "requestId"))?;
        self.rows.get_mut(index)
    }

    fn add(&mut self, row: Row) {
        if self.rows.len() >= MOST_ROWS {
            let first = MOST_ROWS / 10;
            self.keep(|index, _| index >= first);
        }
        self.by_id.insert(row.id.clone(), self.rows.len());
        self.rows.push(row);
    }

    /// Returns whether anything has changed.
    fn take(&mut self, method: &str, params: &Value) -> bool {
        let Some(method) = method.strip_prefix("Network.") else {
            return false;
        };
        let time = params.get("timestamp").and_then(Value::as_f64);
        let time = time.unwrap_or(self.now);
        self.now = self.now.max(time);
        match method {
            "requestWillBeSent" => self.asked(params, time),
            "webSocketCreated" => {
                if self.is_paused {
                    return false;
                }
                let url = text_of(params, "url").to_owned();
                self.add(Row {
                    id: text_of(params, "requestId").into(),
                    name: name_of(&url),
                    haystack: url.to_lowercase(),
                    url,
                    method: "GET".into(),
                    kind: "WebSocket".into(),
                    group: Group::Ws,
                    start: time,
                    ..Row::default()
                });
                true
            }
            "responseReceived" => self.answered(params, time),
            _ => {
                let Some(row) = self.row(params) else {
                    return false;
                };
                match method {
                    "requestWillBeSentExtraInfo" => {
                        row.request = headers_of(params);
                        row.is_sent = true;
                    }
                    "webSocketWillSendHandshakeRequest" => {
                        row.request = params.get("request").map(headers_of).unwrap_or_default();
                        row.is_sent = true;
                        row.sent = Some(time);
                    }
                    "webSocketHandshakeResponseReceived" => {
                        let Some(response) = params.get("response") else {
                            return false;
                        };
                        row.answered = Some(time);
                        row.response = headers_of(response);
                        row.status = Status::Code(code_of(response));
                        row.status_text = text_of(response, "statusText").into();
                    }
                    "webSocketFrameSent" | "webSocketFrameReceived" => {
                        let Some(response) = params.get("response") else {
                            return false;
                        };
                        if row.frames.len() >= MOST_FRAMES {
                            row.frames.drain(..MOST_FRAMES / 10);
                        }
                        let length = response.get("payloadLength").and_then(Value::as_u64);
                        let length = length.unwrap_or_default();
                        row.frames.push(Frame {
                            is_from_page: method == "webSocketFrameSent",
                            is_text: response.get("opcode").and_then(Value::as_u64) == Some(1),
                            data: text_of(response, "payloadData").chars().take(4000).collect(),
                            length,
                            time,
                        });
                        row.transferred = Some(row.transferred.unwrap_or_default() + length);
                    }
                    "webSocketFrameError" => {
                        row.error = text_of(params, "errorMessage").into();
                        row.status = Status::Failed;
                    }
                    "webSocketClosed" => row.end = Some(time),
                    "loadingFinished" => {
                        row.end = Some(time);
                        let size = |name| params.get(name).and_then(Value::as_f64);
                        row.transferred = size("encodedDataLength").map(|size| size as u64);
                        row.decoded = size("decodedDataLength").map(|size| size as u64);
                    }
                    "loadingFailed" => return self.failed(params, time),
                    _ => return false,
                }
                true
            }
        }
    }

    fn asked(&mut self, params: &Value, time: f64) -> bool {
        // The answer to the address before belongs to a request that is there already.
        let mut is_known = false;
        if let Some(answer) = params.get("redirectResponse")
            && let Some(row) = self.row(params)
        {
            fill_in(row, answer);
            row.is_redirect = true;
            row.end = Some(time);
            is_known = true;
        }
        if self.is_paused && !is_known {
            return false;
        }
        let Some(request) = params.get("request") else {
            return is_known;
        };
        let kind = text_of(params, "type");
        let url = format!("{}{}", text_of(request, "url"), text_of(request, "urlFragment"));
        let row = Row {
            id: text_of(params, "requestId").into(),
            name: name_of(&url),
            haystack: url.to_lowercase(),
            url,
            method: text_of(request, "method").into(),
            kind: kind.into(),
            group: Group::of(kind),
            request: headers_of(request),
            has_post: request.get("hasPostData") == Some(&Value::Bool(true)),
            is_page: kind == "Document"
                && !self.main_frame.is_empty()
                && text_of(params, "frameId") == self.main_frame,
            start: time,
            ..Row::default()
        };
        self.add(row);
        true
    }

    fn answered(&mut self, params: &Value, time: f64) -> bool {
        let Some(response) = params.get("response") else {
            return false;
        };
        let Some(row) = self.row(params) else {
            return false;
        };
        fill_in(row, response);
        row.answered = row.answered.or(Some(time));
        // Such an answer leaves the page as it was.
        let stays = matches!(row.status, Status::Code(204 | 205))
            || params.get("isDownload") == Some(&Value::Bool(true));
        if row.is_page && !stays {
            self.page_came(text_of(params, "requestId"));
        }
        true
    }

    fn failed(&mut self, params: &Value, time: f64) -> bool {
        let is_cancelled = params.get("canceled") == Some(&Value::Bool(true));
        let blocked = text_of(params, "blockedReason");
        let Some(row) = self.row(params) else {
            return false;
        };
        row.end = Some(time);
        row.error = text_of(params, "errorText").into();
        row.status = match () {
            _ if is_cancelled => Status::Cancelled,
            _ if !blocked.is_empty() => Status::Blocked,
            _ => Status::Failed,
        };
        // The page says what went wrong then.
        if row.is_page && !is_cancelled {
            self.page_came(text_of(params, "requestId"));
        }
        true
    }

    /// What was before the request for this page belongs to the last one.
    fn page_came(&mut self, id: &str) {
        if !self.preserves {
            let first = self.rows.iter().position(|row| row.id == id).unwrap_or_default();
            if first > 0 {
                self.keep(|index, _| index >= first);
            }
        }
    }
}

fn code_of(response: &Value) -> u16 {
    let code = response.get("status").and_then(Value::as_u64);
    code.and_then(|code| code.try_into().ok()).unwrap_or_default()
}

fn fill_in(row: &mut Row, response: &Value) {
    row.status = Status::Code(code_of(response));
    row.status_text = text_of(response, "statusText").into();
    row.mime = text_of(response, "mimeType").into();
    row.protocol = text_of(response, "protocol").into();
    row.response = headers_of(response);
    let is = |name| response.get(name) == Some(&Value::Bool(true));
    row.source = match () {
        _ if is("fromPrefetchCache") => Some("prefetch"),
        _ if is("fromDiskCache") => Some("cache"),
        _ => None,
    };
    if let Some(timing) = response.get("timing") {
        let time = |name| timing.get(name).and_then(Value::as_f64).filter(|time| *time >= 0.);
        let start = time("requestTime").unwrap_or(row.start);
        row.sent = time("sendStart").map(|after| start + after / 1000.);
        row.answered = time("receiveHeadersEnd").map(|after| start + after / 1000.);
    }
}

// What is shown

#[derive(Clone, Copy, Debug, PartialEq)]
enum Column {
    Name,
    Status,
    Type,
    Size,
    Time,
    Waterfall,
}

impl Column {
    fn title(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Status => "Status",
            Self::Type => "Type",
            Self::Size => "Size",
            Self::Time => "Time",
            Self::Waterfall => "Waterfall",
        }
    }
}

/// Which columns there is room for, with their left edges and widths. The name gets what is left.
fn columns(width: f64) -> Vec<(Column, f64, f64)> {
    let mut others = vec![(Column::Status, 78.)];
    if width >= 480. {
        others.push((Column::Type, 84.));
    }
    if width >= 380. {
        others.push((Column::Size, 78.));
    }
    if width >= 260. {
        others.push((Column::Time, 68.));
    }
    if width >= 480. {
        others.push((Column::Waterfall, (width * 0.22).clamp(90., 320.)));
    }
    let taken: f64 = others.iter().map(|(_, width)| width).sum();
    let mut x = (width - taken).max(60.);
    let mut all = vec![(Column::Name, 0., x)];
    for (column, width) in others {
        all.push((column, x, width));
        x += width;
    }
    all
}

/// The rows to show, in order.
fn arrange(rows: &[Row], group: Group, filter: &str, sort: Option<(Column, bool)>) -> Vec<usize> {
    let filter = filter.to_lowercase();
    // Each word has to be in the address, or not if there is a minus before it.
    let words: Vec<_> = (filter.split_whitespace())
        .map(|word| match word.strip_prefix('-') {
            Some(word) if !word.is_empty() => (word, false),
            _ => (word, true),
        })
        .collect();
    let mut order: Vec<_> = (rows.iter().enumerate())
        .filter(|(_, row)| group == Group::All || row.group == group)
        .filter(|(_, row)| {
            words.iter().all(|(word, is_wanted)| row.haystack.contains(word) == *is_wanted)
        })
        .map(|(index, _)| index)
        .collect();
    let Some((column, is_descending)) = sort else {
        return order;
    };
    let status = |row: &Row| match row.status {
        Status::Code(code) => u32::from(code),
        Status::Pending => 10_000,
        _ => 20_000,
    };
    order.sort_by(|one, other| {
        let (one, other) = (&rows[*one], &rows[*other]);
        let order = match column {
            Column::Name => one.name.cmp(&other.name),
            Column::Status => status(one).cmp(&status(other)),
            Column::Type => one.kind.cmp(&other.kind),
            Column::Size => one.transferred.cmp(&other.transferred),
            Column::Time => {
                let time = |row: &Row| row.time().unwrap_or(f64::INFINITY);
                time(one).total_cmp(&time(other))
            }
            Column::Waterfall => one.start.total_cmp(&other.start),
        };
        if is_descending { order.reverse() } else { order }
    });
    order
}

fn bytes(size: u64) -> String {
    match size {
        0..1000 => format!("{size} B"),
        1000..100_000 => format!("{:.1} kB", size as f64 / 1e3),
        100_000..1_000_000 => format!("{:.0} kB", size as f64 / 1e3),
        _ => format!("{:.1} MB", size as f64 / 1e6),
    }
}

fn duration(seconds: f64) -> String {
    let seconds = seconds.max(0.);
    match seconds {
        ..0.0095 => format!("{:.1} ms", seconds * 1000.),
        ..0.9995 => format!("{:.0} ms", seconds * 1000.),
        ..60. => format!("{seconds:.2} s"),
        _ => format!("{:.1} min", seconds / 60.),
    }
}

/// Indents JSON. Its numbers and the order of its names stay as they are. None if it is not JSON.
fn indent(text: &str, longest: usize) -> Option<String> {
    serde_json::from_str::<IgnoredAny>(text).ok()?;
    let mut out = String::with_capacity(text.len().min(longest) * 3 / 2);
    let mut depth = 0;
    let (mut is_in_text, mut is_escaped) = (false, false);
    let mut letters = text.chars().filter(|letter| !letter.is_ascii_control()).peekable();
    let new_line = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', depth.min(60) * 2));
    };
    while let Some(letter) = letters.next() {
        if out.len() > longest {
            break;
        }
        if is_in_text {
            out.push(letter);
            match letter {
                _ if is_escaped => is_escaped = false,
                '\\' => is_escaped = true,
                '"' => is_in_text = false,
                _ => {}
            }
            continue;
        }
        match letter {
            ' ' => {}
            '"' => {
                is_in_text = true;
                out.push('"');
            }
            '{' | '[' => {
                out.push(letter);
                while letters.next_if_eq(&' ').is_some() {}
                if let Some(end) = letters.next_if(|next| matches!(next, '}' | ']')) {
                    out.push(end);
                } else {
                    depth += 1;
                    new_line(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                new_line(&mut out, depth);
                out.push(letter);
            }
            ',' => {
                out.push(',');
                new_line(&mut out, depth);
            }
            ':' => out.push_str(": "),
            letter => out.push(letter),
        }
    }
    Some(out)
}

// Copying as a command

/// For a shell that knows only POSIX. Nothing has a meaning between single quotes.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The same for `printf`, without any letter that a terminal could take for a key.
fn escaped(bytes: &[u8]) -> String {
    let mut out = String::from("'");
    for byte in bytes {
        match byte {
            b'%' => out.push_str("%%"),
            b'\\' | b'\'' | ..0x20 | 0x7f.. => out.push_str(&format!("\\{byte:03o}")),
            _ => out.push(char::from(*byte)),
        }
    }
    out.push('\'');
    out
}

/// A command for curl that asks the same. The text goes into a terminal, where control characters
/// act as keys even between quotes, so none may be in it. None for addresses without a server.
fn as_curl(url: &str, method: &str, headers: &Headers, body: Option<&[u8]>) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !matches!(scheme, "http" | "https" | "ws" | "wss") {
        return None;
    }
    let plain = |text: &str| -> String {
        text.chars().map(|letter| if letter.is_control() { ' ' } else { letter }).collect()
    };
    let url: String = url
        .chars()
        .filter(|letter| !letter.is_control())
        .collect();
    let mut parts = vec![format!("curl {}", quoted(&url))];
    // curl would take these for several addresses.
    if rest.contains(['[', ']', '{', '}']) {
        parts.push("--globoff".into());
    }
    let usual = if body.is_some() { "POST" } else { "GET" };
    if method == "HEAD" {
        parts.push("--head".into());
    } else if method != usual {
        parts.push(format!("-X {}", quoted(&plain(method))));
    }
    for (name, value) in headers {
        if name.starts_with(':') || name.eq_ignore_ascii_case("content-length") {
            continue;
        }
        if name.eq_ignore_ascii_case("accept-encoding") {
            parts.push("--compressed".into());
            continue;
        }
        let (name, value) = (plain(name), plain(value));
        // A file would be read for a name that begins like this. No server allows such a name.
        if name.starts_with('@') {
            continue;
        }
        let header = match value.trim().is_empty() {
            true => format!("{name};"),
            false => format!("{name}: {value}"),
        };
        parts.push(format!("-H {}", quoted(&header)));
    }
    let mut before = String::new();
    if let Some(body) = body {
        match std::str::from_utf8(body) {
            Ok(text) if !text.chars().any(char::is_control) => {
                parts.push(format!("--data-raw {}", quoted(text)));
            }
            _ => {
                before = format!("printf {} | ", escaped(body));
                parts.push("--data-binary @-".into());
            }
        }
    }
    Some(before + &parts.join(" \\\n  "))
}

// Details

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Page {
    #[default]
    Headers,
    Payload,
    Response,
    Cookies,
    Timing,
}

const PAGES: [(Page, &str); 5] = [
    (Page::Headers, "Headers"),
    (Page::Payload, "Payload"),
    (Page::Response, "Response"),
    (Page::Cookies, "Cookies"),
    (Page::Timing, "Timing"),
];

/// A line of the details, not longer than there is room.
#[derive(Clone, Debug, PartialEq)]
struct Line {
    /// What is before the text, in another color.
    name: String,
    text: String,
    color: Color,
    is_title: bool,
}

struct Lines {
    all: Vec<Line>,
    /// How many letters fit.
    room: usize,
}

impl Lines {
    fn new(room: usize) -> Self {
        Self { all: Vec::new(), room: room.max(8) }
    }

    fn title(&mut self, text: &str) {
        let is_title = true;
        self.all.push(Line { name: String::new(), text: text.into(), color: MUTED, is_title });
    }

    fn pair(&mut self, name: &str, value: &str) {
        self.colored(name, value, INK);
    }

    fn colored(&mut self, name: &str, value: &str, color: Color) {
        let name: String = name.chars().take(self.room.saturating_sub(4)).collect();
        let first = self.room - (name.chars().count() + 2).min(self.room - 1);
        let mut value = value;
        // A long value begins below its name if hardly any of it fits beside that.
        let first = first.max(1);
        let cut = value.char_indices().nth(first).map_or(value.len(), |(index, _)| index);
        let (start, rest) = value.split_at(cut);
        let name = format!("{name}: ");
        self.all.push(Line { name, text: start.into(), color, is_title: false });
        value = rest;
        if !value.is_empty() {
            self.text(value, color, 2);
        }
    }

    fn text(&mut self, text: &str, color: Color, indented: usize) {
        let room = (self.room - indented.min(self.room / 2)).max(1);
        for line in text.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut rest = line;
            loop {
                let cut = rest.char_indices().nth(room).map_or(rest.len(), |(index, _)| index);
                let (part, after) = rest.split_at(cut);
                let text = format!("{:indented$}{}", "", part.replace('\t', "  "));
                self.all.push(Line { name: String::new(), text, color, is_title: false });
                rest = after;
                if rest.is_empty() {
                    break;
                }
            }
        }
    }

    fn note(&mut self, text: &str) {
        self.text(text, MUTED, 0);
    }
}

/// What was asked for after the request itself.
#[derive(Default)]
struct Loaded {
    id: String,
    body: Option<Result<Rc<[u8]>, String>>,
    post: Option<Result<Rc<[u8]>, String>>,
}

#[derive(Default)]
struct Shared {
    loaded: Loaded,
    note: Option<String>,
    is_dirty: bool,
}

fn bytes_in(answer: &Value, name: &str) -> Rc<[u8]> {
    let text = text_of(answer, name);
    if answer.get("base64Encoded") == Some(&Value::Bool(true)) {
        BASE64_STANDARD.decode(text).unwrap_or_default().into()
    } else {
        text.as_bytes().into()
    }
}

fn decode_query(text: &str) -> String {
    let text = text.replace('+', " ");
    percent_encoding::percent_decode_str(&text).decode_utf8_lossy().into_owned()
}

fn show_body(lines: &mut Lines, bytes: &[u8], mime: &str) {
    if bytes.is_empty() {
        return lines.note("There is no content");
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return lines.note(&format!("{} of binary data", self::bytes(bytes.len() as u64)));
    };
    let is_json = mime.contains("json") || text.trim_start().starts_with(['{', '[']);
    let nice = is_json.then(|| indent(text, LONGEST_SHOWN)).flatten();
    let text = nice.as_deref().unwrap_or(text);
    let end = text.floor_char_boundary(LONGEST_SHOWN);
    lines.text(&text[..end], INK, 0);
    if end < text.len() || nice.is_some() && text.len() > LONGEST_SHOWN {
        lines.note("… Only the start is shown. Copying takes all.");
    }
}

fn details(row: &Row, page: Page, loaded: &Loaded, room: usize) -> Vec<Line> {
    let mut lines = Lines::new(room);
    match page {
        Page::Headers => {
            lines.title("General");
            lines.pair("URL", &row.url);
            lines.pair("Method", &row.method);
            let (status, color) = row.status();
            lines.colored("Status", format!("{status} {}", row.status_text).trim_end(), color);
            if !row.error.is_empty() {
                lines.colored("Reason", &row.error, RED);
            }
            if !row.protocol.is_empty() {
                lines.pair("Protocol", &row.protocol);
            }
            if let Some(source) = row.source {
                lines.pair("Source", source);
            }
            if !row.response.is_empty() {
                lines.title("Response headers");
                row.response.iter().for_each(|(name, value)| lines.pair(name, value));
            }
            lines.title("Request headers");
            if !row.is_sent {
                lines.note("Not sent to a server");
            }
            row.request.iter().for_each(|(name, value)| lines.pair(name, value));
        }
        Page::Payload => {
            let query = row.url.split_once('?').map(|(_, query)| query);
            let query = query.map(|query| query.split('#').next().unwrap_or_default());
            if let Some(query) = query.filter(|query| !query.is_empty()) {
                lines.title("Query");
                for part in query.split('&') {
                    let (name, value) = part.split_once('=').unwrap_or((part, ""));
                    lines.pair(&decode_query(name), &decode_query(value));
                }
            }
            if row.has_post {
                lines.title("Data");
                match &loaded.post {
                    None => lines.note("Loading"),
                    Some(Err(error)) => lines.note(error),
                    Some(Ok(post)) => {
                        let kind = header(&row.request, "content-type").next().unwrap_or_default();
                        let text = std::str::from_utf8(post).ok();
                        if kind.starts_with("application/x-www-form-urlencoded")
                            && let Some(text) = text
                        {
                            for part in text.split('&') {
                                let (name, value) = part.split_once('=').unwrap_or((part, ""));
                                lines.pair(&decode_query(name), &decode_query(value));
                            }
                        } else {
                            show_body(&mut lines, post, kind);
                        }
                    }
                }
            }
            if lines.all.is_empty() {
                lines.note("Nothing was sent but the address and the headers");
            }
        }
        Page::Response if row.group == Group::Ws => {
            if row.frames.is_empty() {
                lines.note("Nothing was said yet");
            }
            for frame in &row.frames {
                let mark = if frame.is_from_page { "↑" } else { "↓" };
                let color = if frame.is_from_page { MINT } else { INK };
                let after = duration(frame.time - row.start);
                let name = format!("{mark} {after} {}", bytes(frame.length));
                if frame.is_text {
                    lines.colored(&name, &frame.data, color);
                } else {
                    lines.colored(&name, "binary data", MUTED);
                }
            }
        }
        Page::Response => match &loaded.body {
            _ if row.is_redirect => lines.note("It has sent the request to another address"),
            Some(Ok(body)) => show_body(&mut lines, body, &row.mime),
            Some(Err(error)) => lines.note(error),
            None if row.end.is_some() => lines.note("There is no content"),
            None => lines.note("Not complete yet"),
        },
        Page::Cookies => {
            let sent = header(&row.request, "cookie").flat_map(|line| line.split(';'));
            let sent: Vec<_> = sent.map(str::trim).filter(|cookie| !cookie.is_empty()).collect();
            let set: Vec<_> = header(&row.response, "set-cookie").collect();
            if sent.is_empty() && set.is_empty() {
                lines.note("There are none");
            }
            if !sent.is_empty() {
                lines.title("Sent with the request");
                for cookie in sent {
                    let (name, value) = cookie.split_once('=').unwrap_or(("", cookie));
                    lines.pair(name, value);
                }
            }
            if !set.is_empty() {
                lines.title("Set by the response");
                for cookie in set {
                    let mut parts = cookie.split(';').map(str::trim);
                    let first = parts.next().unwrap_or_default();
                    let (name, value) = first.split_once('=').unwrap_or(("", first));
                    lines.pair(name, value);
                    let rest: Vec<_> = parts.collect();
                    if !rest.is_empty() {
                        lines.text(&rest.join("; "), MUTED, 2);
                    }
                }
            }
        }
        // Drawn on its own.
        Page::Timing => {}
    }
    lines.all
}

/// The phases of a request: from when to when.
fn phases(row: &Row) -> Vec<(&'static str, f64, f64, Color)> {
    let end = row.end.or(row.answered).or(row.sent).unwrap_or(row.start);
    let mut phases = Vec::new();
    let mut from = row.start;
    for (name, until, color) in [
        ("Queued", row.sent, MUTED),
        ("Waiting for the answer", row.answered, MINT),
        ("Receiving", row.end, BLUE),
    ] {
        if let Some(until) = until {
            let until = until.clamp(from, end.max(from));
            phases.push((name, from, until, color));
            from = until;
        }
    }
    phases
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Press {
    Pause,
    Clear,
    Preserve,
    Cache,
    Filter,
    Group(Group),
    Sort(Column),
    Row(usize),
    Page(Page),
    CopyUrl,
    CopyCurl,
    CopyResponse,
    Close,
}

/// The lines of the details, as long as nothing they depend on changes.
type Made = ((String, usize), Page, usize, u64);

pub(super) struct Network {
    log: Log,
    tab: Option<WebViewId>,
    /// What shows, and when it began and ended.
    order: Vec<usize>,
    span: (f64, f64),
    is_order_old: bool,
    sort: Option<(Column, bool)>,
    group: Group,
    filter: TextField,
    is_typing: bool,
    /// Where the filter was pressed. Only drawing knows which letter that is.
    pressed: Option<f64>,
    is_cache_off: bool,
    /// The request and which of its addresses.
    chosen: Option<(String, usize)>,
    page: Page,
    lines: Vec<Line>,
    made: Option<Made>,
    /// Counts what changes the details.
    version: u64,
    shared: Rc<RefCell<Shared>>,
    split: Split,
    table: Scroll,
    details: Scroll,
    table_area: Rect,
    details_area: Rect,
    hits: Hits<Press>,
    hover: Option<Point>,
    is_dirty: bool,
}

impl Default for Network {
    fn default() -> Self {
        Self::new()
    }
}

impl Network {
    pub(super) fn new() -> Self {
        Self {
            log: Log::default(),
            tab: None,
            order: Vec::new(),
            span: (0., 0.),
            is_order_old: true,
            sort: None,
            group: Group::All,
            filter: TextField::default(),
            is_typing: false,
            pressed: None,
            is_cache_off: false,
            chosen: None,
            page: Page::default(),
            lines: Vec::new(),
            made: None,
            version: 0,
            shared: Rc::default(),
            split: Split::new(0.5),
            table: Scroll::default(),
            details: Scroll::default(),
            table_area: Rect::ZERO,
            details_area: Rect::ZERO,
            hits: Hits::default(),
            hover: None,
            is_dirty: true,
        }
    }

    /// Follows a tab from now on.
    fn start(&mut self, context: &Context) {
        let tab = context.page.map(|page| page.id());
        if tab != self.tab {
            self.tab = tab;
            self.clear();
            self.log.main_frame = tab.map(net::inspector::frame_of).unwrap_or_default();
        }
        if tab.is_some() {
            context.ask("Network.enable", json!({}), |_| {});
            self.tell_cache(context);
        }
        self.changed();
    }

    fn tell_cache(&self, context: &Context) {
        let params = json!({ "cacheDisabled": self.is_cache_off });
        context.ask("Network.setCacheDisabled", params, |_| {});
    }

    fn changed(&mut self) {
        self.is_order_old = true;
        self.is_dirty = true;
        self.version += 1;
    }

    fn clear(&mut self) {
        self.log.clear();
        self.chosen = None;
        self.shared.borrow_mut().loaded = Loaded::default();
        self.table = Scroll::default();
        self.changed();
    }

    fn arrange(&mut self) {
        if !std::mem::take(&mut self.is_order_old) {
            return;
        }
        self.order = arrange(&self.log.rows, self.group, self.filter.text(), self.sort);
        let rows = || self.order.iter().map(|index| &self.log.rows[*index]);
        let start = rows().map(|row| row.start).fold(f64::INFINITY, f64::min);
        let end = rows().map(|row| row.end.unwrap_or(self.log.now)).fold(0., f64::max);
        self.span = if start.is_finite() { (start, end.max(start + 0.001)) } else { (0., 1.) };
    }

    /// The row that is chosen. Its place changes when others go.
    fn chosen_index(&self) -> Option<usize> {
        let (id, hop) = self.chosen.as_ref()?;
        let last = *self.log.by_id.get(id)?;
        let mut same = (0..=last).filter(|index| self.log.rows[*index].id == *id);
        same.nth(*hop)
    }

    fn choose(&mut self, index: usize, context: &Context) {
        let Some(row) = self.log.rows.get(index) else {
            return;
        };
        let hop = self.log.rows[..index].iter().filter(|other| other.id == row.id).count();
        let chosen = (row.id.clone(), hop);
        if self.chosen.as_ref() != Some(&chosen) {
            self.details.offset = 0.;
            self.chosen = Some(chosen);
        }
        self.load(context);
        self.is_dirty = true;
    }

    /// Asks for what the details need.
    fn load(&mut self, context: &Context) {
        let Some(row) = self.chosen_index().map(|index| &self.log.rows[index]) else {
            return;
        };
        let mut shared = self.shared.borrow_mut();
        if shared.loaded.id != row.id {
            shared.loaded = Loaded { id: row.id.clone(), ..Loaded::default() };
        }
        let wants_body = self.page == Page::Response
            && row.end.is_some()
            && !row.is_redirect
            && row.group != Group::Ws
            && shared.loaded.body.is_none();
        let wants_post =
            self.page == Page::Payload && row.has_post && !matches!(shared.loaded.post, Some(Ok(_)));
        // The answer can come at once.
        drop(shared);
        let id = row.id.clone();
        if wants_body {
            self.ask(context, "Network.getResponseBody", id, |loaded, answer| {
                loaded.body = Some(answer.map(|answer| bytes_in(&answer, "body")));
            });
        } else if wants_post {
            self.ask(context, "Network.getRequestPostData", id, |loaded, answer| {
                loaded.post = Some(answer.map(|answer| bytes_in(&answer, "postData")));
            });
        }
        self.version += 1;
    }

    fn ask(
        &self,
        context: &Context,
        method: &str,
        id: String,
        done: impl FnOnce(&mut Loaded, Result<Value, String>) + 'static,
    ) {
        let shared = self.shared.clone();
        context.ask(method, json!({ "requestId": id }), move |answer| {
            let mut shared = shared.borrow_mut();
            if shared.loaded.id == id {
                done(&mut shared.loaded, answer.map_err(|failure| failure.message));
                shared.is_dirty = true;
            }
        });
    }

    fn move_by(&mut self, by: isize, context: &Context) {
        self.arrange();
        if self.order.is_empty() {
            return;
        }
        let now = self.chosen_index();
        let now = now.and_then(|index| self.order.iter().position(|other| *other == index));
        let last = self.order.len() - 1;
        let next = match now {
            Some(now) => now.saturating_add_signed(by).min(last),
            None if by > 0 => 0,
            None => last,
        };
        self.table.show(next as f64 * ROW, (next + 1) as f64 * ROW);
        self.choose(self.order[next], context);
    }

    fn note(&self, text: &str) {
        let mut shared = self.shared.borrow_mut();
        shared.note = Some(text.into());
        shared.is_dirty = true;
    }

    fn copy_url(&self, context: &Context) {
        if let Some(index) = self.chosen_index() {
            context.copy(&self.log.rows[index].url);
            self.note("Copied the URL");
        }
    }

    fn copy_curl(&self, context: &Context) {
        let Some(row) = self.chosen_index().map(|index| self.log.rows[index].clone()) else {
            return;
        };
        let shared = self.shared.clone();
        let copy = move |post: Result<Option<Rc<[u8]>>, String>| {
            let text = match &post {
                Ok(post) => as_curl(&row.url, &row.method, &row.request, post.as_deref())
                    .ok_or("This address has no server"),
                // Without it, the command would do something else.
                Err(_) => Err("What was sent is not there any more"),
            };
            let mut shared = shared.borrow_mut();
            shared.note = Some(match text {
                Ok(text) => {
                    super::super::copy(&text);
                    "Copied as cURL. It can have your cookies in it.".into()
                }
                Err(error) => error.into(),
            });
            shared.is_dirty = true;
        };
        let Some(row) = self.chosen_index().map(|index| &self.log.rows[index]) else {
            return;
        };
        // After a redirect to a page, the data belongs to the first address.
        if !row.has_post {
            return copy(Ok(None));
        }
        context.ask("Network.getRequestPostData", json!({ "requestId": row.id }), move |answer| {
            let post = answer.map(|answer| Some(bytes_in(&answer, "postData")));
            copy(post.map_err(|failure| failure.message));
        });
    }

    fn copy_response(&self, context: &Context) {
        let Some(row) = self.chosen_index().map(|index| &self.log.rows[index]) else {
            return;
        };
        if row.is_redirect || row.group == Group::Ws {
            return self.note("There is no content to copy");
        }
        let shared = self.shared.clone();
        let params = json!({ "requestId": row.id });
        context.ask("Network.getResponseBody", params, move |answer| {
            let note = match answer {
                Ok(answer) if text_of(&answer, "body").is_empty() => "There is no content".into(),
                Ok(answer) => {
                    super::super::copy(text_of(&answer, "body"));
                    match answer.get("base64Encoded") {
                        Some(Value::Bool(true)) => "Copied the response in base64".into(),
                        _ => "Copied the response".into(),
                    }
                }
                Err(failure) => failure.message,
            };
            let mut shared = shared.borrow_mut();
            shared.note = Some(note);
            shared.is_dirty = true;
        });
    }

    fn totals(&self) -> String {
        let rows = || self.order.iter().map(|index| &self.log.rows[*index]);
        let transferred = rows().filter_map(|row| row.transferred).sum();
        let decoded = rows().filter_map(|row| row.decoded).sum();
        let all = self.log.rows.len();
        let count = match self.order.len() {
            shown if shown == all => format!("{all} requests"),
            shown => format!("{shown} of {all} requests"),
        };
        let mut text = format!("{count}   {} transferred   {} in all", bytes(transferred), bytes(decoded));
        if !self.order.is_empty() {
            text.push_str(&format!("   {}", duration(self.span.1 - self.span.0)));
        }
        text
    }

    // Drawing

    /// Draws words that can be pressed, in as many lines as they need. Returns where they end.
    fn buttons(&mut self, g: &mut Paint, area: Rect, all: &[(&str, bool, Press)]) -> f64 {
        let (mut x, mut y) = (area.x0 + 4., area.y0);
        for (text, is_on, press) in all {
            let width = g.width(text, 12.) + 14.;
            if x + width > area.x1 && x > area.x0 + 4. {
                (x, y) = (area.x0 + 4., y + LINE);
            }
            let place = Rect::new(x, y, x + width, y + LINE);
            if self.hover.is_some_and(|point| place.contains(point)) {
                g.round(place.inset((-1., -3.)), 4., HOVER);
            }
            let color = if *is_on { INK } else { MUTED };
            g.cell(text, Rect::new(x + 7., y, x + width, y + LINE), 12., color);
            if *is_on {
                g.block(x + 7., y + LINE - 3., width - 14., 2., MINT);
            }
            self.hits.add(place, *press);
            x += width;
        }
        y + LINE
    }

    fn draw_controls(&mut self, g: &mut Paint, area: Rect) -> f64 {
        let is_short = area.width() < 420.;
        let mut y = area.y0;
        g.block(area.x0, y, area.width(), TOOLBAR, BAR);
        let bar = Rect::new(area.x0, y, area.x1, y + TOOLBAR);
        let mut x = area.x0 + 4.;
        let pause = if self.log.is_paused { "Resume" } else { "Pause" };
        let color = if self.log.is_paused { GOLD } else { INK };
        for (text, color, press) in [(pause, color, Press::Pause), ("Clear", INK, Press::Clear)] {
            let place = super::ui::button(g, text, x, bar, color);
            self.hits.add(place, press);
            x = place.x1;
        }
        let (keep, cache) = match is_short {
            true => ("Preserve", "No cache"),
            false => ("Preserve log", "Disable cache"),
        };
        for (text, is_on, press) in [
            (keep, self.log.preserves, Press::Preserve),
            (cache, self.is_cache_off, Press::Cache),
        ] {
            let width = g.width(text, 12.) + 28.;
            let place = Rect::new(x, bar.y0, x + width, bar.y1);
            g.checkbox(Point::new(x + 10., bar.center().y), is_on);
            g.cell(text, Rect::new(x + 21., bar.y0, area.x1, bar.y1), 12., INK);
            self.hits.add(place, press);
            x += width;
        }
        y += TOOLBAR;
        let field = if area.x1 - x >= 220. {
            Rect::new(x + 8., bar.y0 + 1.5, area.x1 - 6., bar.y0 + 28.5)
        } else {
            y += TOOLBAR;
            g.block(area.x0, bar.y1, area.width(), TOOLBAR, BAR);
            Rect::new(area.x0 + 6., bar.y1 + 1., area.x1 - 6., bar.y1 + 28.)
        };
        if let Some(x) = self.pressed.take() {
            let at = Paint::position(g.fonts, &self.filter, field, g.scale, x);
            self.filter.move_to(at, false);
        }
        g.field(&self.filter, field, "Filter by address", self.is_typing);
        self.hits.add(field, Press::Filter);
        let groups = GROUPS.map(|(group, name)| (name, self.group == group, Press::Group(group)));
        let y = self.buttons(g, Rect { y0: y, ..area }, &groups);
        g.block(area.x0, y - 1., area.width(), 1., RULE);
        y
    }

    fn draw_table(&mut self, g: &mut Paint, area: Rect) {
        let columns = columns(area.width());
        g.block(area.x0, area.y0, area.width(), HEAD, BAR);
        for (column, x, width) in &columns {
            let x = area.x0 + x;
            let place = Rect::new(x, area.y0, x + width, area.y0 + HEAD);
            let is_sorted = self.sort.filter(|(other, _)| other == column);
            let color = if is_sorted.is_some() { INK } else { MUTED };
            let end = g.cell(column.title(), place.inset((-8., 0., -14., 0.)), SMALL, color);
            if let Some((_, is_descending)) = is_sorted {
                let (tip, base) = if is_descending { (2., -2.) } else { (-2., 2.) };
                let center = Point::new(end + 8., place.center().y);
                g.lines(center, &[&[(-3., base), (0., tip), (3., base)]], INK);
            }
            self.hits.add(place, Press::Sort(*column));
        }
        let list = Rect { y0: (area.y0 + HEAD).min(area.y1), ..area };
        g.block(area.x0, list.y0 - 1., area.width(), 1., RULE);
        self.table_area = list;
        self.table.fit(self.order.len() as f64 * ROW, list.height());
        if self.order.is_empty() {
            let text = match () {
                _ if !self.log.rows.is_empty() => "No request fits the filter",
                _ if self.log.is_paused => "Paused",
                _ => "Nothing yet. Reload the page to see all it asks for.",
            };
            let place = Rect::new(list.x0 + 10., list.y0 + 6., list.x1 - 6., list.y0 + 6. + ROW);
            g.cell(text, place, TEXT, MUTED);
            return;
        }
        let chosen = self.chosen_index();
        let mut hits = std::mem::take(&mut self.hits);
        g.within(list, |g| {
            for at in self.table.rows(ROW, self.order.len()) {
                let index = self.order[at];
                let row = &self.log.rows[index];
                let y = list.y0 + at as f64 * ROW - self.table.offset;
                let place = Rect::new(list.x0, y, list.x1, y + ROW);
                if chosen == Some(index) {
                    g.fill(place, CHOSEN);
                } else if self.hover.is_some_and(|point| {
                    place.contains(point) && list.contains(point)
                }) {
                    g.fill(place, HOVER);
                }
                // Not what sticks out below the header.
                let part = place.intersect(list);
                if part.height() > 0. {
                    hits.add(part, Press::Row(index));
                }
                let is_bad = matches!(row.status, Status::Blocked | Status::Failed)
                    || matches!(row.status, Status::Code(400..));
                for (column, x, width) in &columns {
                    let x = list.x0 + x;
                    let cell = Rect::new(x + 8., y, x + width - 4., y + ROW);
                    let (text, color) = match column {
                        Column::Name => {
                            let color = if is_bad { RED } else { INK };
                            g.cell(&row.name, cell, TEXT, color);
                            continue;
                        }
                        Column::Waterfall => {
                            draw_bar(g, cell, row, self.span, self.log.now);
                            continue;
                        }
                        Column::Status => row.status(),
                        Column::Type => (row.kind.to_lowercase(), row.group.color()),
                        Column::Size => (row.size(), MUTED),
                        Column::Time => {
                            (row.time().map_or_else(|| "…".into(), duration), MUTED)
                        }
                    };
                    g.cell(&text, cell, 12., color);
                }
            }
        });
        self.hits = hits;
        g.scrollbar(list, &self.table);
    }

    fn draw_details(&mut self, g: &mut Paint, area: Rect, index: usize) {
        g.block(area.x0, area.y0, area.width(), area.height().min(LINE * 2.), BAR);
        let is_talk = self.log.rows[index].group == Group::Ws;
        let pages = PAGES.map(|(page, name)| {
            let name = if is_talk && page == Page::Response { "Messages" } else { name };
            (name, self.page == page, Press::Page(page))
        });
        let bar = Rect { x1: area.x1 - 26., ..area };
        let y = self.buttons(g, bar, &pages);
        let close = Rect::new(area.x1 - 26., area.y0, area.x1, area.y0 + LINE);
        g.lines(close.center(), crate::strip::CROSS, MUTED);
        self.hits.add(close, Press::Close);
        let copies = [
            ("Copy URL", false, Press::CopyUrl),
            ("Copy as cURL", false, Press::CopyCurl),
            ("Copy response", false, Press::CopyResponse),
        ];
        let y = self.buttons(g, Rect { y0: y, ..area }, &copies).min(area.y1);
        g.block(area.x0, y - 1., area.width(), 1., RULE);
        let place = Rect { y0: y, ..area };
        self.details_area = place;
        if self.page == Page::Timing {
            self.details.fit(0., place.height());
            return draw_timing(g, place, &self.log.rows[index]);
        }
        let letter = g.width("0000000000", 12.) / 10.;
        let room = ((area.width() - 24.) / letter.max(1.)) as usize;
        let Some(chosen) = self.chosen.clone() else { return };
        let made = (chosen, self.page, room, self.version);
        if self.made.as_ref() != Some(&made) {
            let shared = self.shared.borrow();
            self.lines = details(&self.log.rows[index], self.page, &shared.loaded, room);
            self.made = Some(made);
        }
        self.details.fit(self.lines.len() as f64 * ROW + 8., place.height());
        g.within(place, |g| {
            for at in self.details.rows(ROW, self.lines.len()) {
                let line = &self.lines[at];
                let y = place.y0 + 4. + at as f64 * ROW - self.details.offset;
                let cell = Rect::new(place.x0 + 10., y, place.x1 - 8., y + ROW);
                if line.is_title {
                    g.cell(&line.text.to_uppercase(), cell, SMALL, MINT);
                    continue;
                }
                let x = match line.name.is_empty() {
                    true => cell.x0,
                    false => g.cell(&line.name, cell, 12., BLUE),
                };
                g.cell(&line.text, Rect { x0: x.min(cell.x1), ..cell }, 12., line.color);
            }
        });
        g.scrollbar(place, &self.details);
    }
}

/// A request in the waterfall: until it is answered, and the rest.
fn draw_bar(g: &mut Paint, area: Rect, row: &Row, (start, end): (f64, f64), now: f64) {
    let x = |time: f64| {
        area.x0 + (area.width() - 2.) * ((time - start) / (end - start)).clamp(0., 1.)
    };
    let last = row.end.unwrap_or(now).max(row.start);
    let middle = row.answered.unwrap_or(last).clamp(row.start, last);
    let y = area.center().y - 3.5;
    let color = match row.status {
        Status::Blocked | Status::Failed => RED,
        _ => row.group.color(),
    };
    let (x0, x1, x2) = (x(row.start), x(middle), x(last));
    g.block(x0, y + 2., (x1 - x0).max(1.), 3., color);
    g.block(x1, y, (x2 - x1).max(1.), 7., color);
}

fn draw_timing(g: &mut Paint, area: Rect, row: &Row) {
    let phases = phases(row);
    let start = row.start;
    let end = phases.last().map_or(start, |phase| phase.2);
    let line = |y: f64| Rect::new(area.x0 + 10., y, area.x1 - 10., y + ROW);
    g.within(area, |g| {
        let mut y = area.y0 + 6.;
        for (name, from, until, color) in phases {
            let place = line(y);
            let time = duration(until - from);
            let width = g.width(&time, 12.);
            g.cell(name, Rect { x1: place.x1 - width - 8., ..place }, 12., INK);
            g.cell(&time, Rect { x0: place.x1 - width - 1., x1: place.x1 + 2., ..place }, 12., INK);
            let scale = (place.width()) / (end - start).max(1e-6);
            g.block(place.x0, y + ROW + 2., place.width(), 5., BAR);
            let x = place.x0 + (from - start) * scale;
            g.block(x, y + ROW + 2., ((until - from) * scale).max(1.), 5., color);
            y += ROW + 14.;
        }
        let total = match row.end {
            Some(_) => format!("Total {}", duration(end - start)),
            None => "Not complete yet".into(),
        };
        g.cell(&total, line(y), 12., INK);
        y += ROW;
        if row.sent.is_some() {
            g.cell("Connecting is part of the waiting", line(y), SMALL, MUTED);
        } else if row.end.is_some() {
            g.cell("Nothing was sent to a server", line(y), SMALL, MUTED);
        }
    });
}

impl Tool for Network {
    fn draw(&mut self, g: &mut Paint, area: Rect) {
        self.is_dirty = false;
        if std::mem::take(&mut self.shared.borrow_mut().is_dirty) {
            self.version += 1;
        }
        self.arrange();
        self.hits.clear();
        let top = self.draw_controls(g, area).min(area.y1);
        let foot = (area.y1 - FOOT).max(top);
        let rest = Rect::new(area.x0, top, area.x1, foot);
        self.details_area = Rect::ZERO;
        match self.chosen_index() {
            Some(index) => {
                let (table, details) = self.split.place(g, rest);
                self.draw_table(g, table);
                self.draw_details(g, details, index);
            }
            None => self.draw_table(g, rest),
        }
        g.block(area.x0, foot, area.width(), area.y1 - foot, BAR);
        let place = Rect::new(area.x0 + 8., foot, area.x1 - 6., area.y1);
        g.cell(&self.totals(), place, SMALL, MUTED);
    }

    fn is_dirty(&self) -> bool {
        self.is_dirty || self.shared.borrow().is_dirty
    }

    fn page_changed(&mut self, context: &Context) {
        // The events have said already which requests belong to the last page.
        self.start(context);
    }

    fn shown(&mut self, context: &Context) {
        self.start(context);
    }

    fn event(&mut self, event: &Event, context: &Context) {
        if self.tab != Some(event.tab) || !self.log.take(&event.method, &event.params) {
            return;
        }
        self.changed();
        if event.method == "Network.loadingFinished" {
            let chosen = self.chosen.as_ref().map(|(id, _)| id.as_str());
            if chosen == Some(text_of(&event.params, "requestId")) {
                self.load(context);
            }
        }
    }

    fn press(&mut self, point: Point, context: &Context) {
        self.is_dirty = true;
        self.shared.borrow_mut().note = None;
        self.is_typing = false;
        if self.chosen.is_some() && self.split.press(point) {
            return;
        }
        let Some(press) = self.hits.at(point) else {
            return;
        };
        match press {
            Press::Pause => self.log.is_paused = !self.log.is_paused,
            Press::Clear => self.clear(),
            Press::Preserve => self.log.preserves = !self.log.preserves,
            Press::Cache => {
                self.is_cache_off = !self.is_cache_off;
                self.tell_cache(context);
            }
            Press::Filter => {
                self.is_typing = true;
                if context.clicks == 2 {
                    self.filter.select_all();
                } else {
                    self.pressed = Some(point.x);
                }
            }
            Press::Group(group) => {
                self.group = group;
                self.table.offset = 0.;
                self.is_order_old = true;
            }
            Press::Sort(column) => {
                self.sort = match self.sort {
                    Some((other, false)) if other == column => Some((column, true)),
                    Some((other, true)) if other == column => None,
                    _ => Some((column, false)),
                };
                self.is_order_old = true;
            }
            Press::Row(index) => self.choose(index, context),
            Press::Page(page) => {
                self.page = page;
                self.details.offset = 0.;
                self.load(context);
            }
            Press::CopyUrl => self.copy_url(context),
            Press::CopyCurl => self.copy_curl(context),
            Press::CopyResponse => self.copy_response(context),
            Press::Close => self.chosen = None,
        }
    }

    fn point(&mut self, point: Option<Point>, _: &Context) {
        if let Some(point) = point
            && self.split.drag(point)
        {
            self.is_dirty = true;
        }
        // Only what is under the mouse looks different.
        let under = |point: Option<Point>| point.and_then(|point| self.hits.at(point));
        if under(point) != under(self.hover) {
            self.is_dirty = true;
        }
        self.hover = point;
    }

    fn release(&mut self, _: &Context) {
        self.split.release();
    }

    fn scroll(&mut self, point: Point, by: (f64, f64), _: &Context) {
        let scroll = match self.details_area.contains(point) {
            true => &mut self.details,
            false => &mut self.table,
        };
        self.is_dirty |= scroll.by(by.1);
    }

    fn key(&mut self, event: &KeyEvent, context: &Context) -> bool {
        self.is_dirty = true;
        let has_command = keys::has_command(context.modifiers);
        if has_command
            && let Key::Character(key) = &event.logical_key
            && key.eq_ignore_ascii_case("f")
        {
            self.is_typing = true;
            self.filter.select_all();
            return true;
        }
        let page = ((self.table_area.height() / ROW) as isize - 1).max(1);
        let by = match event.logical_key {
            Key::Named(NamedKey::ArrowUp) => Some(-1),
            Key::Named(NamedKey::ArrowDown) => Some(1),
            Key::Named(NamedKey::PageUp) => Some(-page),
            Key::Named(NamedKey::PageDown) => Some(page),
            Key::Named(NamedKey::Home) if !self.is_typing => Some(isize::MIN),
            Key::Named(NamedKey::End) if !self.is_typing => Some(isize::MAX),
            _ => None,
        };
        if let Some(by) = by {
            self.move_by(by, context);
            return true;
        }
        if self.is_typing {
            match type_into(&mut self.filter, event, context.modifiers) {
                Typed::Changed => {
                    self.is_order_old = true;
                    self.table.offset = 0.;
                }
                Typed::Cancelled if !self.filter.text().is_empty() => {
                    self.filter.set("");
                    self.is_order_old = true;
                }
                Typed::Done | Typed::Cancelled => self.is_typing = false,
                Typed::Tab => {
                    self.is_typing = false;
                    return false;
                }
                Typed::Moved => {}
            }
            return true;
        }
        match &event.logical_key {
            Key::Named(NamedKey::Escape) if self.chosen.is_some() => self.chosen = None,
            Key::Character(key) if has_command && key.eq_ignore_ascii_case("c") => {
                self.copy_url(context);
            }
            _ => return false,
        }
        true
    }

    fn wants_key(&self, event: &KeyEvent, modifiers: winit::keyboard::ModifiersState) -> bool {
        super::ui::is_find(event, modifiers)
    }

    fn insert(&mut self, text: &str, _: &Context) {
        if self.is_typing {
            self.filter.insert(text);
            self.is_order_old = true;
            self.is_dirty = true;
        }
    }

    fn blur(&mut self, _: &Context) {
        self.is_typing = false;
        self.is_dirty = true;
    }

    fn status(&self) -> Option<String> {
        self.shared.borrow().note.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(id: &str, url: &str, kind: &str, time: f64) -> Value {
        json!({
            "requestId": id, "timestamp": time, "type": kind, "frameId": "main",
            "request": { "url": url, "method": "GET", "headers": { "accept": "*/*" } },
        })
    }

    fn answered(id: &str, status: u16) -> Value {
        let response = json!({
            "status": status, "statusText": "", "mimeType": "text/html",
            "headers": { "set-cookie": "a=1; Secure\nb=2" },
        });
        json!({ "requestId": id, "timestamp": 2., "response": response })
    }

    fn log() -> Log {
        Log { main_frame: "main".into(), ..Log::default() }
    }

    fn take(log: &mut Log, method: &str, params: &Value) -> bool {
        log.take(&format!("Network.{method}"), params)
    }

    #[test]
    fn a_new_page_takes_the_place_of_the_last_one() {
        for preserves in [false, true] {
            let mut log = log();
            log.preserves = preserves;
            take(&mut log, "requestWillBeSent", &asked("old", "http://a/x.js", "Script", 0.));
            take(&mut log, "requestWillBeSent", &asked("page", "http://a/", "Document", 1.));
            // Until there is an answer, the old page is there.
            assert_eq!(log.rows.len(), 2);
            take(&mut log, "responseReceived", &answered("page", 200));
            assert_eq!(log.rows.len(), if preserves { 2 } else { 1 });
            assert_eq!(log.rows[log.by_id["page"]].status, Status::Code(200));
        }
    }

    #[test]
    fn a_download_leaves_the_rows() {
        let mut log = log();
        take(&mut log, "requestWillBeSent", &asked("old", "http://a/x.js", "Script", 0.));
        take(&mut log, "requestWillBeSent", &asked("page", "http://a/zip", "Document", 1.));
        let mut answer = answered("page", 200);
        answer["isDownload"] = true.into();
        take(&mut log, "responseReceived", &answer);
        assert_eq!(log.rows.len(), 2);
    }

    #[test]
    fn each_address_of_a_request_has_a_row() {
        let mut log = log();
        take(&mut log, "requestWillBeSent", &asked("1", "http://a/one", "Fetch", 0.));
        let mut next = asked("1", "http://a/two", "Fetch", 1.);
        next["redirectResponse"] = answered("1", 302)["response"].clone();
        take(&mut log, "requestWillBeSent", &next);
        take(&mut log, "responseReceived", &answered("1", 200));
        let size = json!({ "requestId": "1", "timestamp": 3., "encodedDataLength": 10 });
        take(&mut log, "loadingFinished", &size);
        let seen: Vec<_> = log.rows.iter().map(|row| (&*row.name, row.status.clone())).collect();
        assert_eq!(seen, [("one", Status::Code(302)), ("two", Status::Code(200))]);
        assert_eq!((log.rows[0].time(), log.rows[1].time()), (Some(1.), Some(2.)));
        assert_eq!(log.rows[1].transferred, Some(10));
    }

    #[test]
    fn while_paused_only_known_requests_go_on() {
        let mut log = log();
        take(&mut log, "requestWillBeSent", &asked("1", "http://a/1", "Fetch", 0.));
        log.is_paused = true;
        assert!(!take(&mut log, "requestWillBeSent", &asked("2", "http://a/2", "Fetch", 0.)));
        assert!(!take(&mut log, "responseReceived", &answered("2", 200)));
        assert!(take(&mut log, "responseReceived", &answered("1", 200)));
        assert_eq!(log.rows.len(), 1);
    }

    #[test]
    fn failures_say_why() {
        let mut log = log();
        for (id, more, status) in [
            ("1", json!({ "blockedReason": "csp" }), Status::Blocked),
            ("2", json!({ "canceled": true }), Status::Cancelled),
            ("3", json!({}), Status::Failed),
        ] {
            take(&mut log, "requestWillBeSent", &asked(id, "http://a/", "Image", 0.));
            let mut params = json!({ "requestId": id, "errorText": "because", "timestamp": 1. });
            params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            take(&mut log, "loadingFailed", &params);
            assert_eq!(log.rows[log.by_id[id]].status, status);
        }
    }

    #[test]
    fn there_is_a_limit_for_rows() {
        let mut log = log();
        for index in 0..MOST_ROWS + 5 {
            let id = index.to_string();
            take(&mut log, "requestWillBeSent", &asked(&id, "http://a/", "Image", index as f64));
        }
        assert!(log.rows.len() <= MOST_ROWS);
        let last = (MOST_ROWS + 4).to_string();
        assert_eq!(log.rows[log.by_id[&last]].id, last);
        assert!(!log.by_id.contains_key("0"));
    }

    #[test]
    fn rows_are_filtered_and_sorted() {
        let row = |url: &str, kind: &str, size| Row {
            name: name_of(url),
            haystack: url.to_lowercase(),
            group: Group::of(kind),
            transferred: Some(size),
            ..Row::default()
        };
        let rows = [
            row("http://a.test/B.js", "Script", 3),
            row("http://b.test/a.css", "Stylesheet", 9),
            row("http://a.test/c.js", "Script", 1),
        ];
        assert_eq!(arrange(&rows, Group::All, "", None), [0, 1, 2]);
        assert_eq!(arrange(&rows, Group::Js, "", None), [0, 2]);
        assert_eq!(arrange(&rows, Group::All, "A.TEST -c.js", None), [0]);
        assert_eq!(arrange(&rows, Group::All, "", Some((Column::Size, false))), [2, 0, 1]);
        assert_eq!(arrange(&rows, Group::All, "", Some((Column::Size, true))), [1, 0, 2]);
    }

    #[test]
    fn narrow_tables_lose_columns() {
        let shown = |width| columns(width).iter().map(|(column, ..)| *column).collect::<Vec<_>>();
        assert_eq!(shown(480.).len(), 6);
        assert_eq!(shown(479.), [Column::Name, Column::Status, Column::Size, Column::Time]);
        assert_eq!(shown(320.), [Column::Name, Column::Status, Column::Time]);
        for width in [320., 479., 480., 1600.] {
            let (_, x, last) = *columns(width).last().unwrap();
            assert!(x + last <= width + 0.01);
        }
    }

    #[test]
    fn names_are_short() {
        assert_eq!(name_of("https://a.test/x/y.js?v=1"), "y.js?v=1");
        assert_eq!(name_of("https://a.test/x/"), "x");
        assert_eq!(name_of("https://a.test/"), "a.test");
        assert_eq!(name_of("https://a.test"), "a.test");
        assert!(name_of(&format!("data:text/plain,{}", "x".repeat(500))).len() < 80);
    }

    #[test]
    fn json_keeps_its_numbers_and_order() {
        let text = r#"{"b":12345678901234567890.10,"a":[ ],"c":[1,{"d":"x,\"{y"}]}"#;
        let nice = "{\n  \"b\": 12345678901234567890.10,\n  \"a\": [],\n  \"c\": [\n    1,\n    {\n      \"d\": \"x,\\\"{y\"\n    }\n  ]\n}";
        assert_eq!(indent(text, 10_000).as_deref(), Some(nice));
        assert_eq!(indent("{oops", 10_000), None);
        assert_eq!(indent(&"[".repeat(100_000), 10_000), None);
        let long = format!("[{}1]", "1,".repeat(50_000));
        assert!(indent(&long, 1000).unwrap().len() < 1100);
    }

    /// What a shell makes of a command, with a `curl` that only says what it got.
    #[cfg(unix)]
    fn run(command: &str) -> (Vec<String>, Vec<u8>) {
        let folder = std::env::temp_dir().join(format!("curl-{:?}", std::thread::current().id()));
        std::fs::create_dir_all(&folder).unwrap();
        let script = format!(
            "curl() {{ for a; do printf '%s\\0' \"$a\"; done > args; \
             case \"$*\" in *'--data-binary @-'*) cat > input;; esac; }}\n{command}\n"
        );
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .current_dir(&folder)
            .output()
            .unwrap();
        assert!(output.status.success() && output.stderr.is_empty(), "{command}\n{output:?}");
        let arguments = std::fs::read(folder.join("args")).unwrap();
        let input = std::fs::read(folder.join("input")).unwrap_or_default();
        // Nothing else has happened there.
        let files = std::fs::read_dir(&folder).unwrap().count();
        assert!(files <= 2, "{command}");
        std::fs::remove_dir_all(&folder).unwrap();
        let mut arguments: Vec<_> = arguments
            .split(|byte| *byte == 0)
            .map(|argument| String::from_utf8(argument.to_vec()).unwrap())
            .collect();
        arguments.pop();
        (arguments, input)
    }

    #[cfg(unix)]
    #[test]
    fn hostile_values_stay_values_in_a_shell() {
        let evil = [
            "'; touch owned; '",
            "$(touch owned)",
            "`touch owned`",
            "\\'; touch owned #",
            "a'\"'\"'; touch owned; \"",
            "!! & | > owned < owned * ? ~ {a,b}",
        ];
        for text in evil {
            let url = format!("https://a.test/?q={text}");
            let headers = vec![("x-test".to_owned(), text.to_owned())];
            let command = as_curl(&url, text, &headers, Some(text.as_bytes())).unwrap();
            let (arguments, _) = run(&command);
            assert_eq!(arguments[0], url);
            for wanted in [text, &format!("x-test: {text}")] {
                assert!(arguments.iter().any(|argument| argument == wanted), "{arguments:?}");
            }
            assert!(arguments.contains(&"--data-raw".to_owned()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn no_command_has_control_characters() {
        let body: Vec<u8> = (0..=255).chain(*b"%s'\n\x1b[201~\x03touch owned\n").collect();
        let headers = vec![("x".to_owned(), "a\x1b[201~\r\ntouch owned\n".to_owned())];
        let url = "https://a.test/\x03\ntouch owned";
        let command = as_curl(url, "PO\nST", &headers, Some(&body)).unwrap();
        assert!(command.replace(" \\\n", "").chars().all(|letter| !letter.is_control()));
        assert_eq!(run(&command).1, body);
    }

    #[test]
    fn commands_are_as_short_as_they_can_be() {
        let headers = vec![
            ("accept-encoding".to_owned(), "gzip".to_owned()),
            ("content-length".to_owned(), "3".to_owned()),
            ("x-empty".to_owned(), String::new()),
            ("@/etc/passwd".to_owned(), String::new()),
        ];
        let command = as_curl("http://a.test/[1]", "GET", &headers, None).unwrap();
        let wanted = "curl 'http://a.test/[1]' \\\n  --globoff \\\n  --compressed \\\n  -H 'x-empty;'";
        assert_eq!(command, wanted);
        let command = as_curl("http://a.test/", "POST", &Headers::new(), Some(b"@file")).unwrap();
        assert_eq!(command, "curl 'http://a.test/' \\\n  --data-raw '@file'");
        assert_eq!(as_curl("data:text/plain,x", "GET", &headers, None), None);
        assert_eq!(as_curl("file:///etc/passwd", "GET", &headers, None), None);
    }

    #[test]
    fn details_fit_their_room() {
        let mut row = Row {
            url: format!("https://a.test/?name=a%20b&long={}", "x".repeat(300)),
            method: "GET".into(),
            ..Row::default()
        };
        fill_in(&mut row, &answered("1", 200)["response"]);
        for page in [Page::Headers, Page::Payload, Page::Response, Page::Cookies] {
            for line in details(&row, page, &Loaded::default(), 40) {
                assert!(line.is_title || line.name.chars().count() + line.text.chars().count() <= 40);
            }
        }
        let payload = details(&row, Page::Payload, &Loaded::default(), 40);
        assert_eq!((&*payload[1].name, &*payload[1].text), ("name: ", "a b"));
        let cookies = details(&row, Page::Cookies, &Loaded::default(), 40);
        let names: Vec<_> = cookies.iter().map(|line| &*line.name).collect();
        assert_eq!(names, ["", "a: ", "", "b: "]);
    }

    #[test]
    fn phases_follow_each_other() {
        let row = Row {
            start: 1.,
            sent: Some(1.5),
            answered: Some(2.),
            end: Some(4.),
            ..Row::default()
        };
        let times: Vec<_> = phases(&row).iter().map(|(_, from, until, _)| (*from, *until)).collect();
        assert_eq!(times, [(1., 1.5), (1.5, 2.), (2., 4.)]);
        assert_eq!(duration(0.0042), "4.2 ms");
        assert_eq!(duration(0.25), "250 ms");
        assert_eq!(duration(2.5), "2.50 s");
        assert_eq!(bytes(1500), "1.5 kB");
    }
}
