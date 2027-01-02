//! Reading a story as a book: a page of the browser's own at `sanderling://reader`, which shows only
//! what there is to read on a web page.
//!
//! `extract.js` runs in the web page and answers with the story. What it says is checked here, as the
//! page may have put anything into it: it is text and addresses, never HTML, and the reader makes its
//! own elements for them. So no script, style or frame of the web page comes along. The reader has a
//! process to itself, which can reach neither the settings nor the data of any site.
//!
//! What it asks the browser is answered in `browser/reading.rs`.

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::settings_page::SCHEME;

pub const HOST: &str = "reader";
pub const PAGE: &str = include_str!("page.html");
/// Its first lines say what it answers.
pub const EXTRACT: &str = include_str!("extract.js");

/// Its own files, and the pictures of the story.
pub const POLICY: &str = "default-src 'none'; script-src sanderling://reader/page.js; \
    style-src sanderling://reader/page.css; font-src sanderling://reader; \
    img-src https: http: data:; connect-src sanderling://reader; \
    base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// Keeps how the reader looks and how far each story has been read.
const FILE: &str = "reading.json";
/// How many stories it knows the place in. Those that were read last stay.
const MOST_PLACES: usize = 500;
/// Stories that the pages for reading can still ask for.
const MOST_STORIES: usize = 12;

/// In bytes, of what a page answers.
const LONGEST_ANSWER: usize = 8 * 1024 * 1024;
const MOST_BLOCKS: usize = 20_000;
/// Lists and quotes in each other.
const DEEPEST: usize = 8;
const LONGEST_ADDRESS: usize = 8 * 1024;
const LONGEST_PICTURE: usize = 2 * 1024 * 1024;

/// The content of a file that the page asks for, and its type.
pub fn file(path: &str) -> Option<(&'static [u8], &'static str)> {
    const FONT: &str = "font/woff2";
    Some(match path {
        "/page.css" => (include_bytes!("page.css"), "text/css; charset=utf-8"),
        "/page.js" => (include_bytes!("page.js"), "text/javascript; charset=utf-8"),
        "/literata.woff2" => (include_bytes!("fonts/literata.woff2"), FONT),
        "/literata-italic.woff2" => (include_bytes!("fonts/literata-italic.woff2"), FONT),
        "/literata-ext.woff2" => (include_bytes!("fonts/literata-ext.woff2"), FONT),
        "/literata-ext-italic.woff2" => (include_bytes!("fonts/literata-ext-italic.woff2"), FONT),
        "/atkinson.woff2" => (include_bytes!("fonts/atkinson.woff2"), FONT),
        "/atkinson-italic.woff2" => (include_bytes!("fonts/atkinson-italic.woff2"), FONT),
        _ => return None,
    })
}

/// Where the story of a web page is read. Leaves out which part of the page was shown.
pub fn address(page: &Url) -> Url {
    let page = without_fragment(page);
    let mut address = Url::parse(&format!("{SCHEME}://{HOST}/")).expect("is an address");
    address.set_query(Some(page.as_str()));
    address
}

/// The web page that a story is from. None for every other address.
pub fn source(url: &Url) -> Option<Url> {
    if url.scheme() != SCHEME || url.host_str() != Some(HOST) {
        return None;
    }
    let page = Url::parse(url.query()?).ok()?;
    is_web(&page).then_some(page)
}

fn is_web(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.as_str().len() <= LONGEST_ADDRESS
}

