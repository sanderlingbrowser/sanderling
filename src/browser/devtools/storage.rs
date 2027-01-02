//! The storage viewer: a tree with all that the page and its frames store, a table with what is in
//! the chosen place, and the whole value of the chosen row. Nothing that pages store gets into the
//! browser's files or logs from here.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use serde::de::IgnoredAny;
use serde_json::{Value, json};
use url::Url;
use vello_cpu::kurbo::{Point, Rect};
use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use super::ui::{
    BAR, BG, BLUE, CHOSEN, Context, HOVER, Hits, INK, MINT, MUTED, Paint, RED, ROW, RULE,
    SMALL, Scroll, Split, TEXT, TOOLBAR, Tool, Typed, button, type_into,
};
use crate::inspect::{Answer, Event};
use crate::keys;
use crate::text_field::TextField;

/// How many records of a database are asked for at once.
const PAGE: usize = 200;
/// More than this is only shown, as a text box would be slow with it.
const LONGEST_EDITED: usize = 20_000;
/// Pages can have any number of frames and databases.
const MOST_ORIGINS: usize = 100;
const MOST_DATABASES: usize = 1000;
/// How much of a value is laid out for reading, in bytes.
const LONGEST_SHOWN: usize = 4_000_000;
const HEADER: f64 = 22.;

const COOKIE_COLUMNS: &[(&str, f64)] = &[
    ("Name", 160.),
    ("Value", 220.),
    ("Domain", 140.),
    ("Path", 70.),
    ("Expires (UTC)", 150.),
    ("Size", 50.),
    ("HttpOnly", 70.),
    ("Secure", 60.),
    ("SameSite", 75.),
    ("Partition", 170.),
];
const VALUE: usize = 1;
const DOMAIN: usize = 2;
const PATH: usize = 3;
const EXPIRES: usize = 4;
const HTTP_ONLY: usize = 6;
const SECURE: usize = 7;
const SAME_SITE: usize = 8;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Kind {
    Cookies,
    Local,
    Session,
    Databases,
    Caches,
}

impl Kind {
    const ALL: [Self; 5] =
        [Self::Cookies, Self::Local, Self::Session, Self::Databases, Self::Caches];

    fn title(self) -> &'static str {
        match self {
            Self::Cookies => "Cookies",
            Self::Local => "Local storage",
            Self::Session => "Session storage",
            Self::Databases => "IndexedDB",
            Self::Caches => "Cache storage",
        }
    }
}

/// A line of the tree. Without an origin, it is the title above those of its kind.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Place {
    kind: Kind,
    origin: String,
    database: Option<String>,
    store: Option<String>,
}

impl Place {
    fn new(kind: Kind, origin: &str) -> Self {
        Self { kind, origin: origin.into(), database: None, store: None }
    }

    fn depth(&self) -> usize {
        usize::from(!self.origin.is_empty())
            + usize::from(self.database.is_some())
            + usize::from(self.store.is_some())
    }

    fn title(&self) -> &str {
        let name = self.store.as_ref().or(self.database.as_ref());
        match name {
            Some(name) if name.is_empty() => "(no name)",
            Some(name) => name,
            None if self.origin.is_empty() => self.kind.title(),
            None => &self.origin,
        }
    }

    fn parent(&self) -> Option<Self> {
        let mut parent = self.clone();
        if parent.store.take().is_none() && parent.database.take().is_none() {
            if self.origin.is_empty() {
                return None;
            }
            parent.origin.clear();
        }
        Some(parent)
    }

    fn can_open(&self) -> bool {
        self.origin.is_empty() || self.kind == Kind::Databases && self.store.is_none()
    }

    fn is_items(&self) -> bool {
        matches!(self.kind, Kind::Local | Kind::Session)
    }

    fn columns(&self) -> &'static [(&'static str, f64)] {
        match self.kind {
            _ if self.origin.is_empty() => &[],
            Kind::Cookies => COOKIE_COLUMNS,
            Kind::Local | Kind::Session => &[("Key", 160.), ("Value", 300.)],
            Kind::Caches => &[("Cache", 300.)],
            Kind::Databases if self.store.is_some() => &[("Key", 140.), ("Value", 320.)],
            Kind::Databases if self.database.is_some() => {
                &[("Object store", 160.), ("Key path", 120.), ("Own numbers", 90.), ("Indexes", 200.)]
            }
            Kind::Databases => &[("Database", 300.)],
        }
    }
}

/// An origin among the tab's frames. The one of the page itself is the first.
#[derive(Clone, Debug, PartialEq)]
struct Origin {
    name: String,
    /// The first frame with it, which answers for it.
    frame: Option<String>,
    addresses: Vec<String>,
}

fn origins_of(frames: &[(Option<String>, String)]) -> Vec<Origin> {
    let mut origins: Vec<Origin> = Vec::new();
    for (frame, address) in frames {
        let Ok(url) = Url::parse(address) else { continue };
        let name = match (url.scheme(), url.host_str()) {
            ("http" | "https", _) => url.origin().ascii_serialization(),
            ("chrome-extension", Some(host)) => format!("chrome-extension://{host}"),
            // They store nothing, or have the origin of the page around them.
            _ => continue,
        };
        let known = origins.iter().position(|origin| origin.name == name);
        match known {
            Some(index) => {
                let origin = &mut origins[index];
                if !origin.addresses.contains(address) {
                    origin.addresses.push(address.clone());
                }
            }
            None if origins.len() < MOST_ORIGINS => origins.push(Origin {
                name,
                frame: frame.clone(),
                addresses: vec![address.clone()],
            }),
            None => {}
        }
    }
    origins
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Row {
    /// Stays the same when the row is loaded again.
    id: String,
    cells: Vec<String>,
    /// For a cookie, all about it. For a record, its key.
    data: Value,
}

fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn array_of(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// Which cookie it is, whatever its value.
fn cookie_id(cookie: &Value) -> String {
    let domain = text_of(&cookie["domain"]);
    let domain = domain.trim_start_matches('.');
    json!([cookie["name"], domain, cookie["path"], cookie.get("partitionKey")]).to_string()
}

fn cookie_rows(answer: &Value) -> Vec<Row> {
    let row = |cookie: &Value| {
        let tick = |name: &str| if cookie[name] == true { "✓" } else { "" }.to_owned();
        let partition = &cookie["partitionKey"];
        let cells = vec![
            text_of(&cookie["name"]),
            text_of(&cookie["value"]),
            text_of(&cookie["domain"]),
            text_of(&cookie["path"]),
            expiry_text(cookie["expires"].as_f64().unwrap_or(-1.)),
            cookie["size"].to_string(),
            tick("httpOnly"),
            tick("secure"),
            text_of(&cookie["sameSite"]),
            text_of(&partition["topLevelSite"]),
        ];
        Row { id: cookie_id(cookie), cells, data: cookie.clone() }
    };
    array_of(&answer["cookies"]).map(row).collect()
}

fn item_rows(answer: &Value) -> Vec<Row> {
    let row = |entry: &Value| Row {
        id: text_of(&entry[0]),
        cells: vec![text_of(&entry[0]), text_of(&entry[1])],
        data: Value::Null,
    };
    array_of(&answer["entries"]).map(row).collect()
}

fn record_rows(answer: &Value) -> Vec<Row> {
    let row = |entry: &Value| {
        let key = &entry["encodedKey"];
        let cell = |name: &str| text_of(&entry[name]["description"]);
        Row { id: key.to_string(), cells: vec![cell("primaryKey"), cell("value")], data: key.clone() }
    };
    array_of(&answer["objectStoreDataEntries"]).map(row).collect()
}

fn key_path(path: &Value) -> String {
    match path["type"].as_str() {
        Some("string") => text_of(&path["string"]),
        Some("array") => {
            let parts: Vec<_> = array_of(&path["array"]).map(text_of).collect();
            format!("[{}]", parts.join(", "))
        }
        _ => String::new(),
    }
}

fn store_rows(answer: &Value) -> Vec<Row> {
    let row = |store: &Value| {
        let index = |index: &Value| {
            let mut text = format!("{} ({}", text_of(&index["name"]), key_path(&index["keyPath"]));
            for (name, word) in [("unique", ", unique"), ("multiEntry", ", for each entry")] {
                if index[name] == true {
                    text += word;
                }
            }
            text + ")"
        };
        let indexes: Vec<_> = array_of(&store["indexes"]).map(index).collect();
        let numbers = if store["autoIncrement"] == true { "✓" } else { "" };
        let name = text_of(&store["name"]);
        Row {
            id: name.clone(),
            cells: vec![name, key_path(&store["keyPath"]), numbers.into(), indexes.join(", ")],
            data: Value::Null,
        }
    };
    array_of(&answer["databaseWithObjectStores"]["objectStores"]).map(row).collect()
}

fn name_rows<'a>(names: impl Iterator<Item = &'a String>) -> Vec<Row> {
    let row = |name: &String| Row {
        id: name.clone(),
        cells: vec![name.clone()],
        data: Value::Null,
    };
    names.map(row).collect()
}

// Changing cookies

fn expiry_text(end: f64) -> String {
    if end < 0. {
        return "Session".into();
    }
    match chrono::DateTime::from_timestamp(end as i64, 0) {
        Some(date) => date.format("%Y-%m-%d %H:%M:%S").to_string(),
        None => "?".into(),
    }
}

/// In seconds, or -1 for the end of the session.
fn parse_expiry(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("session") {
        return Some(-1.);
    }
    if let Ok(date) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(date.timestamp() as f64);
    }
    let text = text.replace('T', " ");
    let date = ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"]
        .iter()
        .find_map(|format| chrono::NaiveDateTime::parse_from_str(&text, format).ok())
        .or_else(|| {
            let day = chrono::NaiveDate::parse_from_str(&text, "%Y-%m-%d").ok()?;
            day.and_hms_opt(0, 0, 0)
        })?;
    Some(date.and_utc().timestamp() as f64)
}