/// A piece of a line, all of which looks the same.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Span {
    text: String,
    #[serde(skip_serializing_if = "is_false")]
    b: bool,
    #[serde(skip_serializing_if = "is_false")]
    i: bool,
    /// Code.
    #[serde(skip_serializing_if = "is_false")]
    c: bool,
    #[serde(skip_serializing_if = "is_false")]
    s: bool,
    #[serde(skip_serializing_if = "is_false")]
    sup: bool,
    #[serde(skip_serializing_if = "is_false")]
    sub: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    href: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Cell {
    head: bool,
    span: u8,
    spans: Vec<Span>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Block {
    Text {
        spans: Vec<Span>,
    },
    Heading {
        level: u8,
        spans: Vec<Span>,
    },
    Quote {
        blocks: Vec<Block>,
    },
    List {
        ordered: bool,
        start: i32,
        items: Vec<Vec<Block>>,
    },
    Picture {
        src: String,
        alt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
        caption: Vec<Span>,
    },
    Code {
        text: String,
    },
    Table {
        caption: Vec<Span>,
        rows: Vec<Vec<Cell>>,
    },
    /// Is only a link to one.
    Film {
        href: String,
        title: String,
    },
    Rule,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Story {
    title: String,
    summary: String,
    author: String,
    site: String,
    published: String,
    language: String,
    is_right_to_left: bool,
    /// The address of a picture for the first page, or nothing.
    cover: String,
    blocks: Vec<Block>,
}

impl Story {
    /// Reads what the web page at `page` has answered. None if that is no story.
    pub fn read(answer: &str, page: &Url) -> Option<Self> {
        if answer.len() > LONGEST_ANSWER {
            return None;
        }
        // Goes only so deep by itself.
        let mut story: Self = serde_json::from_str(answer).ok()?;
        let is_secure = page.scheme() == "https";
        if story.cover.starts_with("data:") || !check_picture(&mut story.cover, is_secure) {
            story.cover.clear();
        }
        let is_language = |letter: char| letter.is_ascii_alphanumeric() || letter == '-';
        if !story.language.chars().all(is_language) {
            story.language.clear();
        }
        let mut left = MOST_BLOCKS;
        check(&mut story.blocks, &mut left, 0, is_secure);
        (!story.blocks.is_empty()).then_some(story)
    }
}

/// Takes out what the reader must not show.
fn check(blocks: &mut Vec<Block>, left: &mut usize, depth: usize, is_secure: bool) {
    blocks.retain_mut(|block| {
        if *left == 0 || depth == DEEPEST {
            return false;
        }
        *left -= 1;
        match block {
            Block::Text { spans } => check_spans(spans),
            Block::Heading { level, spans } => {
                *level = (*level).clamp(2, 4);
                check_spans(spans);
            }
            Block::Quote { blocks } => check(blocks, left, depth + 1, is_secure),
            Block::List { items, .. } => {
                for item in items.iter_mut() {
                    check(item, left, depth + 1, is_secure);
                }
                items.retain(|item| !item.is_empty());
            }
            Block::Picture { src, caption, .. } => {
                check_spans(caption);
                return check_picture(src, is_secure);
            }
            Block::Table { caption, rows } => {
                check_spans(caption);
                for cell in rows.iter_mut().flatten() {
                    cell.span = cell.span.clamp(1, 12);
                    check_spans(&mut cell.spans);
                }
            }
            Block::Film { href, .. } => return Url::parse(href).is_ok_and(|url| is_web(&url)),
            Block::Code { .. } | Block::Rule => {}
        }
        true
    });
}

/// Links only lead to the web. The engine would not follow the others from here either.
fn check_spans(spans: &mut [Span]) {
    for span in spans {
        if let Some(href) = &span.href
            && !Url::parse(href).is_ok_and(|url| is_web(&url))
        {
            span.href = None;
        }
    }
}

/// Whether it may be shown. Pictures of a secure page are fetched in a secure way, as the page itself
/// would have done. Others on the same network could see and swap them otherwise.
fn check_picture(address: &mut String, is_secure: bool) -> bool {
    const KINDS: [&str; 5] = ["png", "jpeg", "webp", "gif", "avif"];
    if let Some(rest) = address.strip_prefix("data:image/") {
        let is_known = KINDS.iter().any(|kind| {
            let after = rest.strip_prefix(kind);
            after.is_some_and(|after| after.starts_with([';', ',']))
        });
        return is_known && address.len() <= LONGEST_PICTURE;
    }
    let Ok(mut url) = Url::parse(address) else {
        return false;
    };
    if !is_web(&url) {
        return false;
    }
    if is_secure && url.scheme() == "http" {
        if url.set_scheme("https").is_err() {
            return false;
        }
        *address = url.into();
    }
    true
}

/// How the user wants to read.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Look {
    paper: Paper,
    font: Font,
    /// A step of `SIZES` in page.js.
    size: u8,
    width: Width,
    leading: Leading,
    layout: Layout,
    /// Whether the lines end at the same place.
    is_justified: bool,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            paper: Paper::Auto,
            font: Font::Book,
            size: 3,
            width: Width::Normal,
            leading: Leading::Normal,
            layout: Layout::Pages,
            is_justified: false,
        }
    }
}

macro_rules! choice {
    ($name:ident: $($value:ident),+) => {
        #[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
        #[serde(rename_all = "lowercase")]
        pub enum $name {
            $($value),+
        }
    };
}
// Auto is as the browser is: light paper or night.
choice!(Paper: Auto, Paper, Sepia, Grey, Night);
choice!(Font: Book, Clear, System);
choice!(Width: Narrow, Normal, Wide);
choice!(Leading: Tight, Normal, Loose);
choice!(Layout: Pages, Scroll);

const MOST_SIZE: u8 = 9;

/// How far a story has been read.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Place {
    /// Which of the blocks with text, and how many letters into it.
    block: u32,
    offset: u32,
    is_done: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Read {
    page: Url,
    place: Place,
    /// In seconds since 1970.
    at: u64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Kept {
    look: Look,
    /// The one that was read last is at the end.
    places: Vec<Read>,
}

/// What the reader knows.
#[derive(Default)]
pub struct Reading {
    /// None keeps nothing.
    file: Option<PathBuf>,
    kept: Kept,
    /// By the address of the web page. The newest is at the end.
    stories: Vec<(Url, Story)>,
}

impl Reading {
    /// `folder` is that of the browser. Private windows only read there.
    pub fn open(folder: Option<PathBuf>, may_write: bool) -> Self {
        let file = folder.map(|folder| folder.join(FILE));
        let kept: Option<Kept> = file.as_deref().and_then(sanderling_vault::read_json);
        let mut kept = kept.unwrap_or_default();
        kept.look.size = kept.look.size.min(MOST_SIZE);
        Self {
            file: file.filter(|_| may_write),
            kept,
            stories: Vec::new(),
        }
    }

    pub fn add(&mut self, page: Url, story: Story) {
        self.stories.retain(|(other, _)| *other != page);
        if self.stories.len() == MOST_STORIES {
            self.stories.remove(0);
        }
        self.stories.push((page, story));
    }

    pub fn story(&self, page: &Url) -> Option<&Story> {
        let found = self.stories.iter().find(|(other, _)| other == page);
        found.map(|(_, story)| story)
    }

    pub fn look(&self) -> Look {
        self.kept.look
    }

    pub fn set_look(&mut self, look: Look) {
        self.kept.look = Look {
            size: look.size.min(MOST_SIZE),
            ..look
        };
        self.save();
    }

    pub fn place(&self, page: &Url) -> Option<Place> {
        let page = without_fragment(page);
        let read = self.kept.places.iter().find(|read| read.page == page);
        read.map(|read| read.place)
    }

    /// Keeps how far a story has been read. At its start there is nothing to keep.
    pub fn set_place(&mut self, page: &Url, place: Place) {
        let page = without_fragment(page);
        let places = &mut self.kept.places;
        let before = places.len();
        places.retain(|read| read.page != page);
        if place.block == 0 && place.offset == 0 {
            if places.len() != before {
                self.save();
            }
            return;
        }
        if places.len() >= MOST_PLACES {
            places.remove(0);
        }
        let at = now();
        places.push(Read { page, place, at });
        self.save();
    }

    /// Forgets what was read in this time, or everything.
    pub fn forget(&mut self, last: Option<Duration>) {
        let since = last.map_or(0, |last| now().saturating_sub(last.as_secs()));
        self.kept.places.retain(|read| read.at < since);
        self.save();
    }

    /// Forgets the pages that the history has forgotten.
    pub fn forget_page(&mut self, page: &Url) {
        let page = without_fragment(page);
        if self.kept.places.iter().any(|read| read.page == page) {
            self.kept.places.retain(|read| read.page != page);
            self.save();
        }
    }

    /// Lets go of the stories that no tab shows.
    pub fn keep_only(&mut self, shown: &HashSet<Url>) {
        self.stories.retain(|(page, _)| shown.contains(page));
    }

    fn save(&self) {
        if let Some(file) = &self.file {
            sanderling_vault::write_json(file, &self.kept);
        }
    }
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}

fn without_fragment(page: &Url) -> Url {
    let mut page = page.clone();
    page.set_fragment(None);
    page
}

/// What of a story is read aloud: the title, then texts and headings. Code, tables and what stands
/// under pictures are left out.
#[derive(Debug, PartialEq)]
pub struct Aloud {
    paragraphs: Vec<Paragraph>,
}

#[derive(Debug, Default, PartialEq)]
struct Paragraph {
    /// Which of the parts that the page counts. None for the title.
    block: Option<usize>,
    text: String,
    /// Where pieces begin, in bytes of `text` and as the page counts: in UTF-16, without line breaks.
    pieces: Vec<(usize, usize)>,
}

impl Paragraph {
    fn new(block: usize, spans: &[Span]) -> Self {
        let mut made = Self {
            block: Some(block),
            ..Self::default()
        };
        let mut counted = 0;
        for span in spans {
            // Numbers of footnotes.
            let is_read = !span.sup || span.text.chars().any(char::is_alphabetic);
            for (index, line) in span.text.split('\n').enumerate() {
                if index > 0 && is_read {
                    made.text.push(' ');
                }
                if is_read {
                    made.pieces.push((made.text.len(), counted));
                    made.text.push_str(line);
                }
                counted += line.encode_utf16().count();
            }
        }
        made
    }

    /// Where the page has this byte of the text.
    fn count(&self, byte: usize, is_end: bool) -> usize {
        let is_before = |start: usize| start < byte || (start == byte && !is_end);
        let piece = self.pieces.iter().rfind(|(start, _)| is_before(*start));
        let (start, counted) = piece.copied().unwrap_or_default();
        counted
            + self
                .text
                .get(start..byte)
                .map_or(0, |text| text.encode_utf16().count())
    }
}

impl Aloud {
    pub fn texts(&self) -> Vec<String> {
        self.paragraphs
            .iter()
            .map(|paragraph| paragraph.text.clone())
            .collect()
    }

    /// The paragraph that begins at this block or after it. None is the title.
    pub fn from(&self, block: Option<usize>) -> usize {
        let position = self
            .paragraphs
            .iter()
            .position(|paragraph| paragraph.block >= block);
        position.unwrap_or(self.paragraphs.len().saturating_sub(1))
    }

    /// The block of a sentence, and where in it the sentence begins and ends. None for the title.
    pub fn place(
        &self,
        paragraph: usize,
        sentence: &Range<usize>,
    ) -> Option<(usize, usize, usize)> {
        let paragraph = self.paragraphs.get(paragraph)?;
        let (start, end) = (sentence.start, sentence.end);
        Some((
            paragraph.block?,
            paragraph.count(start, false),
            paragraph.count(end, true),
        ))
    }
}

impl Story {
    /// None if there is no voice for its language. There is only an English one.
    pub fn aloud(&self) -> Option<Aloud> {
        let language = self.language.to_ascii_lowercase();
        let is_english = language.is_empty() || language.split(['-', '_']).next() == Some("en");
        if !is_english || self.is_right_to_left {
            return None;
        }
        let title = Paragraph {
            pieces: vec![(0, 0)],
            text: self.title.clone(),
            block: None,
        };
        let mut paragraphs = vec![title];
        read_blocks(&self.blocks, &mut 0, &mut paragraphs);
        paragraphs.retain(|paragraph| paragraph.text.chars().any(char::is_alphanumeric));
        // Many pages don't say their language, or the wrong one.
        let letters = paragraphs
            .iter()
            .flat_map(|paragraph| paragraph.text.chars());
        let (mut latin, mut others) = (0, 0);
        for letter in letters.filter(|letter| letter.is_alphabetic()) {
            *if letter.is_ascii() {
                &mut latin
            } else {
                &mut others
            } += 1;
        }
        (latin > 20 * others).then_some(Aloud { paragraphs })
    }
}

/// Counts as `counted` in page.js does.
fn read_blocks(blocks: &[Block], count: &mut usize, paragraphs: &mut Vec<Paragraph>) {
    for block in blocks {
        match block {
            Block::Text { spans } | Block::Heading { spans, .. } => {
                paragraphs.push(Paragraph::new(*count, spans));
                *count += 1;
            }
            Block::Code { .. } => *count += 1,
            Block::Quote { blocks } => read_blocks(blocks, count, paragraphs),
            Block::List { items, .. } => {
                items
                    .iter()
                    .for_each(|item| read_blocks(item, count, paragraphs));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn page() -> Url {
        Url::parse("https://example.com/story").unwrap()
    }

    fn story(blocks: Value) -> Value {
        json!({
            "title": "Birds", "summary": "", "author": "", "site": "a.test", "published": "",
            "language": "en-US", "is_right_to_left": false, "cover": "https://a.test/a.png",
            "blocks": blocks,
        })
    }

    fn read(story: &Value) -> Option<Story> {
        Story::read(&story.to_string(), &page())
    }

    #[test]
    fn addresses() {
        for page in [
            "https://a.test/b?c=d&e=%20f'\"",
            "http://a.test/%23/b?x=1%26y#part",
            "https://a.test/é?q=ö+%2B",
        ] {
            let page = url(page);
            let expected = without_fragment(&page);
            assert_eq!(source(&address(&expected)), Some(expected));
        }
        for other in [
            "https://reader/?https://a.test/",
            "sanderling://settings/?https://a.test/",
            "sanderling://reader/?javascript:alert(1)",
            "sanderling://reader/?file:///etc/passwd",
            "sanderling://reader/?sanderling://settings/",
            "sanderling://reader/",
        ] {
            assert_eq!(source(&url(other)), None, "{other}");
        }
    }

    #[test]
    fn nothing_harmful_comes_along() {
        let link = |href: &str| json!({"type": "text", "spans": [{"text": "a", "href": href}]});
        let picture = |src: &str| json!({"type": "picture", "src": src, "alt": "", "caption": []});
        let found = read(&story(json!([
            link("https://b.test/"),
            link("javascript:alert(1)"),
            link("sanderling://settings/"),
            link("file:///etc/passwd"),
            picture("https://a.test/b.jpg"),
            picture("data:image/png;base64,AAAA"),
            picture("data:image/svg+xml,<svg/>"),
            picture("file:///home/me/a.png"),
            picture("data:image/pngx,"),
            {"type": "heading", "level": 200, "spans": []},
            {"type": "film", "href": "javascript:alert(1)", "title": ""},
        ])))
        .unwrap();
        let links: Vec<_> = (found.blocks.iter())
            .filter_map(|block| match block {
                Block::Text { spans } => Some(spans[0].href.as_deref()),
                _ => None,
            })
            .collect();
        assert_eq!(links, [Some("https://b.test/"), None, None, None]);
        let pictures = |block: &&Block| matches!(block, Block::Picture { .. });
        assert_eq!(found.blocks.iter().filter(pictures).count(), 2);
        assert!(
            found
                .blocks
                .iter()
                .any(|block| matches!(block, Block::Heading { level: 4, .. }))
        );
        assert!(
            !found
                .blocks
                .iter()
                .any(|block| matches!(block, Block::Film { .. }))
        );
    }

    #[test]
    fn limits() {
        assert_eq!(read(&story(json!([]))), None);
        assert_eq!(Story::read("null", &page()), None);
        assert!(read(&story(json!([{"type": "html", "html": "<script>"}]))).is_none());
        let many = vec![json!({"type": "rule"}); MOST_BLOCKS + 5];
        assert_eq!(read(&story(many.into())).unwrap().blocks.len(), MOST_BLOCKS);

        let mut deep = json!({"type": "rule"});
        for _ in 0..20 {
            deep = json!({"type": "quote", "blocks": [deep]});
        }
        let found = read(&story(json!([deep]))).unwrap();
        let mut depth = 0;
        let mut blocks = &found.blocks;
        while let [Block::Quote { blocks: inner }] = &blocks[..] {
            blocks = inner;
            depth += 1;
        }
        assert_eq!(depth, DEEPEST);

        let mut strange = story(json!([{"type": "rule"}]));
        strange["language"] = "en\" onload=".into();
        strange["cover"] = "data:image/png,".into();
        let found = read(&strange).unwrap();
        assert!(found.language.is_empty() && found.cover.is_empty());
    }

    #[test]
    fn keeps_the_place() {
        let folder =
            std::env::temp_dir().join(format!("sanderling-reading-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let open = |may_write| Reading::open(Some(folder.clone()), may_write);
        let (one, other) = (url("https://a.test/1#part"), url("https://a.test/2"));
        let place = Place {
            block: 7,
            offset: 3,
            is_done: false,
        };
        let look = Look {
            paper: Paper::Night,
            size: 200,
            ..Look::default()
        };

        let mut reading = open(true);
        reading.set_place(&one, place);
        reading.set_place(&other, place);
        reading.set_look(look);
        let mut reading = open(true);
        assert_eq!(reading.place(&url("https://a.test/1")), Some(place));
        assert_eq!(
            reading.look(),
            Look {
                size: MOST_SIZE,
                ..look
            }
        );
        // Back at the start.
        reading.set_place(&one, Place::default());
        assert_eq!(open(true).place(&one), None);

        // Private windows leave nothing behind.
        let mut private = open(false);
        private.set_place(&one, place);
        private.set_look(Look::default());
        assert_eq!(private.place(&one), Some(place));
        assert_eq!(open(true).place(&one), None);
        assert_eq!(open(true).look().paper, Paper::Night);

        reading.forget(None);
        assert_eq!(open(true).place(&other), None);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_page_knows_the_same_choices() {
        let script = include_str!("page.js");
        let sizes = script
            .split("SIZES = [")
            .nth(1)
            .and_then(|rest| rest.split(']').next());
        assert_eq!(
            sizes.unwrap().split(',').count(),
            usize::from(MOST_SIZE) + 1
        );
    }

    #[test]
    fn is_read_aloud() {
        let story = |language: &str| {
            let blocks = json!([
                { "type": "text", "spans": [{ "text": "Caf\u{e9} one.\nTwo" }, { "text": "[1]", "sup": true }, { "text": ". Three." }] },
                { "type": "code", "text": "x = 1" },
                { "type": "rule" },
                { "type": "list", "ordered": false, "start": 1, "items": [[{ "type": "text", "spans": [{ "text": "An item of the list" }] }]] },
            ]);
            let story = json!({
                "title": "Title", "summary": "", "author": "", "site": "", "published": "", "cover": "",
                "language": language, "is_right_to_left": false, "blocks": blocks,
            });
            Story::read(&story.to_string(), &page()).unwrap()
        };
        assert!(story("de").aloud().is_none());
        let aloud = story("en-US").aloud().unwrap();
        assert_eq!(
            aloud.texts(),
            ["Title", "Caf\u{e9} one. Two. Three.", "An item of the list"]
        );
        assert_eq!(aloud.place(0, &(0..5)), None);
        // "Two." is at byte 11. The page has no letter for the line break, but those of the footnote.
        assert_eq!(aloud.place(1, &(0..10)), Some((0, 0, 9)));
        assert_eq!(aloud.place(1, &(11..15)), Some((0, 9, 16)));
        assert_eq!(aloud.place(1, &(16..22)), Some((0, 17, 23)));
        assert_eq!(aloud.place(2, &(0..2)), Some((2, 0, 2)));
        assert_eq!(
            (
                aloud.from(None),
                aloud.from(Some(0)),
                aloud.from(Some(1)),
                aloud.from(Some(9))
            ),
            (0, 1, 2, 2)
        );
    }

    #[test]
    fn pictures_of_secure_pages() {
        let fetched = |address: &str, page: &str| {
            let mut address = address.to_owned();
            let is_secure = page.starts_with("https:");
            check_picture(&mut address, is_secure).then_some(address)
        };
        let secure = Some("https://a.com/b.png".to_owned());
        assert_eq!(fetched("http://a.com/b.png", "https://a.com/"), secure);
        assert_eq!(fetched("https://a.com/b.png", "http://a.com/"), secure);
        let open = "http://a.com/b.png";
        assert_eq!(fetched(open, "http://a.com/").as_deref(), Some(open));
        assert_eq!(fetched("ftp://a.com/b.png", "https://a.com/"), None);
    }
}