/// The parameters of `Network.setCookie` for a cookie as it is.
fn cookie_params(cookie: &Value, origin: &str) -> Value {
    let mut params = json!({ "url": origin });
    for name in [
        "name", "value", "path", "secure", "httpOnly", "sameSite", "expires", "partitionKey",
    ] {
        if let Some(value) = cookie.get(name) {
            params[name] = value.clone();
        }
    }
    // Only with a dot it also goes to the domains below.
    if let Some(domain) = cookie["domain"].as_str().filter(|domain| domain.starts_with('.')) {
        params["domain"] = domain.into();
    }
    params
}

/// The same with another text in one of the columns.
fn changed_cookie(
    cookie: &Value,
    origin: &str,
    column: usize,
    text: &str,
) -> Result<Value, &'static str> {
    let mut params = cookie_params(cookie, origin);
    match column {
        0 => params["name"] = text.into(),
        VALUE => params["value"] = text.into(),
        DOMAIN => {
            let host = Url::parse(origin).ok();
            let is_host = host.as_ref().and_then(Url::host_str) == Some(text.trim());
            let changes = params.as_object_mut().ok_or("Not a cookie")?;
            changes.remove("domain");
            if !is_host && !text.trim().is_empty() {
                changes.insert("domain".into(), text.trim().into());
            }
        }
        PATH => params["path"] = text.trim().into(),
        EXPIRES => {
            let end = parse_expiry(text).ok_or("Use a date such as 2030-01-31 12:00, or Session")?;
            params["expires"] = end.into();
        }
        HTTP_ONLY => params["httpOnly"] = (cookie["httpOnly"] != true).into(),
        SECURE => params["secure"] = (cookie["secure"] != true).into(),
        SAME_SITE => {
            let known = ["None", "Lax", "Strict"];
            let known = known.iter().find(|known| known.eq_ignore_ascii_case(text.trim()));
            let changes = params.as_object_mut().ok_or("Not a cookie")?;
            changes.remove("sameSite");
            match known {
                Some(known) => drop(changes.insert("sameSite".into(), (*known).into())),
                None if text.trim().is_empty() => {}
                None => return Err("Use None, Lax, Strict or nothing"),
            }
        }
        _ => return Err("This cannot be changed"),
    }
    Ok(params)
}

fn deletion(cookie: &Value) -> Value {
    let mut params = json!({
        "name": cookie["name"],
        "domain": cookie["domain"],
        "path": cookie["path"],
    });
    if let Some(partition) = cookie.get("partitionKey") {
        params["partitionKey"] = partition.clone();
    }
    params
}

// Filtering, sorting and laying out

/// Which rows show, in which order. `sort` is a column, and whether the greatest is first.
fn arrange(rows: &[Row], filter: &str, sort: Option<(usize, bool)>) -> Vec<usize> {
    let filter = filter.trim().to_lowercase();
    let shows = |row: &Row| {
        filter.is_empty() || row.cells.iter().any(|cell| cell.to_lowercase().contains(&filter))
    };
    let shown = rows.iter().enumerate().filter(|(_, row)| shows(row));
    let Some((column, is_down)) = sort else {
        return shown.map(|(index, _)| index).collect();
    };
    let mut keys: Vec<(Option<f64>, String, usize)> = shown
        .map(|(index, row)| {
            let cell = row.cells.get(column).map_or("", String::as_str);
            // Comparing more than this of long values takes time and shows nothing.
            let start: String = cell.chars().take(200).collect();
            (start.parse().ok(), start.to_lowercase(), index)
        })
        .collect();
    keys.sort_by(|a, b| {
        let order = match (a.0, b.0) {
            (Some(a), Some(b)) => a.total_cmp(&b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => a.1.cmp(&b.1),
        };
        if is_down { order.reverse() } else { order }
    });
    keys.into_iter().map(|(.., index)| index).collect()
}

fn is_json(text: &str) -> bool {
    text.trim_start().starts_with(['{', '['])
        && text.len() <= LONGEST_SHOWN
        && serde_json::from_str::<IgnoredAny>(text).is_ok()
}

/// Puts each part of JSON, or of what `storage.js` makes of a value, on a line of its own.
fn indented(text: &str) -> String {
    const DEEPEST: usize = 40;
    let mut out = String::with_capacity(text.len() * 2);
    let (mut depth, mut round) = (0_usize, 0_usize);
    let new_line = |out: &mut String, depth: usize| {
        out.truncate(out.trim_end_matches(' ').len());
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth.min(DEEPEST)));
    };
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push(c);
                while let Some(c) = chars.next() {
                    out.push(c);
                    match c {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
                if chars.peek() == Some(&':') {
                    chars.next();
                    out.push_str(": ");
                }
            }
            '(' => {
                round += 1;
                out.push(c);
            }
            ')' => {
                round = round.saturating_sub(1);
                out.push(c);
            }
            _ if round > 0 => out.push(c),
            '{' | '[' => {
                out.push(c);
                while chars.next_if(|c| c.is_whitespace()).is_some() {}
                let end = if c == '{' { '}' } else { ']' };
                if chars.next_if_eq(&end).is_some() {
                    out.push(end);
                } else {
                    depth += 1;
                    new_line(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                new_line(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                while chars.next_if(|c| c.is_whitespace()).is_some() {}
                new_line(&mut out, depth);
            }
            c if c.is_whitespace() => {
                if !out.ends_with([' ', '\n']) {
                    out.push(' ');
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Cuts text into lines of at most `most` letters, each a range of the text.
fn wrapped(text: &str, most: usize) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        let mut from = start;
        let mut count = 0;
        for (at, c) in line.char_indices() {
            // Letters of Chinese, Japanese and Korean take the room of two.
            let width = if c >= '\u{1100}' { 2 } else { 1 };
            if count + width > most.max(2) {
                lines.push(from..start + at);
                (from, count) = (start + at, 0);
            }
            count += width;
        }
        lines.push(from..start + line.len());
        start += line.len() + 1;
    }
    lines
}

/// The whole value of a row.
#[derive(Default)]
struct Detail {
    id: String,
    /// As it is stored, for copying.
    text: String,
    shown: String,
    lines: Vec<Range<usize>>,
    /// How many letters `lines` are for.
    width: usize,
    scroll: Scroll,
}

impl Detail {
    fn new(id: &str, text: String, is_record: bool) -> Self {
        let shown = if is_record || is_json(&text) {
            indented(&text)
        } else {
            text[..text.floor_char_boundary(LONGEST_SHOWN)].to_owned()
        };
        Self { id: id.into(), text, shown, ..Self::default() }
    }
}

/// A cell that is being changed. Without a row, it is the name of something new.
struct Edit {
    row: Option<String>,
    column: usize,
    field: TextField,
    before: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Add,
    Delete,
    Clear,
    Refresh,
    Copy,
}

#[derive(Clone, Debug, PartialEq)]
enum Hit {
    Node(Place),
    Arrow(Place),
    Header(usize),
    /// A place in `rows`, and a column.
    Cell(usize, usize),
    Do(Action),
    Filter,
    Edited,
    Tree,
    Table,
    Value,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Focus {
    Tree,
    Filter,
    Table,
    Value,
}

/// What an answer is for. The numbers are those of `Storage::load`.
enum Reply {
    Rows { load: u64, is_more: bool },
    Whole { load: u64, id: String },
    Names(String),
    Stores(Place),
    Changed,
}

type Inbox = Rc<RefCell<Vec<(Reply, Answer)>>>;

pub(super) struct Storage {
    origins: Vec<Origin>,
    /// The names of the databases of each origin, and of the object stores of each database.
    databases: HashMap<String, Vec<String>>,
    stores: HashMap<Place, Vec<String>>,
    open: HashSet<Place>,
    place: Place,

    rows: Vec<Row>,
    /// Places in `rows`.
    visible: Vec<usize>,
    has_more: bool,
    /// Counts what was asked for. Answers to earlier questions are out of date.
    load: u64,
    is_loading: bool,
    is_loading_more: bool,
    sort: Option<(usize, bool)>,
    filter: TextField,
    chosen: Option<String>,
    column: usize,
    edit: Option<Edit>,
    detail: Option<Detail>,

    focus: Focus,
    /// What was pressed once and has to be pressed again.
    confirm: Option<Action>,
    message: Option<String>,
    is_shown: bool,
    /// Whether `visible` is out of date.
    is_stale: bool,
    /// Whether the rows are others than when they were drawn, so that `hits` names wrong ones.
    is_moved: bool,
    /// The frame that tells of changes, and the kind of storage that shows.
    watched: Option<Option<String>>,

    tree_split: Split,
    value_split: Split,
    tree_scroll: Scroll,
    scroll: Scroll,
    /// To the side.
    side: Scroll,
    tree_area: Rect,
    table_area: Rect,
    value_area: Rect,
    hits: Hits<Hit>,
    hover: Option<Hit>,
    /// Where a text box was pressed, and how often. The place in the text is found while drawing.
    pressed_at: Option<(f64, u32)>,
    inbox: Inbox,
    is_changed: bool,
}

impl Storage {
    pub(super) fn new() -> Self {
        Self {
            origins: Vec::new(),
            databases: HashMap::new(),
            stores: HashMap::new(),
            open: Kind::ALL.into_iter().map(|kind| Place::new(kind, "")).collect(),
            place: Place::new(Kind::Cookies, ""),
            rows: Vec::new(),
            visible: Vec::new(),
            has_more: false,
            load: 0,
            is_loading: false,
            is_loading_more: false,
            sort: None,
            filter: TextField::default(),
            chosen: None,
            column: 0,
            edit: None,
            detail: None,
            focus: Focus::Tree,
            confirm: None,
            message: None,
            is_shown: false,
            is_stale: false,
            is_moved: false,
            watched: None,
            tree_split: Split::new(0.28),
            value_split: Split::new(0.64),
            tree_scroll: Scroll::default(),
            scroll: Scroll::default(),
            side: Scroll::default(),
            tree_area: Rect::ZERO,
            table_area: Rect::ZERO,
            value_area: Rect::ZERO,
            hits: Hits::default(),
            hover: None,
            pressed_at: None,
            inbox: Inbox::default(),
            is_changed: true,
        }
    }

    // Asking

    fn ask(&self, context: &Context, method: &str, params: Value, reply: Reply) {
        let inbox = self.inbox.clone();
        context.ask(method, params, move |answer| inbox.borrow_mut().push((reply, answer)));
    }

    /// Parameters for the frame that answers for an origin.
    fn at(&self, origin: &str, mut params: Value) -> Value {
        let found = self.origins.iter().find(|it| it.name == origin);
        if let Some(frame) = found.and_then(|origin| origin.frame.as_ref()) {
            params["frameId"] = frame.as_str().into();
        }
        params
    }

    /// Parameters for the place that shows.
    fn here(&self, mut params: Value) -> Value {
        match self.place.kind {
            Kind::Local | Kind::Session => {
                params["storageId"] = json!({ "isLocalStorage": self.place.kind == Kind::Local });
            }
            Kind::Databases => {
                if let Some(database) = &self.place.database {
                    params["databaseName"] = database.as_str().into();
                }
                if let Some(store) = &self.place.store {
                    params["objectStoreName"] = store.as_str().into();
                }
            }
            Kind::Cookies | Kind::Caches => {}
        }
        self.at(&self.place.origin, params)
    }

    /// Looks again which frames there are. Returns whether that changes what shows.
    fn find_origins(&mut self, context: &Context) -> bool {
        let frames = context.page.map(|page| context.inspector.frames(page.id()));
        let origins = origins_of(&frames.unwrap_or_default());
        self.is_changed = true;
        self.origins = origins;
        let is_there = |name: &str| self.origins.iter().any(|origin| origin.name == name);
        self.databases.retain(|origin, _| is_there(origin));
        self.stores.retain(|place, _| is_there(&place.origin));
        if is_there(&self.place.origin) {
            return false;
        }
        let first = self.origins.first().map_or("", |origin| &origin.name);
        let place = Place::new(self.place.kind, first);
        if place == self.place {
            return false;
        }
        self.leave_place(place);
        true
    }

    fn leave_place(&mut self, place: Place) {
        if place.columns().len() != self.place.columns().len() {
            self.sort = None;
        }
        self.place = place;
        self.rows.clear();
        self.arrange();
        self.has_more = false;
        self.chosen = None;
        self.column = 0;
        self.edit = None;
        self.detail = None;
        self.confirm = None;
        self.message = None;
        self.scroll = Scroll::default();
        self.side = Scroll::default();
        self.is_changed = true;
    }

    fn go_to(&mut self, place: Place, context: &Context) {
        if place != self.place {
            self.leave_place(place);
            self.reload(context);
        }
    }

    /// Asks for all that shows. What is there stays until the answer comes.
    fn reload(&mut self, context: &Context) {
        self.load += 1;
        self.is_changed = true;
        self.is_loading = false;
        self.is_loading_more = false;
        self.watch(context);
        if self.place.origin.is_empty() {
            return;
        }
        let origin = self.place.origin.clone();
        let rows = Reply::Rows { load: self.load, is_more: false };
        self.is_loading = true;
        match self.place.kind {
            Kind::Cookies => {
                let found = self.origins.iter().find(|it| it.name == origin);
                let addresses = found.map_or(&[][..], |origin| &origin.addresses[..]);
                self.ask(context, "Network.getCookies", json!({ "urls": addresses }), rows);
            }
            Kind::Local | Kind::Session => {
                let params = self.here(json!({}));
                self.ask(context, "DOMStorage.getDOMStorageItems", params, rows);
            }
            Kind::Caches => {
                let params = self.here(json!({}));
                self.ask(context, "CacheStorage.requestCacheNames", params, rows);
            }
            Kind::Databases if self.place.store.is_some() => {
                // As many as there were, so that nothing jumps.
                let size = self.rows.len().clamp(PAGE, 1000);
                let params = self.here(json!({ "pageSize": size }));
                self.ask(context, "IndexedDB.requestData", params, rows);
            }
            Kind::Databases if self.place.database.is_some() => {
                self.ask_stores(self.place.clone(), context);
            }
            Kind::Databases => self.ask_names(&origin, context),
        }
    }

    fn ask_names(&self, origin: &str, context: &Context) {
        let params = self.at(origin, json!({}));
        self.ask(context, "IndexedDB.requestDatabaseNames", params, Reply::Names(origin.into()));
    }

    fn ask_stores(&self, place: Place, context: &Context) {
        let params = self.at(&place.origin, json!({ "databaseName": place.database }));
        self.ask(context, "IndexedDB.requestDatabase", params, Reply::Stores(place));
    }

    fn load_more(&mut self, context: &Context) {
        let is_near_end = self.scroll.offset + self.scroll.shown * 2. >= self.scroll.length;
        if !self.has_more || self.is_loading || self.is_loading_more || !is_near_end {
            return;
        }
        let Some(last) = self.rows.last() else { return };
        self.is_loading_more = true;
        let range = json!({ "lower": last.data, "lowerOpen": true });
        let params = self.here(json!({ "pageSize": PAGE, "keyRange": range }));
        let reply = Reply::Rows { load: self.load, is_more: true };
        self.ask(context, "IndexedDB.requestData", params, reply);
    }

    /// Has changes told while local or session storage shows, and only then.
    fn watch(&mut self, context: &Context) {
        let wanted = (self.is_shown && self.place.is_items() && !self.place.origin.is_empty())
            .then(|| {
                let found = self.origins.iter().find(|it| it.name == self.place.origin);
                found.and_then(|origin| origin.frame.clone())
            });
        if wanted == self.watched {
            return;
        }
        let tell = |frame: &Option<String>, method: &str| {
            let params = frame.as_ref().map_or(json!({}), |frame| json!({ "frameId": frame }));
            context.ask(method, params, |_| {});
        };
        if let Some(frame) = &self.watched {
            tell(frame, "DOMStorage.disable");
        }
        if let Some(frame) = &wanted {
            tell(frame, "DOMStorage.enable");
        }
        self.watched = wanted;
    }

    // Answers

    /// Brings everything up to date with what has come in.
    fn take_answers(&mut self) {
        let answers = self.inbox.take();
        for (reply, answer) in answers {
            self.is_changed = true;
            self.take_answer(reply, answer);
        }
        if self.is_stale {
            self.arrange();
            self.update_detail();
        }
    }

    fn take_answer(&mut self, reply: Reply, answer: Answer) {
        let is_current = match &reply {
            Reply::Rows { load, .. } | Reply::Whole { load, .. } => *load == self.load,
            Reply::Names(origin) => {
                *origin == self.place.origin
                    && self.place.kind == Kind::Databases
                    && self.place.database.is_none()
            }
            Reply::Stores(place) => *place == self.place,
            Reply::Changed => true,
        };
        let answer = match answer {
            Ok(answer) => answer,
            Err(failure) if is_current => {
                self.message = Some(failure.message);
                if !matches!(reply, Reply::Changed | Reply::Whole { .. }) {
                    self.is_loading = false;
                    self.is_loading_more = false;
                    if !matches!(reply, Reply::Rows { is_more: true, .. }) {
                        self.set_rows(Vec::new());
                    }
                }
                return;
            }
            Err(_) => return,
        };
        match reply {
            Reply::Rows { is_more, .. } if is_current => {
                let mut rows = match self.place.kind {
                    Kind::Cookies => cookie_rows(&answer),
                    Kind::Local | Kind::Session => item_rows(&answer),
                    Kind::Databases => record_rows(&answer),
                    Kind::Caches => {
                        let names = array_of(&answer["caches"]).map(|it| text_of(&it["cacheName"]));
                        name_rows(names.collect::<Vec<_>>().iter())
                    }
                };
                self.has_more = answer["hasMore"] == true;
                if is_more {
                    self.is_loading_more = false;
                    self.rows.append(&mut rows);
                    self.arrange();
                } else {
                    self.set_rows(rows);
                }
            }
            Reply::Whole { id, .. } if is_current => {
                let entry = &answer["objectStoreDataEntries"][0]["value"]["description"];
                if self.chosen.as_ref() == Some(&id)
                    && let Some(text) = entry.as_str()
                {
                    let scroll = self.detail.take().map(|detail| detail.scroll);
                    let mut detail = Detail::new(&id, text.into(), true);
                    detail.scroll = scroll.unwrap_or_default();
                    self.detail = Some(detail);
                }
            }
            Reply::Names(origin) => {
                let names = array_of(&answer["databaseNames"]).take(MOST_DATABASES);
                let names: Vec<_> = names.map(text_of).collect();
                if is_current {
                    self.set_rows(name_rows(names.iter()));
                }
                self.stores.retain(|place, _| {
                    place.origin != origin
                        || place.database.as_ref().is_some_and(|name| names.contains(name))
                });
                self.databases.insert(origin, names);
            }
            Reply::Stores(place) => {
                let rows = store_rows(&answer);
                let names = rows.iter().take(MOST_DATABASES).map(|row| row.id.clone());
                self.stores.insert(place, names.collect());
                if is_current {
                    self.set_rows(rows);
                }
            }
            _ => {}
        }
    }

    fn set_rows(&mut self, rows: Vec<Row>) {
        self.is_loading = false;
        self.rows = rows;
        self.has_more &= !self.rows.is_empty();
        let is_there = |id: &String| self.rows.iter().any(|row| row.id == *id);
        if !self.chosen.as_ref().is_some_and(is_there) {
            self.chosen = None;
            self.detail = None;
        }
        let is_gone = |edit: &Edit| edit.row.as_ref().is_some_and(|id| !is_there(id));
        if self.edit.as_ref().is_some_and(is_gone) {
            self.edit = None;
        }
        self.arrange();
        self.update_detail();
    }

    fn arrange(&mut self) {
        self.visible = arrange(&self.rows, self.filter.text(), self.sort);
        self.is_stale = false;
        self.is_moved = true;
        self.is_changed = true;
    }

    /// One of the page's changes to local or session storage.
    fn apply(&mut self, change: &str, params: &Value) {
        if change == "domStorageItemsCleared" {
            return self.set_rows(Vec::new());
        }
        let key = text_of(&params["key"]);
        let found = self.rows.iter().position(|row| row.id == key);
        let value = || text_of(&params["newValue"]);
        match (change, found) {
            ("domStorageItemRemoved", Some(index)) => drop(self.rows.remove(index)),
            ("domStorageItemAdded" | "domStorageItemUpdated", Some(index)) => {
                self.rows[index].cells[VALUE] = value();
            }
            ("domStorageItemAdded" | "domStorageItemUpdated", None) => {
                let cells = vec![key.clone(), value()];
                self.rows.push(Row { id: key, cells, data: Value::Null });
            }
            _ => return,
        }
        // They are sorted and filtered again when somebody needs them, once for all changes.
        self.is_stale = true;
        self.is_changed = true;
    }

    // Choosing

    fn chosen_row(&self) -> Option<&Row> {
        let id = self.chosen.as_ref()?;
        self.rows.iter().find(|row| row.id == *id)
    }

    fn update_detail(&mut self) {
        let is_record = self.place.store.is_some();
        let Some(row) = self.chosen_row() else {
            self.detail = None;
            return;
        };
        if self.place.kind == Kind::Databases && !is_record || self.place.kind == Kind::Caches {
            self.detail = None;
            return;
        }
        let value = row.cells.get(VALUE).cloned().unwrap_or_default();
        let id = row.id.clone();
        if let Some(detail) = &self.detail
            && detail.id == id
            // The list has only the start of a record.
            && (is_record || detail.text == value)
        {
            return;
        }
        self.detail = Some(Detail::new(&id, value, is_record));
    }

    fn choose(&mut self, id: Option<String>, context: &Context) {
        self.is_changed = true;
        self.confirm = None;
        if id == self.chosen {
            return;
        }
        self.chosen = id;
        self.update_detail();
        self.ask_whole(context);
    }

    fn ask_whole(&self, context: &Context) {
        if self.place.store.is_none() {
            return;
        }
        let Some(row) = self.chosen_row() else { return };
        let range = json!({ "lower": row.data, "upper": row.data });
        let params = self.here(json!({ "pageSize": 1, "keyRange": range, "valueSize": 2_000_000 }));
        let reply = Reply::Whole { load: self.load, id: row.id.clone() };
        self.ask(context, "IndexedDB.requestData", params, reply);
    }

    fn move_by(&mut self, by: isize, context: &Context) {
        if self.visible.is_empty() {
            return;
        }
        let now = self.chosen.as_ref().and_then(|id| {
            self.visible.iter().position(|index| self.rows[*index].id == *id)
        });
        let last = self.visible.len() - 1;
        let next = match now {
            Some(now) => now.saturating_add_signed(by).min(last),
            None if by < 0 => last,
            None => 0,
        };
        self.scroll.show(next as f64 * ROW, (next + 1) as f64 * ROW);
        let id = self.rows[self.visible[next]].id.clone();
        self.choose(Some(id), context);
        self.load_more(context);
    }

    fn tree_lines(&self) -> Vec<Place> {
        let mut lines = Vec::new();
        for kind in Kind::ALL {
            let title = Place::new(kind, "");
            let is_open = self.open.contains(&title);
            lines.push(title);
            if !is_open {
                continue;
            }
            for origin in &self.origins {
                let place = Place::new(kind, &origin.name);
                let is_open = kind == Kind::Databases && self.open.contains(&place);
                lines.push(place.clone());
                for name in self.databases.get(&origin.name).filter(|_| is_open).into_iter().flatten()
                {
                    let place = Place { database: Some(name.clone()), ..place.clone() };
                    let stores = self.stores.get(&place).filter(|_| self.open.contains(&place));
                    lines.push(place.clone());
                    lines.extend(stores.into_iter().flatten().map(|store| Place {
                        store: Some(store.clone()),
                        ..place.clone()
                    }));
                }
            }
        }
        lines
    }

    fn set_open(&mut self, place: &Place, is_open: bool, context: &Context) {
        self.is_changed = true;
        if !is_open {
            self.open.remove(place);
            return;
        }
        if !place.can_open() || !self.open.insert(place.clone()) || place.origin.is_empty() {
            return;
        }
        if place.database.is_some() {
            self.ask_stores(place.clone(), context);
        } else {
            self.ask_names(&place.origin, context);
        }
    }

    // Changing

    fn can(&self, action: Action) -> bool {
        if self.place.origin.is_empty() {
            return action == Action::Refresh;
        }
        let is_list = matches!(self.place.kind, Kind::Cookies | Kind::Local | Kind::Session);
        let is_databases = self.place.kind == Kind::Databases;
        match action {
            Action::Add => is_list,
            Action::Delete => {
                let is_database = is_databases && self.place.database.is_none();
                self.chosen.is_some() && (is_list || is_database || self.place.store.is_some())
            }
            Action::Clear if self.place.database.is_some() && self.place.store.is_none() => true,
            Action::Clear => (is_list || self.place.store.is_some()) && !self.rows.is_empty(),
            Action::Refresh => true,
            Action::Copy => self.chosen.is_some(),
        }
    }

    fn act(&mut self, action: Action, context: &Context) {
        self.is_changed = true;
        if !self.can(action) {
            return;
        }
        // What takes away more than a row has to be pressed twice.
        let is_much = action == Action::Clear
            || action == Action::Delete && self.place.kind == Kind::Databases && self.place.store.is_none();
        if is_much && self.confirm != Some(action) {
            self.confirm = Some(action);
            return;
        }
        self.confirm = None;
        self.message = None;
        match action {
            Action::Add => {
                self.focus = Focus::Table;
                self.scroll.offset = 0.;
                self.edit = Some(Edit {
                    row: None,
                    column: 0,
                    field: TextField::default(),
                    before: String::new(),
                });
            }
            Action::Delete => self.delete(context),
            Action::Clear => self.clear(context),
            Action::Refresh => {
                self.find_origins(context);
                let is_asked = |place: &&Place| {
                    place.kind == Kind::Databases && !place.origin.is_empty() && **place != self.place
                };
                let opened: Vec<_> = self.open.iter().filter(is_asked).cloned().collect();
                for place in opened {
                    match place.database {
                        Some(_) => self.ask_stores(place, context),
                        None => self.ask_names(&place.origin, context),
                    }
                }
                self.reload(context);
                self.detail = None;
                self.update_detail();
                self.ask_whole(context);
            }
            Action::Copy => self.copy(context),
        }
    }

    fn copy(&self, context: &Context) {
        match (&self.detail, self.chosen_row()) {
            (Some(detail), _) => context.copy(&detail.text),
            (None, Some(row)) => context.copy(&row.cells[0]),
            (None, None) => {}
        }
    }

    fn delete(&mut self, context: &Context) {
        let Some(row) = self.chosen_row().cloned() else { return };
        // The next one can then be deleted with the same key.
        let at = self.visible.iter().position(|index| self.rows[*index].id == row.id);
        let next = at.and_then(|at| {
            self.visible.get(at + 1).or_else(|| self.visible.get(at.checked_sub(1)?))
        });
        let next = next.map(|index| self.rows[*index].id.clone());
        let (method, params) = match self.place.kind {
            Kind::Cookies => ("Network.deleteCookies", deletion(&row.data)),
            Kind::Local | Kind::Session => {
                ("DOMStorage.removeDOMStorageItem", self.here(json!({ "key": row.id })))
            }
            Kind::Databases if self.place.store.is_some() => {
                let range = json!({ "lower": row.data, "upper": row.data });
                ("IndexedDB.deleteObjectStoreEntries", self.here(json!({ "keyRange": range })))
            }
            Kind::Databases => {
                ("IndexedDB.deleteDatabase", self.here(json!({ "databaseName": row.id })))
            }
            Kind::Caches => return,
        };
        self.ask(context, method, params, Reply::Changed);
        self.reload(context);
        self.choose(next, context);
    }

    fn clear(&mut self, context: &Context) {
        match self.place.kind {
            Kind::Cookies => {
                for row in &self.rows {
                    let params = deletion(&row.data);
                    self.ask(context, "Network.deleteCookies", params, Reply::Changed);
                }
            }
            Kind::Local | Kind::Session => {
                self.ask(context, "DOMStorage.clear", self.here(json!({})), Reply::Changed);
            }
            Kind::Databases if self.place.store.is_some() => {
                let params = self.here(json!({}));
                self.ask(context, "IndexedDB.clearObjectStore", params, Reply::Changed);
            }
            Kind::Databases => {
                let params = self.here(json!({}));
                self.ask(context, "IndexedDB.deleteDatabase", params, Reply::Changed);
                return self.go_to(Place::new(Kind::Databases, &self.place.origin), context);
            }
            Kind::Caches => return,
        }
        self.reload(context);
    }

    fn start_edit(&mut self, column: usize, context: &Context) {
        self.is_changed = true;
        let Some(row) = self.chosen_row().cloned() else { return };
        if self.place.kind == Kind::Databases && self.place.store.is_none() {
            // There is nothing to change, but something in it to see.
            let mut place = self.place.clone();
            self.set_open(&place, true, context);
            match place.database {
                Some(_) => place.store = Some(row.id),
                None => place.database = Some(row.id),
            }
            self.set_open(&place, true, context);
            return self.go_to(place, context);
        }
        let can_change = match self.place.kind {
            Kind::Cookies => matches!(column, 0..=EXPIRES | SAME_SITE),
            Kind::Local | Kind::Session => true,
            Kind::Databases | Kind::Caches => false,
        };
        if self.place.kind == Kind::Cookies && matches!(column, HTTP_ONLY | SECURE) {
            return self.change_cookie(&row, column, "", context);
        }
        let before = row.cells.get(column).cloned().unwrap_or_default();
        if !can_change {
            self.message = Some("This cannot be changed here".into());
        } else if before.len() > LONGEST_EDITED {
            self.message = Some("This is too long to change it here".into());
        } else if before.contains(char::is_control) {
            self.message = Some("This has line breaks, which would get lost here".into());
        } else {
            let mut field = TextField::default();
            field.set(&before);
            field.select_all();
            self.message = None;
            self.column = column;
            self.edit = Some(Edit { row: Some(row.id), column, field, before });
        }
    }

    fn finish_edit(&mut self, context: &Context) {
        let Some(edit) = self.edit.take() else { return };
        self.is_changed = true;
        let text = edit.field.text().to_owned();
        let Some(id) = edit.row else {
            return self.add(text, context);
        };
        let Some(row) = self.rows.iter().find(|row| row.id == id).cloned() else { return };
        if text == edit.before {
            return;
        }
        if self.place.kind == Kind::Cookies {
            return self.change_cookie(&row, edit.column, &text, context);
        }
        if !self.place.is_items() {
            return;
        }
        if edit.column == VALUE {
            let params = self.here(json!({ "key": row.id, "value": text }));
            self.ask(context, "DOMStorage.setDOMStorageItem", params, Reply::Changed);
        } else {
            if self.rows.iter().any(|row| row.id == text) {
                self.message = Some("There is already an item with this key".into());
                return;
            }
            let params = self.here(json!({ "key": text, "value": row.cells[VALUE] }));
            self.ask(context, "DOMStorage.setDOMStorageItem", params, Reply::Changed);
            let params = self.here(json!({ "key": row.id }));
            self.ask(context, "DOMStorage.removeDOMStorageItem", params, Reply::Changed);
            self.chosen = Some(text);
        }
        self.reload(context);
    }

    /// Makes something with this name and an empty value, which can then be typed.
    fn add(&mut self, name: String, context: &Context) {
        if name.is_empty() {
            return;
        }
        let known = |row: &&Row| match self.place.kind {
            Kind::Cookies => row.cells[0] == name && row.cells[PATH] == "/",
            _ => row.id == name,
        };
        let id = if let Some(row) = self.rows.iter().find(known) {
            row.id.clone()
        } else if self.place.kind == Kind::Cookies {
            let origin = self.place.origin.clone();
            let cookie = json!({ "name": name.trim(), "value": "", "path": "/" });
            if !self.set_cookie(cookie_params(&cookie, &origin), context) {
                return;
            }
            let host = Url::parse(&origin).ok().and_then(|url| url.host_str().map(str::to_owned));
            cookie_id(&json!({ "name": name.trim(), "domain": host, "path": "/" }))
        } else {
            let params = self.here(json!({ "key": name, "value": "" }));
            self.ask(context, "DOMStorage.setDOMStorageItem", params, Reply::Changed);
            name
        };
        // The row shows once the answer is there.
        self.filter.set("");
        self.reload(context);
        self.detail = None;
        self.chosen = Some(id.clone());
        self.column = VALUE;
        let known = self.rows.iter().find(|row| row.id == id);
        let before = known.map(|row| row.cells[VALUE].clone()).unwrap_or_default();
        if before.len() > LONGEST_EDITED || before.contains(char::is_control) {
            return self.arrange();
        }
        let mut field = TextField::default();
        field.set(&before);
        field.select_all();
        self.edit = Some(Edit { row: Some(id), column: VALUE, field, before });
        self.arrange();
    }

    /// Returns whether it worked. Cookies are in this process, so the answer comes at once.
    fn set_cookie(&mut self, params: Value, context: &Context) -> bool {
        let answered = Rc::new(RefCell::new(None));
        let answer = answered.clone();
        context.ask("Network.setCookie", params, move |answer| {
            answered.replace(Some(answer));
        });
        match answer.take() {
            Some(Err(failure)) => self.message = Some(failure.message),
            Some(Ok(_)) => return true,
            None => {}
        }
        false
    }

    fn change_cookie(&mut self, row: &Row, column: usize, text: &str, context: &Context) {
        let origin = self.place.origin.clone();
        let params = match changed_cookie(&row.data, &origin, column, text) {
            Ok(params) => params,
            Err(message) => {
                self.message = Some(message.into());
                return;
            }
        };
        let host = Url::parse(&origin).ok().and_then(|url| url.host_str().map(str::to_owned));
        let mut changed = params.clone();
        if changed.get("domain").is_none() {
            changed["domain"] = host.into();
        }
        let id = cookie_id(&changed);
        if id != row.id && self.rows.iter().any(|row| row.id == id) {
            self.message = Some("There is already such a cookie".into());
            return;
        }
        if !self.set_cookie(params, context) {
            return;
        }
        self.message = None;
        if id != row.id {
            // Its name or place is another one now, so the old one is still there.
            self.ask(context, "Network.deleteCookies", deletion(&row.data), Reply::Changed);
            self.chosen = Some(id);
            self.detail = None;
        }
        self.reload(context);
    }

    // Drawing

    fn draw_tree(&mut self, g: &mut Paint, area: Rect) {
        self.tree_area = area;
        self.hits.add(area, Hit::Tree);
        let lines = self.tree_lines();
        self.tree_scroll.fit(lines.len() as f64 * ROW + 8., area.height());
        g.within(area, |g| {
            for index in self.tree_scroll.rows(ROW, lines.len()) {
                let place = &lines[index];
                let y = area.y0 + 4. + index as f64 * ROW - self.tree_scroll.offset;
                let line = Rect::new(area.x0, y, area.x1, y + ROW);
                let hit = Hit::Node(place.clone());
                let is_chosen = *place == self.place;
                if is_chosen {
                    g.fill(line, CHOSEN);
                    if self.focus == Focus::Tree && g.is_focused {
                        g.block(area.x0, y, 2., ROW, MINT);
                    }
                } else if self.hover.as_ref() == Some(&hit) {
                    g.fill(line, HOVER);
                }
                self.hits.add(line, hit);
                let x = area.x0 + 14. + place.depth() as f64 * 13.;
                if place.can_open() {
                    let is_open = self.open.contains(place);
                    g.arrow(Point::new(x, line.center().y), is_open, MUTED);
                    let arrow = Rect::new(x - 9., y, x + 9., y + ROW);
                    self.hits.add(arrow, Hit::Arrow(place.clone()));
                }
                let color = if place.origin.is_empty() { MUTED } else { INK };
                g.cell(place.title(), Rect::new(x + 10., y, area.x1 - 8., y + ROW), TEXT, color);
            }
        });
        g.scrollbar(area, &self.tree_scroll);
    }

    fn label(&self, action: Action) -> String {
        let is_sure = self.confirm == Some(action);
        match action {
            Action::Add => "Add".into(),
            Action::Delete if is_sure => "Really delete?".into(),
            Action::Delete => "Delete".into(),
            Action::Clear if self.place.database.is_some() && self.place.store.is_none() => {
                if is_sure { "Really delete it?" } else { "Delete database" }.into()
            }
            Action::Clear if is_sure && self.has_more => "Really delete all?".into(),
            Action::Clear if is_sure => format!("Really delete all {}?", self.rows.len()),
            Action::Clear => "Clear all".into(),
            Action::Refresh => "Refresh".into(),
            Action::Copy => "Copy".into(),
        }
    }

    /// Returns what is left of the area.
    fn draw_bar(&mut self, g: &mut Paint, area: Rect) -> Rect {
        let is_narrow = area.width() < 560.;
        let height = if is_narrow { TOOLBAR * 2. } else { TOOLBAR };
        let bar = Rect { y1: area.y0 + height, ..area };
        g.fill(bar, BAR);
        g.block(bar.x0, bar.y1 - 1., bar.width(), 1., RULE);
        let line = Rect { y1: bar.y0 + TOOLBAR, ..bar };
        let mut x = bar.x0 + 4.;
        for action in [Action::Add, Action::Delete, Action::Clear, Action::Refresh, Action::Copy] {
            if !self.can(action) {
                continue;
            }
            let hit = Hit::Do(action);
            let color = if self.confirm == Some(action) {
                RED
            } else if self.hover.as_ref() == Some(&hit) {
                INK
            } else {
                MUTED
            };
            let place = button(g, &self.label(action), x, line, color);
            self.hits.add(place, hit);
            x = place.x1;
        }
        let field = if is_narrow {
            Rect::new(bar.x0 + 6., bar.y0 + TOOLBAR, bar.x1 - 6., bar.y1 - 2.)
        } else {
            let width = (bar.x1 - x - 12.).clamp(80., 260.);
            Rect::new(bar.x1 - width - 6., bar.y0 + 1., bar.x1 - 6., bar.y1 - 2.)
        };
        let is_focused = self.focus == Focus::Filter && self.edit.is_none();
        if is_focused {
            Self::set_cursor(&mut self.pressed_at, g, &mut self.filter, field);
        }
        g.field(&self.filter, field, "Filter", is_focused);
        self.hits.add(field, Hit::Filter);
        Rect { y0: bar.y1, y1: area.y1.max(bar.y1), ..area }
    }

    fn set_cursor(
        pressed_at: &mut Option<(f64, u32)>,
        g: &mut Paint,
        field: &mut TextField,
        place: Rect,
    ) {
        let Some((x, clicks)) = pressed_at.take() else { return };
        let position = Paint::position(g.fonts, field, place, g.scale, x);
        match clicks {
            0 | 1 => field.move_to(position, false),
            2 => field.select_word(position),
            _ => field.select_all(),
        }
    }

    fn draw_table(&mut self, g: &mut Paint, area: Rect) {
        self.table_area = area;
        self.hits.add(area, Hit::Table);
        let columns = self.place.columns();
        let needed: f64 = columns.iter().map(|(_, width)| width).sum();
        // The columns share the room that is left over.
        let stretch = (area.width() / needed.max(1.)).max(1.);
        self.side.fit(needed * stretch, area.width());
        let head = Rect { y1: (area.y0 + HEADER).min(area.y1), ..area };
        let body = Rect { y0: head.y1, ..area };
        let has_draft = self.edit.as_ref().is_some_and(|edit| edit.row.is_none());
        let draft = usize::from(has_draft);
        let count = self.visible.len() + draft;
        self.scroll.fit(count as f64 * ROW, body.height());
        let edges: Vec<(f64, f64)> = columns
            .iter()
            .scan(area.x0 - self.side.offset, |x, (_, width)| {
                let start = *x;
                *x += width * stretch;
                Some((start, *x))
            })
            .collect();

        g.within(head, |g| {
            g.fill(head, BAR);
            for (index, (x0, x1)) in edges.iter().copied().enumerate() {
                let place = Rect::new(x0, head.y0, x1, head.y1);
                let color = if self.sort.is_some_and(|sort| sort.0 == index) { MINT } else { MUTED };
                let end = g.cell(columns[index].0, place.inset((-8., 0.)), SMALL, color);
                if let Some((column, is_down)) = self.sort
                    && column == index
                {
                    let y = place.center().y;
                    let sign = if is_down { 1. } else { -1. };
                    let arrow: &[(f64, f64)] = &[(-3., -1.5 * sign), (0., 1.5 * sign), (3., -1.5 * sign)];
                    g.lines(Point::new(end + 9., y), &[arrow], color);
                }
                g.block(x1 - 1., head.y0, 1., head.height(), RULE);
                self.hits.add(place, Hit::Header(index));
            }
            g.block(head.x0, head.y1 - 1., head.width(), 1., RULE);
        });

        let mut edited = None;
        g.within(body, |g| {
            for line in self.scroll.rows(ROW, count) {
                let y = body.y0 + line as f64 * ROW - self.scroll.offset;
                let Some(position) = line.checked_sub(draft) else {
                    edited = edges.first().map(|(x0, x1)| Rect::new(*x0, y, *x1, y + ROW));
                    continue;
                };
                let index = self.visible[position];
                let row = &self.rows[index];
                let is_chosen = self.chosen.as_ref() == Some(&row.id);
                let place = Rect::new(body.x0, y, body.x1, y + ROW);
                let is_hovered = matches!(self.hover, Some(Hit::Cell(hovered, _)) if hovered == index);
                if is_chosen {
                    g.fill(place, CHOSEN);
                } else if is_hovered {
                    g.fill(place, HOVER);
                } else if position % 2 == 1 {
                    g.fill(place, BAR);
                }
                for (column, (x0, x1)) in edges.iter().copied().enumerate() {
                    if x1 < body.x0 || x0 > body.x1 {
                        continue;
                    }
                    let place = Rect::new(x0, y, x1, y + ROW);
                    self.hits.add(place, Hit::Cell(index, column));
                    if is_chosen && column == self.column && self.focus == Focus::Table && g.is_focused {
                        g.block(x0, y + ROW - 2., x1 - x0, 2., MINT);
                    }
                    let is_edited = self.edit.as_ref().is_some_and(|edit| {
                        edit.column == column && edit.row.as_ref() == Some(&row.id)
                    });
                    if is_edited {
                        edited = Some(place);
                        continue;
                    }
                    let color = match (column, self.place.kind) {
                        (0, _) => INK,
                        (VALUE, Kind::Databases) if self.place.store.is_none() => MUTED,
                        (VALUE, _) => BLUE,
                        _ => MUTED,
                    };
                    let text = row.cells.get(column).map_or("", String::as_str);
                    g.cell(text, place.inset((-8., 0.)), TEXT, color);
                }
            }
        });
        if let Some(place) = edited
            && let Some(edit) = &mut self.edit
        {
            // A text box is higher than a line.
            let y = (place.center().y - 13.5).clamp(body.y0, (body.y1 - 27.).max(body.y0));
            let x0 = place.x0.max(body.x0);
            let x1 = place.x1.max(x0 + 120.).min(body.x1);
            let place = Rect::new(x0, y, x1, y + 27.);
            Self::set_cursor(&mut self.pressed_at, g, &mut edit.field, place);
            let hint = if edit.row.is_none() { "Name" } else { "" };
            g.field(&edit.field, place, hint, true);
            self.hits.add(place, Hit::Edited);
        }
        if self.visible.is_empty() && !has_draft {
            let text = if self.is_loading {
                "Loading…"
            } else if self.origins.is_empty() {
                "This page stores nothing"
            } else if self.place.origin.is_empty() {
                "Choose a site"
            } else if !self.rows.is_empty() {
                "Nothing has this in it"
            } else if let Some(message) = &self.message {
                message.as_str()
            } else {
                "Nothing is stored here"
            };
            let y = body.y0 + 10.;
            g.cell(text, Rect::new(body.x0 + 12., y, body.x1 - 8., y + ROW), TEXT, MUTED);
        }
        g.scrollbar(body, &self.scroll);
    }

    fn draw_value(&mut self, g: &mut Paint, area: Rect) {
        self.value_area = area;
        self.hits.add(area, Hit::Value);
        let Some(detail) = &mut self.detail else { return };
        // Not every system has a font whose letters are all as wide as each other.
        let letter = g.width("m", TEXT).max(g.width("W", TEXT)).max(1.);
        let width = ((area.width() - 24.) / letter) as usize;
        if detail.width != width || detail.lines.is_empty() {
            detail.lines = wrapped(&detail.shown, width);
            detail.width = width;
        }
        detail.scroll.fit(detail.lines.len() as f64 * ROW + 12., area.height());
        if self.focus == Focus::Value && g.is_focused {
            g.block(area.x0, area.y0, 2., area.height(), MINT);
        }
        g.within(area, |g| {
            for index in detail.scroll.rows(ROW, detail.lines.len()) {
                let y = area.y0 + 6. + index as f64 * ROW - detail.scroll.offset;
                let line = &detail.shown[detail.lines[index].clone()];
                let place = Rect::new(area.x0 + 10., y, area.x1 - 8., y + ROW);
                let color = if detail.text.is_empty() { MUTED } else { INK };
                g.cell(line, place, TEXT, color);
            }
        });
        g.scrollbar(area, &detail.scroll);
    }

    // Keys

    fn tree_key(&mut self, key: NamedKey, context: &Context) -> bool {
        let lines = self.tree_lines();
        let now = lines.iter().position(|place| *place == self.place).unwrap_or(0);
        let is_open = self.open.contains(&self.place);
        let next = match key {
            NamedKey::ArrowUp => now.saturating_sub(1),
            NamedKey::ArrowDown => now + 1,
            NamedKey::Home => 0,
            NamedKey::End => lines.len() - 1,
            NamedKey::ArrowRight if self.place.can_open() && !is_open => {
                self.set_open(&self.place.clone(), true, context);
                return true;
            }
            NamedKey::ArrowRight => now + 1,
            NamedKey::ArrowLeft if is_open && self.place.can_open() => {
                self.set_open(&self.place.clone(), false, context);
                return true;
            }
            NamedKey::ArrowLeft => {
                let parent = self.place.parent();
                let found = lines.iter().position(|place| Some(place) == parent.as_ref());
                found.unwrap_or(now)
            }
            NamedKey::Enter => {
                self.focus = Focus::Table;
                return true;
            }
            _ => return false,
        };
        let next = next.min(lines.len() - 1);
        self.tree_scroll.show(next as f64 * ROW, (next + 1) as f64 * ROW + 8.);
        self.go_to(lines[next].clone(), context);
        true
    }

    fn table_key(&mut self, key: NamedKey, context: &Context) -> bool {
        let page = ((self.scroll.shown / ROW) as isize - 1).max(1);
        let columns = self.place.columns().len();
        match key {
            NamedKey::ArrowUp => self.move_by(-1, context),
            NamedKey::ArrowDown => self.move_by(1, context),
            NamedKey::PageUp => self.move_by(-page, context),
            NamedKey::PageDown => self.move_by(page, context),
            NamedKey::Home => self.move_by(isize::MIN, context),
            NamedKey::End => self.move_by(isize::MAX, context),
            NamedKey::ArrowLeft => self.choose_column(self.column.saturating_sub(1)),
            NamedKey::ArrowRight => {
                self.choose_column((self.column + 1).min(columns.saturating_sub(1)));
            }
            NamedKey::Enter | NamedKey::F2 => self.start_edit(self.column, context),
            NamedKey::Delete | NamedKey::Backspace => self.act(Action::Delete, context),
            NamedKey::Insert => self.act(Action::Add, context),
            _ => return false,
        }
        true
    }

    fn choose_column(&mut self, column: usize) {
        self.column = column;
        let columns = self.place.columns();
        let start: f64 = columns[..column.min(columns.len())].iter().map(|(_, width)| width).sum();
        let width = columns.get(column).map_or(0., |(_, width)| *width);
        self.side.show(start, start + width);
    }

    fn value_key(&mut self, key: NamedKey) -> bool {
        let Some(detail) = &mut self.detail else { return false };
        let page = detail.scroll.shown - ROW;
        let by = match key {
            NamedKey::ArrowUp => ROW,
            NamedKey::ArrowDown => -ROW,
            NamedKey::PageUp => page,
            NamedKey::PageDown => -page,
            NamedKey::Home => f64::MAX,
            NamedKey::End => f64::MIN,
            _ => return false,
        };
        detail.scroll.by(by);
        true
    }

    fn next_focus(&mut self, is_back: bool) {
        let mut order = vec![Focus::Tree, Focus::Filter, Focus::Table];
        if self.detail.is_some() {
            order.push(Focus::Value);
        }
        let now = order.iter().position(|focus| *focus == self.focus).unwrap_or(0);
        let by = if is_back { order.len() - 1 } else { 1 };
        self.focus = order[(now + by) % order.len()];
    }

    /// While a text box has the keyboard. Returns None if none has it.
    fn typed(&mut self, event: &KeyEvent, context: &Context) -> Option<bool> {
        if let Some(edit) = &mut self.edit {
            match type_into(&mut edit.field, event, context.modifiers) {
                Typed::Done | Typed::Tab => self.finish_edit(context),
                Typed::Cancelled => self.edit = None,
                Typed::Changed | Typed::Moved => {}
            }
            return Some(true);
        }
        if self.focus != Focus::Filter {
            return None;
        }
        if let Key::Named(NamedKey::ArrowDown) = event.logical_key {
            self.focus = Focus::Table;
            self.move_by(1, context);
            return Some(true);
        }
        match type_into(&mut self.filter, event, context.modifiers) {
            Typed::Changed => {
                self.scroll.offset = 0.;
                self.arrange();
            }
            Typed::Moved => {}
            Typed::Done => self.focus = Focus::Table,
            Typed::Tab => self.next_focus(context.modifiers.shift_key()),
            Typed::Cancelled if self.filter.text().is_empty() => return Some(false),
            Typed::Cancelled => {
                self.filter.set("");
                self.arrange();
            }
        }
        Some(true)
    }
}

impl Tool for Storage {
    fn draw(&mut self, g: &mut Paint, area: Rect) {
        self.take_answers();
        self.is_changed = false;
        self.is_moved = false;
        self.hits.clear();
        g.fill(area, BG);
        let (tree, rest) = self.tree_split.place(g, area);
        self.draw_tree(g, tree);
        let rest = self.draw_bar(g, rest);
        self.value_area = Rect::ZERO;
        if self.detail.is_some() && rest.height() > 80. {
            let (table, value) = self.value_split.place(g, rest);
            self.draw_table(g, table);
            self.draw_value(g, value);
        } else {
            self.draw_table(g, rest);
        }
        self.pressed_at = None;
    }

    fn is_dirty(&self) -> bool {
        self.is_changed || !self.inbox.borrow().is_empty()
    }

    fn page_changed(&mut self, context: &Context) {
        self.is_shown = true;
        // The document that told of changes is gone, or another tab shows.
        self.watched = None;
        self.inbox.take();
        self.databases.clear();
        self.stores.clear();
        self.leave_place(self.place.clone());
        self.find_origins(context);
        self.reload(context);
    }

    fn shown(&mut self, context: &Context) {
        self.is_shown = true;
        self.take_answers();
        self.find_origins(context);
        self.reload(context);
    }

    fn hidden(&mut self, context: &Context) {
        self.is_shown = false;
        self.edit = None;
        self.confirm = None;
        self.watch(context);
    }

    fn event(&mut self, event: &Event, context: &Context) {
        if !self.is_shown {
            return;
        }
        if let Some(change) = event.method.strip_prefix("DOMStorage.") {
            let storage = &event.params["storageId"];
            if self.place.is_items()
                && storage["isLocalStorage"] == (self.place.kind == Kind::Local)
                && storage["securityOrigin"] == self.place.origin.as_str()
            {
                if !self.inbox.borrow().is_empty() {
                    self.take_answers();
                }
                self.apply(change, &event.params);
            }
            return;
        }
        match event.method.as_str() {
            "DOM.documentUpdated" => self.page_changed(context),
            "Page.frameNavigated" | "Page.frameDetached" => {
                // Another document may have to tell of changes now.
                let was_empty = self.origins.is_empty();
                if self.find_origins(context) || was_empty || self.place.kind == Kind::Cookies {
                    self.reload(context);
                } else {
                    if event.params["frame"]["id"].as_str().is_some_and(|id| {
                        self.watched.as_ref().is_some_and(|frame| frame.as_deref() == Some(id))
                    }) {
                        self.watched = None;
                    }
                    self.watch(context);
                }
            }
            _ => {}
        }
    }

    fn press(&mut self, point: Point, context: &Context) {
        self.take_answers();
        self.is_changed = true;
        let hit = self.hits.at(point);
        if hit != Some(Hit::Edited) {
            if !matches!(hit, Some(Hit::Do(_))) {
                self.confirm = None;
                self.message = None;
            }
            self.finish_edit(context);
            // After the name of something new, that would be its value.
            self.edit = None;
        }
        // The place of the second one is only known while it shows.
        if self.tree_split.press(point)
            || self.value_area.area() > 0. && self.value_split.press(point)
        {
            return;
        }
        match hit {
            Some(Hit::Node(place)) => {
                self.focus = Focus::Tree;
                if context.clicks == 2 && place.can_open() {
                    let is_open = self.open.contains(&place);
                    self.set_open(&place, !is_open, context);
                }
                self.go_to(place, context);
            }
            Some(Hit::Arrow(place)) => {
                self.focus = Focus::Tree;
                let is_open = self.open.contains(&place);
                self.set_open(&place, !is_open, context);
            }
            Some(Hit::Header(column)) => {
                self.sort = match self.sort {
                    Some((sorted, false)) if sorted == column => Some((column, true)),
                    Some((sorted, true)) if sorted == column => None,
                    _ => Some((column, false)),
                };
                self.arrange();
            }
            Some(Hit::Cell(..)) if self.is_moved => {}
            Some(Hit::Cell(index, column)) => {
                self.focus = Focus::Table;
                self.column = column;
                let Some(id) = self.rows.get(index).map(|row| row.id.clone()) else { return };
                self.choose(Some(id), context);
                if context.clicks == 2 {
                    self.start_edit(column, context);
                }
            }
            Some(Hit::Do(action)) => {
                if self.confirm != Some(action) {
                    self.confirm = None;
                }
                self.act(action, context);
            }
            Some(Hit::Filter) => {
                self.focus = Focus::Filter;
                self.pressed_at = Some((point.x, context.clicks));
            }
            Some(Hit::Edited) => self.pressed_at = Some((point.x, context.clicks)),
            Some(Hit::Tree) => self.focus = Focus::Tree,
            Some(Hit::Table) => self.focus = Focus::Table,
            Some(Hit::Value) => self.focus = Focus::Value,
            None => {}
        }
    }

    fn point(&mut self, point: Option<Point>, _: &Context) {
        if let Some(point) = point
            && (self.tree_split.drag(point) || self.value_split.drag(point))
        {
            self.is_changed = true;
            return;
        }
        let hover = point.and_then(|point| self.hits.at(point));
        if hover != self.hover {
            self.hover = hover;
            self.is_changed = true;
        }
    }

    fn release(&mut self, _: &Context) {
        self.tree_split.release();
        self.value_split.release();
    }

    fn scroll(&mut self, point: Point, (x, y): (f64, f64), context: &Context) {
        let moved = if self.tree_area.contains(point) {
            self.tree_scroll.by(y)
        } else if self.value_area.contains(point) {
            self.detail.as_mut().is_some_and(|detail| detail.scroll.by(y))
        } else if self.table_area.contains(point) {
            let to_side = if context.modifiers.shift_key() && x == 0. { y } else { x };
            let down = if context.modifiers.shift_key() { 0. } else { y };
            let moved = self.side.by(to_side) | self.scroll.by(down);
            self.load_more(context);
            moved
        } else {
            false
        };
        self.is_changed |= moved;
    }

    fn key(&mut self, event: &KeyEvent, context: &Context) -> bool {
        self.take_answers();
        self.is_changed = true;
        if let Some(is_used) = self.typed(event, context) {
            return is_used;
        }
        match &event.logical_key {
            Key::Named(NamedKey::Escape) if self.confirm.take().is_some() => true,
            Key::Named(NamedKey::Tab) => {
                self.next_focus(context.modifiers.shift_key());
                true
            }
            Key::Named(key) => match self.focus {
                Focus::Tree => self.tree_key(*key, context),
                Focus::Table => self.table_key(*key, context),
                Focus::Value => self.value_key(*key),
                Focus::Filter => false,
            },
            Key::Character(key)
                if keys::has_command(context.modifiers) && key.eq_ignore_ascii_case("c") =>
            {
                self.copy(context);
                true
            }
            _ => false,
        }
    }

    fn insert(&mut self, text: &str, _: &Context) {
        self.is_changed = true;
        if let Some(edit) = &mut self.edit {
            edit.field.insert(text);
        } else if self.focus == Focus::Filter {
            self.filter.insert(text);
            self.arrange();
        }
    }

    fn blur(&mut self, _: &Context) {
        self.confirm = None;
        self.is_changed = true;
    }

    fn status(&self) -> Option<String> {
        if let Some(message) = &self.message {
            return Some(message.clone());
        }
        if self.place.origin.is_empty() || self.place.kind == Kind::Caches {
            return None;
        }
        let what = match (self.rows.len(), self.has_more) {
            (count, true) => format!("The first {count} records, more when you scroll"),
            (1, false) => "1 entry".into(),
            (count, false) => format!("{count} entries"),
        };
        Some(match self.visible.len() {
            shown if shown < self.rows.len() => format!("{shown} shown of: {what}"),
            _ => what,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_frames_by_origin() {
        let frame = |id: &str, url: &str| (Some(id.to_owned()), url.to_owned());
        let origins = origins_of(&[
            (None, "https://a.test/one".into()),
            frame("2", "https://b.test:8443/"),
            frame("3", "https://a.test/two"),
            frame("4", "about:srcdoc"),
            frame("5", "data:text/html,x"),
        ]);
        let names: Vec<_> = origins.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, ["https://a.test", "https://b.test:8443"]);
        assert_eq!(origins[0].addresses.len(), 2);
        assert_eq!((&origins[0].frame, origins[1].frame.as_deref()), (&None, Some("2")));
    }

    #[test]
    fn filters_and_sorts() {
        let row = |cells: [&str; 2]| Row {
            id: cells[0].into(),
            cells: cells.map(str::to_owned).to_vec(),
            data: Value::Null,
        };
        let rows = [row(["b", "10"]), row(["A", "9"]), row(["c", "text B"])];
        assert_eq!(arrange(&rows, "", None), [0, 1, 2]);
        assert_eq!(arrange(&rows, " B ", None), [0, 2]);
        assert_eq!(arrange(&rows, "", Some((0, false))), [1, 0, 2]);
        // Numbers by their size, and before text.
        assert_eq!(arrange(&rows, "", Some((1, false))), [1, 0, 2]);
        assert_eq!(arrange(&rows, "", Some((1, true))), [2, 0, 1]);
        // Out of reach for a kind of storage with fewer columns.
        assert_eq!(arrange(&rows, "", Some((7, false))).len(), 3);
    }

    #[test]
    fn many_rows_are_quick() {
        let rows: Vec<_> = (0..20_000)
            .map(|n| Row { id: n.to_string(), cells: vec![n.to_string(), "x".repeat(50)], data: Value::Null })
            .collect();
        let start = std::time::Instant::now();
        assert_eq!(arrange(&rows, "1999", Some((0, true)))[0], 19_999);
        assert!(start.elapsed().as_millis() < 1000);
    }

    #[test]
    fn indents_json() {
        assert!(is_json(" {\"a\":1}") && !is_json("{a: 1}") && !is_json("12"));
        assert_eq!(
            indented(r#"{"a":[1,{"b,{":"\"}"}],"c":{ },"d":[]}"#),
            "{\n  \"a\": [\n    1,\n    {\n      \"b,{\": \"\\\"}\"\n    }\n  ],\n  \"c\": {},\n  \"d\": []\n}",
        );
        assert_eq!(
            indented("{at: Date(1970-01-01T00:00:00.000Z), m: Map(1) {1 => \"x\"}}"),
            "{\n  at: Date(1970-01-01T00:00:00.000Z),\n  m: Map(1) {\n    1 => \"x\"\n  }\n}",
        );
        // What was cut off, and what closes more than it opens.
        assert_eq!(indented("[1, \"ab…"), "[\n  1,\n  \"ab…");
        assert_eq!(indented("]]"), "\n]\n]");
    }

    #[test]
    fn wraps_lines() {
        let text = "abcde\n\näöü漢字";
        let lines: Vec<_> = wrapped(text, 3).into_iter().map(|line| &text[line]).collect();
        assert_eq!(lines, ["abc", "de", "", "äöü", "漢", "字"]);
        assert_eq!(wrapped("", 3).len(), 1);
    }

    #[test]
    fn reads_and_writes_dates() {
        let end = parse_expiry("2030-01-31 12:00").unwrap();
        assert_eq!(expiry_text(end), "2030-01-31 12:00:00");
        assert_eq!(parse_expiry(&expiry_text(end)), Some(end));
        assert_eq!(parse_expiry("2030-01-31T13:00:00+01:00"), Some(end));
        assert_eq!(parse_expiry("2030-01-31"), Some(end - 43200.));
        assert_eq!(parse_expiry(" session "), Some(-1.));
        assert_eq!(parse_expiry("tomorrow"), None);
        assert_eq!(expiry_text(-1.), "Session");
        assert_eq!(expiry_text(f64::MAX), "?");
    }

    #[test]
    fn changes_cookies() {
        let cookie = json!({
            "name": "a", "value": "1", "domain": "a.test", "path": "/x", "expires": -1.0, "size": 2,
            "httpOnly": true, "secure": true, "sameSite": "Lax",
            "partitionKey": { "topLevelSite": "https://b.test", "hasCrossSiteAncestor": true },
        });
        let change = |column, text| changed_cookie(&cookie, "https://a.test", column, text);
        let value = change(VALUE, "2").unwrap();
        assert_eq!((&value["value"], &value["httpOnly"]), (&json!("2"), &json!(true)));
        assert_eq!(value["partitionKey"], cookie["partitionKey"]);
        // It is only for its own host, and stays so.
        assert!(value.get("domain").is_none() && value.get("size").is_none());
        assert_eq!(change(DOMAIN, ".a.test").unwrap()["domain"], ".a.test");
        assert!(change(DOMAIN, "a.test").unwrap().get("domain").is_none());
        assert_eq!(change(SECURE, "").unwrap()["secure"], false);
        assert_eq!(change(SAME_SITE, "strict").unwrap()["sameSite"], "Strict");
        assert!(change(SAME_SITE, "").unwrap().get("sameSite").is_none());
        assert!(change(SAME_SITE, "maybe").is_err());
        assert!(change(EXPIRES, "soon").is_err());
        assert!(change(5, "3").is_err());
        // With and without a dot, one takes the place of the other.
        let mut below = cookie.clone();
        below["domain"] = ".a.test".into();
        assert_eq!(cookie_id(&below), cookie_id(&cookie));
        assert_eq!(deletion(&cookie)["partitionKey"], cookie["partitionKey"]);
    }

    #[test]
    fn makes_rows_of_answers() {
        let rows = cookie_rows(&json!({ "cookies": [{
            "name": "a", "value": "1", "domain": ".a.test", "path": "/", "expires": 0, "size": 2,
            "httpOnly": true, "secure": false,
        }] }));
        assert_eq!(rows[0].cells.len(), COOKIE_COLUMNS.len());
        assert_eq!(rows[0].cells[EXPIRES], "1970-01-01 00:00:00");
        assert_eq!((&*rows[0].cells[HTTP_ONLY], &*rows[0].cells[SECURE]), ("✓", ""));
        let stores = store_rows(&json!({ "databaseWithObjectStores": { "objectStores": [{
            "name": "s", "keyPath": { "type": "array", "array": ["a", "b"] }, "autoIncrement": true,
            "indexes": [{ "name": "i", "keyPath": { "type": "string", "string": "x" }, "unique": true }],
        }] } }));
        assert_eq!(stores[0].cells, ["s", "[a, b]", "✓", "i (x, unique)"]);
        // What a page's process says need not make sense.
        for answer in [json!(null), json!({ "cookies": [1], "entries": [{}] }), json!([])] {
            cookie_rows(&answer);
            item_rows(&answer);
            record_rows(&answer);
            store_rows(&answer);
        }
    }

    #[test]
    fn lists_places_and_applies_changes() {
        let mut storage = Storage::new();
        storage.origins = origins_of(&[(None, "https://a.test/".into())]);
        assert_eq!(storage.tree_lines().len(), 10);
        let databases = Place::new(Kind::Databases, "https://a.test");
        storage.databases.insert("https://a.test".into(), vec!["d".into()]);
        assert_eq!(storage.tree_lines().len(), 10);
        storage.open.insert(databases.clone());
        assert_eq!(storage.tree_lines().len(), 11);
        let database = Place { database: Some("d".into()), ..databases.clone() };
        assert_eq!(database.parent().as_ref(), Some(&databases));

        storage.place = Place::new(Kind::Local, "https://a.test");
        storage.apply("domStorageItemAdded", &json!({ "key": "k", "newValue": "1" }));
        storage.apply("domStorageItemUpdated", &json!({ "key": "k", "newValue": "2" }));
        storage.apply("domStorageItemAdded", &json!({ "key": "l", "newValue": "3" }));
        storage.apply("domStorageItemRemoved", &json!({ "key": "l" }));
        assert_eq!(storage.rows.len(), 1);
        assert_eq!(storage.rows[0].cells, ["k", "2"]);
        storage.apply("domStorageItemsCleared", &json!({}));
        assert!(storage.rows.is_empty());
    }

    #[test]
    fn old_answers_do_not_count() {
        let mut storage = Storage::new();
        storage.place = Place::new(Kind::Local, "https://a.test");
        storage.load = 2;
        let answer = |value: &str| Ok(json!({ "entries": [["k", value]] }));
        storage.take_answer(Reply::Rows { load: 2, is_more: false }, answer("new"));
        storage.take_answer(Reply::Rows { load: 1, is_more: false }, answer("old"));
        assert_eq!(storage.rows[0].cells[VALUE], "new");
        storage.chosen = Some("k".into());
        storage.update_detail();
        assert_eq!(storage.detail.as_ref().unwrap().text, "new");
        storage.take_answer(Reply::Rows { load: 2, is_more: false }, answer("newer"));
        assert_eq!(storage.detail.as_ref().unwrap().text, "newer");
    }
}
