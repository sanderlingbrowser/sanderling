//! Finds pages by any part of their address, title and description while the user types.
//!
//! Two things make this fast:
//!
//! - Pages stand in the order of how much they are used, best first, and the search ends as soon
//!   as no page further down can still beat those found. This works because the rank of a page
//!   never fades by itself: instead, newer visits count for more. See `rank`.
//! - Of all pages that have a certain group of three letters, the bits are kept next to each other.
//!   A few operations on them tell for 64 pages at a time which can have the words at all. Only
//!   the texts of those are read.
//!
//! The texts are kept in small letters, so that they can be searched as they are. One more bit for
//! each letter tells which were large.

use std::collections::{BTreeMap, HashMap};
use std::ops::Bound;

use memchr::memmem::Finder;
use percent_encoding::percent_decode_str;

use super::fold::{fold, is_start};

/// How long it takes for a visit to count half as much, in milliseconds.
const HALF_LIFE: f64 = 30.0 * 24.0 * 3600.0 * 1000.0;

/// Pages in a block, and the bits that each has.
const BLOCK: usize = 4096;
const WORDS: usize = BLOCK / 64;
const ROWS: usize = 1024;

/// What a match adds to the rank of its page at most. See `Term::look`, `Index::weigh`.
const BEST_MATCH: f32 = BEST_TERM + PHRASE + FRONT_PAGE;
const BEST_TERM: f32 = 5.5;
/// For words that stand together as they were typed.
const PHRASE: f32 = 1.5;
const FRONT_PAGE: f32 = 1.0;

/// After this many matches the others, which are used less, are not worth the time.
const MOST_MATCHES: usize = 4000;
const MOST_TERMS: usize = 8;
/// A term is looked for with this many of its letter groups.
const MOST_ROWS: usize = 12;
const LONGEST_TITLE: usize = 300;
const LONGEST_ABOUT: usize = 400;

/// How much one visit is worth. The ranks of two pages keep their order as time goes by, and one
/// more means twice as many visits, or visits that are one `HALF_LIFE` younger.
pub fn rank(time: i64, weight: f64) -> f32 {
    (time as f64 / HALF_LIFE + weight.log2()) as f32
}

/// The rank of a page with the visits of both.
pub fn add_ranks(a: f32, b: f32) -> f32 {
    let (more, less) = (a.max(b), a.min(b));
    more + (less - more).exp2().ln_1p() / std::f32::consts::LN_2
}

/// A page to put into an index.
pub struct Page {
    pub url: String,
    pub title: String,
    /// What the page says about itself.
    pub about: String,
    pub rank: f32,
    /// Whether the user has gone there on purpose, by typing its address or with a bookmark.
    pub is_chosen: bool,
}

struct Entry {
    /// Where the address, the title and the description are in `texts`, one after the other with
    /// a line break between them.
    start: usize,
    url: u16,
    title: u16,
    about: u16,
    /// How much of the address is before what people type.
    prefix: u8,
    rank: f32,
    /// The same three as they are searched, when that differs in more than large letters.
    folded: Option<Box<Folded>>,
}

struct Folded {
    text: Box<str>,
    url: usize,
    title: usize,
}

/// For each row, which has the pages with the same letter groups, one bit for each page.
struct Block {
    rows: Box<[[u64; WORDS]]>,
    live: [u64; WORDS],
}

/// All pages with the same host.
struct Site {
    rank: f32,
    is_chosen: bool,
    /// The front page.
    url: Box<str>,
    /// The rank of the page that `url` is from.
    best: f32,
}

#[derive(Default)]
pub struct Index {
    entries: Vec<Entry>,
    /// Those before this one are in the order of their ranks.
    sorted: usize,
    blocks: Vec<Block>,
    texts: String,
    /// The bytes of `texts` that were large letters.
    large: Vec<u64>,
    /// By the hash of the address.
    places: HashMap<u64, u32, rustc_hash::FxBuildHasher>,
    /// By the host without `www.`.
    sites: BTreeMap<Box<str>, Site>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub page: usize,
    pub score: f32,
}

/// The rest of an address that the user has started to type.
#[derive(Clone, Debug, PartialEq)]
pub struct Completion {
    pub rest: String,
    pub url: String,
    rank: f32,
}

struct Term<'a> {
    finder: Finder<'a>,
    length: usize,
    /// With one or two letters only the starts of words count, as they are everywhere else.
    is_short: bool,
}

/// What is typed, in the form that is searched.
pub struct Query {
    text: String,
}

impl Query {
    pub fn new(typed: &str) -> Self {
        let mut text = String::new();
        fold(typed.trim(), &mut text);
        let start = text.len() - without_prefix(&text).len();
        text.drain(..start);
        Self { text }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn terms(&self) -> impl Iterator<Item = &str> {
        self.text
            .split_whitespace()
            .map(|term| match term.chars().nth(2) {
                Some(_) => term,
                None => term.trim_start_matches(|c: char| !c.is_alphanumeric()),
            })
            .filter(|term| !term.is_empty())
            .take(MOST_TERMS)
    }
}

impl Index {
    pub fn new(mut pages: Vec<Page>) -> Self {
        pages.sort_by(|a, b| b.rank.total_cmp(&a.rank));
        let mut index = Self::default();
        index.places.reserve(pages.len());
        index.entries.reserve_exact(pages.len());
        let length = |page: &Page| page.url.len() + page.title.len() + page.about.len() + 2;
        index.texts.reserve_exact(pages.iter().map(length).sum());
        for page in pages {
            if !index.places.contains_key(&hash(&page.url)) {
                index.note_site(&page.url, page.rank, page.is_chosen);
                index.push(&page.url, &page.title, &page.about, page.rank);
            }
        }
        index.sorted = index.entries.len();
        index
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.places.len()
    }

    pub fn url(&self, page: usize) -> String {
        let entry = &self.entries[page];
        self.original(entry.start, entry.url)
    }

    pub fn title(&self, page: usize) -> String {
        let entry = &self.entries[page];
        self.original(entry.start + usize::from(entry.url) + 1, entry.title)
    }

    fn about(&self, page: usize) -> String {
        let entry = &self.entries[page];
        let start = entry.start + usize::from(entry.url) + usize::from(entry.title) + 2;
        self.original(start, entry.about)
    }

    /// A text with its large letters.
    fn original(&self, start: usize, length: u16) -> String {
        let text = &self.texts[start..start + usize::from(length)];
        let is_large = |place: usize| self.large[place / 64] & (1 << (place % 64)) != 0;
        text.char_indices()
            .map(|(place, letter)| match is_large(start + place) {
                true => letter.to_ascii_uppercase(),
                false => letter,
            })
            .collect()
    }

    pub fn rank(&self, page: usize) -> f32 {
        self.entries[page].rank
    }

    pub fn find(&self, url: &str) -> Option<usize> {
        let page = *self.places.get(&hash(url))? as usize;
        (self.url(page) == url).then_some(page)
    }

    pub fn find_hash(&self, url: u64) -> Option<usize> {
        self.places.get(&url).map(|page| *page as usize)
    }

    // Changing

    /// Adds a visit. An empty title or description leaves the one there is.
    pub fn visit(&mut self, page: &Page) {
        self.note_site(&page.url, page.rank, page.is_chosen);
        let Some(old) = self.find(&page.url) else {
            self.push(&page.url, &page.title, &page.about, page.rank);
            return;
        };
        self.describe(&page.url, &page.title, &page.about);
        let rank = add_ranks(self.entries[old].rank, page.rank);
        if old >= self.sorted {
            self.entries[old].rank = rank;
            return;
        }
        // To the unsorted end, as it would no longer be in order.
        let (title, about) = (self.title(old), self.about(old));
        self.kill(old);
        self.push(&page.url, &title, &about, rank);
    }

    /// Changes what is known about a page that is there. Empty texts change nothing.
    pub fn describe(&mut self, url: &str, title: &str, about: &str) {
        let Some(page) = self.find(url) else { return };
        let (old_title, old_about) = (self.title(page), self.about(page));
        let title = if title.is_empty() { &old_title } else { title };
        let about = if about.is_empty() { &old_about } else { about };
        if title == old_title && about == old_about {
            return;
        }
        // The old texts stay behind, and so do their bits, which only costs a look in vain.
        let entry = self.entry(url, title, about, self.entries[page].rank);
        self.entries[page] = entry;
        self.note_letters(page);
    }

    pub fn remove(&mut self, url: &str) {
        let Some(page) = self.find(url) else { return };
        self.places.remove(&hash(url));
        self.kill(page);
        // What is left of its site.
        let Some(host) = host(url).map(Box::<str>::from) else {
            return;
        };
        let Some(site) = self.sites.remove(&host) else {
            return;
        };
        let others: Vec<_> = (0..self.entries.len())
            .filter(|page| self.is_live(*page))
            .map(|page| (self.url(page), self.entries[page].rank))
            .filter(|(url, _)| self::host(url) == Some(&*host))
            .collect();
        for (url, rank) in others {
            self.note_site(&url, rank, site.is_chosen);
        }
    }

    fn entry(&mut self, url: &str, title: &str, about: &str, rank: f32) -> Entry {
        let title = shortened(title, LONGEST_TITLE);
        let about = shortened(about, LONGEST_ABOUT);
        let start = self.texts.len();
        for text in [url, "\n", title, "\n", about] {
            self.texts.push_str(text);
        }
        self.large.resize(self.texts.len().div_ceil(64), 0);
        for (place, letter) in self.texts.bytes().enumerate().skip(start) {
            self.large[place / 64] |= u64::from(letter.is_ascii_uppercase()) << (place % 64);
        }
        self.texts[start..].make_ascii_lowercase();
        let is_plain = self.texts[start..].is_ascii() && !url.contains('%');
        let folded = (!is_plain).then(|| {
            let mut text = String::with_capacity(self.texts.len() - start);
            let url = percent_decode_str(without_prefix(url)).decode_utf8_lossy();
            fold(&url.replace('\n', " "), &mut text);
            let url = text.len();
            text.push('\n');
            fold(title, &mut text);
            let title = text.len() - url - 1;
            text.push('\n');
            fold(about, &mut text);
            Box::new(Folded {
                text: text.into(),
                url,
                title,
            })
        });
        Entry {
            start,
            url: url.len() as u16,
            title: title.len() as u16,
            about: about.len() as u16,
            prefix: (url.len() - without_prefix(url).len()) as u8,
            rank,
            folded,
        }
    }

    fn push(&mut self, url: &str, title: &str, about: &str, rank: f32) {
        if u16::try_from(url.len()).is_err() {
            return;
        }
        let entry = self.entry(url, title, about, rank);
        let page = self.entries.len();
        self.entries.push(entry);
        self.places.insert(hash(url), page as u32);
        if page / BLOCK == self.blocks.len() {
            self.blocks.push(Block {
                rows: vec![[0; WORDS]; ROWS].into_boxed_slice(),
                live: [0; WORDS],
            });
        }
        self.blocks[page / BLOCK].live[page % BLOCK / 64] |= 1 << (page % 64);
        self.note_letters(page);
    }

    fn note_letters(&mut self, page: usize) {
        let (text, url, title) = searched(&self.texts, &self.entries[page]);
        let rows = &mut self.blocks[page / BLOCK].rows;
        let (word, bit) = (page % BLOCK / 64, 1 << (page % 64));
        for group in text.as_bytes().windows(3) {
            rows[row_of_group(group)][word] |= bit;
        }
        let named = &text[..url + 1 + title];
        for (start, character) in named.char_indices() {
            if character.is_alphanumeric() && is_start(named, start) {
                let mut ends = named[start..].char_indices().map(|(end, _)| end).skip(1);
                let one = ends.next().unwrap_or(named.len() - start);
                let two = ends.next().unwrap_or(named.len() - start);
                for end in [one, two] {
                    rows[row_of_start(&named[start..start + end])][word] |= bit;
                }
            }
        }
    }

    fn kill(&mut self, page: usize) {
        self.blocks[page / BLOCK].live[page % BLOCK / 64] &= !(1 << (page % 64));
        self.entries[page].folded = None;
    }

    fn is_live(&self, page: usize) -> bool {
        self.blocks[page / BLOCK].live[page % BLOCK / 64] & (1 << (page % 64)) != 0
    }

    fn note_site(&mut self, url: &str, rank: f32, is_chosen: bool) {
        let Some(host) = host(url) else { return };
        let front = || -> Box<str> {
            let start = url.find("://").map_or(0, |scheme| scheme + 3);
            let end = url[start..]
                .find(['/', '?', '#'])
                .map_or(url.len(), |end| start + end);
            format!("{}/", &url[..end]).into()
        };
        if let Some(site) = self.sites.get_mut(host) {
            site.rank = add_ranks(site.rank, rank);
            site.is_chosen |= is_chosen;
            if rank > site.best {
                site.best = rank;
                if site.url.trim_end_matches('/') != &url[..url.len().min(site.url.len() - 1)] {
                    site.url = front();
                }
            }
        } else {
            let site = Site {
                rank,
                is_chosen,
                url: front(),
                best: rank,
            };
            self.sites.insert(host.into(), site);
        }
    }

    // Searching

    /// The pages that have all the words, best first. Without words, those that are used most.
    pub fn search(&self, query: &Query, count: usize) -> Vec<Hit> {
        let mut terms = Vec::new();
        let mut rows = Vec::new();
        for text in query.terms() {
            let is_short = text.chars().nth(2).is_none();
            if is_short {
                rows.push(row_of_start(text));
            } else {
                let groups = text.as_bytes().windows(3).take(MOST_ROWS);
                rows.extend(groups.map(row_of_group));
            }
            terms.push(Term {
                finder: Finder::new(text),
                length: text.len(),
                is_short,
            });
        }
        rows.sort_unstable();
        rows.dedup();
        let phrase = (terms.len() > 1).then(|| Finder::new(query.text()));

        let mut best = Best {
            hits: Vec::with_capacity(count + 1),
            count,
        };
        // What was used since the start comes first. It is not in order, but there is not much.
        let newer = self.candidates(&rows, self.sorted..self.entries.len());
        let mut matches = 0;
        for page in newer.chain(self.candidates(&rows, 0..self.sorted)) {
            let entry = &self.entries[page];
            if !best.takes(entry.rank + BEST_MATCH) {
                if page < self.sorted {
                    break;
                }
                continue;
            }
            if let Some(score) = self.weigh(entry, &terms, phrase.as_ref()) {
                best.add(Hit { page, score });
                matches += usize::from(page < self.sorted);
                if matches == MOST_MATCHES {
                    break;
                }
            }
        }
        best.hits
    }

    /// The pages in a range that have a bit in all the rows, in order.
    fn candidates<'a>(
        &'a self,
        rows: &'a [usize],
        range: std::ops::Range<usize>,
    ) -> impl Iterator<Item = usize> + 'a {
        let blocks = range.start / BLOCK..range.end.div_ceil(BLOCK);
        let all = range.clone();
        blocks
            .flat_map(move |block| {
                let Block { rows: bits, live } = &self.blocks[block];
                let mut found = *live;
                for row in rows {
                    for (found, bits) in found.iter_mut().zip(&bits[*row]) {
                        *found &= bits;
                    }
                }
                found
                    .into_iter()
                    .enumerate()
                    .filter(|(_, bits)| *bits != 0)
                    .flat_map(move |(word, bits)| {
                        let first = block * BLOCK + word * 64;
                        ones(bits).map(move |bit| first + bit)
                    })
            })
            .skip_while(move |page| *page < range.start)
            .take_while(move |page| all.contains(page))
    }

    /// How well a page fits, or None if it does not have all the words.
    fn weigh(&self, entry: &Entry, terms: &[Term], phrase: Option<&Finder>) -> Option<f32> {
        let (text, url, title) = searched(&self.texts, entry);
        let host = text[..url].find(['/', '?', '#']).unwrap_or(url);
        let mut sum = 0.0;
        for term in terms {
            sum += term.look(text, host, url, title)?;
        }
        let mut score = entry.rank + sum / terms.len().max(1) as f32;
        if phrase.is_some_and(|phrase| phrase.find(text.as_bytes()).is_some()) {
            score += PHRASE;
        }
        if host + 1 >= url {
            score += FRONT_PAGE;
        }
        Some(score)
    }

    /// Completes a host or the next part of an address. Only for sites that the user has gone to
    /// on purpose, or more than once lately.
    pub fn complete(&self, typed: &str, now: i64) -> Option<Completion> {
        let query = Query::new(typed);
        let start = query.text();
        if start.is_empty() || start.contains(char::is_whitespace) {
            return None;
        }
        let is_used = |site: &Site| site.is_chosen || site.rank >= rank(now, 1.5);
        if !start.contains('/') {
            let from = (Bound::Included(start), Bound::Unbounded);
            let (host, site) = self
                .sites
                .range::<str, _>(from)
                .take_while(|(host, _)| host.starts_with(start))
                .filter(|(host, site)| is_used(site) && !host.starts_with("xn--"))
                .max_by(|(_, a), (_, b)| a.rank.total_cmp(&b.rank))?;
            return Some(Completion {
                rest: host[start.len()..].to_owned(),
                url: site.url.to_string(),
                rank: site.rank,
            });
        }
        let host = start.split('/').next()?;
        if !self.sites.get(host).is_some_and(is_used) {
            return None;
        }
        let finder = Query {
            text: start.to_owned(),
        };
        // They all start with the same host, so the best match is the one that is used most.
        self.search(&finder, 20).into_iter().find_map(|hit| {
            let url = self.url(hit.page);
            let short = without_prefix(&url);
            if !short.get(..start.len())?.eq_ignore_ascii_case(start) {
                return None;
            }
            // Up to the next part.
            let rest = &short[start.len()..];
            let end = rest.find(['/', '?', '#']).map_or(rest.len(), |end| {
                end + usize::from(rest[end..].starts_with('/'))
            });
            let rest = &rest[..end];
            let url = &url[..url.len() - short.len() + start.len() + end];
            Some(Completion {
                rest: rest.to_owned(),
                url: url.to_owned(),
                rank: hit.score,
            })
        })
    }
}

impl Completion {
    pub fn better(self, other: Self) -> Self {
        if other.rank > self.rank { other } else { self }
    }
}

/// The best hits so far, best first.
struct Best {
    hits: Vec<Hit>,
    count: usize,
}

impl Best {
    fn takes(&self, score: f32) -> bool {
        self.hits.len() < self.count || self.hits.last().is_some_and(|last| score > last.score)
    }

    fn add(&mut self, hit: Hit) {
        if self.takes(hit.score) {
            let place = self.hits.partition_point(|other| other.score >= hit.score);
            self.hits.insert(place, hit);
            self.hits.truncate(self.count);
        }
    }
}

impl Term<'_> {
    /// How well the best place in the text fits that has the word.
    fn look(&self, text: &str, host: usize, url: usize, title: usize) -> Option<f32> {
        /// The first places are enough to tell.
        const MOST_PLACES: usize = 16;
        let bytes = text.as_bytes();
        let about = url + 1 + title;
        let mut best: Option<f32> = None;
        for place in self.finder.find_iter(bytes).take(MOST_PLACES) {
            let is_start = is_start(text, place);
            if self.is_short && (!is_start || place >= about) {
                continue;
            }
            let mut value = match (place, is_start) {
                (0, _) => 5.0,
                (_, true) if place < host => 4.0,
                (_, true) if place < url => 3.0,
                (_, true) if place < about => 4.0,
                (_, true) => 1.0,
                (_, false) if place < host => 1.5,
                (_, false) if place < url => 1.0,
                (_, false) if place < about => 1.5,
                (_, false) => 0.0,
            };
            let is_whole = bytes
                .get(place + self.length)
                .is_none_or(|next| next.is_ascii() && !next.is_ascii_alphanumeric());
            if is_start && is_whole {
                value += 0.5;
            }
            best = Some(best.map_or(value, |best| best.max(value)));
            if value == BEST_TERM {
                break;
            }
        }
        best
    }
}

/// A page's text in the form that is searched, with the lengths of its address and title.
fn searched<'a>(texts: &'a str, entry: &'a Entry) -> (&'a str, usize, usize) {
    if let Some(folded) = &entry.folded {
        return (&folded.text, folded.url, folded.title);
    }
    let (url, title) = (usize::from(entry.url), usize::from(entry.title));
    let end = entry.start + url + title + usize::from(entry.about) + 2;
    let prefix = usize::from(entry.prefix);
    (&texts[entry.start + prefix..end], url - prefix, title)
}

/// An address without the parts that nobody types.
pub fn without_prefix(url: &str) -> &str {
    let url = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    url.strip_prefix("www.").unwrap_or(url)
}

/// The host with its port and without `www.`. None for files.
pub fn host(url: &str) -> Option<&str> {
    if !url.starts_with("http") {
        return None;
    }
    without_prefix(url)
        .split(['/', '?', '#'])
        .next()
        .filter(|host| !host.is_empty())
}

pub fn hash(url: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    hasher.finish()
}

fn row_of_group(group: &[u8]) -> usize {
    let group = u32::from_le_bytes([group[0], group[1], group[2], 0]);
    (group.wrapping_mul(0x9e37_79b1) >> 22) as usize
}

fn row_of_start(start: &str) -> usize {
    let hash = start.bytes().fold(0x5bd1_e995_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    (hash.wrapping_mul(0x85eb_ca6b) >> 22) as usize
}

/// The positions of the bits that are set.
fn ones(mut bits: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let bit = (bits != 0).then_some(bits.trailing_zeros() as usize);
        bits &= bits.wrapping_sub(1);
        bit
    })
}

fn shortened(text: &str, length: usize) -> &str {
    &text[..text.floor_char_boundary(length)]
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 24 * 3600 * 1000;
    const NOW: i64 = 20_000 * DAY;

    fn page(url: &str, title: &str, about: &str, days_ago: i64, weight: f64) -> Page {
        Page {
            url: url.into(),
            title: title.into(),
            about: about.into(),
            rank: rank(NOW - days_ago * DAY, weight),
            is_chosen: weight >= 4.0,
        }
    }

    fn index() -> Index {
        Index::new(vec![
            page(
                "https://github.com/",
                "GitHub",
                "Where software is built",
                1,
                40.0,
            ),
            page(
                "https://github.com/servo/servo",
                "servo/servo: a web engine",
                "",
                2,
                6.0,
            ),
            page("https://github.com/servo/stylo", "servo/stylo", "", 9, 1.0),
            page(
                "https://www.cnn.com/",
                "Breaking News",
                "World news and video",
                1,
                9.0,
            ),
            page(
                "https://fr.wikipedia.org/wiki/Caf%C3%A9",
                "Café — Wikipédia",
                "",
                40,
                1.0,
            ),
            page("http://localhost:8000/a?b=c", "Test", "", 3, 1.0),
            page("https://ja.example/", "日本語の新聞", "", 5, 1.0),
        ])
    }

    fn found(index: &Index, typed: &str) -> Vec<String> {
        let hits = index.search(&Query::new(typed), 8);
        let short = |hit: &Hit| without_prefix(&index.url(hit.page)).to_owned();
        hits.iter().map(short).collect()
    }

    #[test]
    fn finding() {
        let index = index();
        let first = |typed| found(&index, typed).into_iter().next().unwrap_or_default();
        assert_eq!(first("git"), "github.com/");
        assert_eq!(first("GITHUB sty"), "github.com/servo/stylo");
        assert_eq!(first("engine servo"), "github.com/servo/servo");
        assert_eq!(first("break"), "cnn.com/");
        // Only in the description.
        assert_eq!(first("video"), "cnn.com/");
        assert_eq!(first("cafe"), "fr.wikipedia.org/wiki/Caf%C3%A9");
        assert_eq!(first("wiki/café"), "fr.wikipedia.org/wiki/Caf%C3%A9");
        assert_eq!(first("新"), "ja.example/");
        assert_eq!(first("本語の"), "ja.example/");
        assert_eq!(first("https://www.cnn.com/"), "cnn.com/");
        assert_eq!(first(""), "github.com/");
        // In the middle of a word, from three letters on.
        assert_eq!(first("thub"), "github.com/");
        assert_eq!(first("th"), "");
        assert_eq!(first("github cnn"), "");
        assert_eq!(first("nowhere"), "");
        let page = index.find("https://github.com/").unwrap();
        assert_eq!(index.title(page), "GitHub");
        assert_eq!(index.about(page), "Where software is built");
    }

    #[test]
    fn changing() {
        let mut index = index();
        let stylo = "https://github.com/servo/stylo";
        assert_eq!(found(&index, "servo")[0], "github.com/servo/servo");
        for _ in 0..12 {
            index.visit(&page(stylo, "", "", 0, 1.0));
        }
        assert_eq!(found(&index, "servo")[0], "github.com/servo/stylo");
        assert_eq!(found(&index, "servo").len(), 2);
        assert_eq!(index.len(), 7);
        index.describe(stylo, "The style system", "parallel");
        assert_eq!(found(&index, "parallel style"), ["github.com/servo/stylo"]);
        index.visit(&page("https://new.example/x", "Fresh", "", 0, 1.0));
        assert_eq!(found(&index, "fresh"), ["new.example/x"]);
        index.remove(stylo);
        assert_eq!(found(&index, "servo"), ["github.com/servo/servo"]);
        assert!(index.find(stylo).is_none());
    }

    #[test]
    fn completing() {
        let mut index = index();
        let complete = |index: &Index, typed: &str| {
            let completion = index.complete(typed, NOW);
            completion.map(|completion| (completion.rest, completion.url))
        };
        let pair = |rest: &str, url: &str| Some((rest.to_owned(), url.to_owned()));
        assert_eq!(
            complete(&index, "Gi"),
            pair("thub.com", "https://github.com/")
        );
        assert_eq!(
            complete(&index, "www.c"),
            pair("nn.com", "https://www.cnn.com/")
        );
        assert_eq!(
            complete(&index, "github.com/s"),
            pair("ervo/", "https://github.com/servo/")
        );
        assert_eq!(
            complete(&index, "github.com/servo/se"),
            pair("rvo", "https://github.com/servo/servo")
        );
        // Seen only once.
        assert_eq!(complete(&index, "loc"), None);
        assert_eq!(complete(&index, "git hub"), None);
        assert_eq!(complete(&index, ""), None);
        index.remove("https://www.cnn.com/");
        assert_eq!(complete(&index, "c"), None);
    }

    /// Compares with looking at every page.
    #[test]
    fn nothing_is_missed() {
        let pages = many(9000);
        let every = |typed: &str| {
            let query = Query::new(typed);
            let terms: Vec<_> = query.terms().map(str::to_owned).collect();
            let has = |page: &&Page| {
                let mut text = String::new();
                let url = without_prefix(&page.url);
                fold(&format!("{url}\n{}\n{}", page.title, page.about), &mut text);
                terms.iter().all(|term| text.contains(term))
            };
            pages.iter().filter(has).count()
        };
        let index = Index::new(many(9000));
        for typed in ["qua", "river stone", "example7", "ver sto", "quartz lamp"] {
            let found = index.search(&Query::new(typed), 20_000);
            assert_eq!(found.len(), every(typed).min(MOST_MATCHES), "{typed}");
            // Ending early must not change the best ones.
            assert_eq!(
                index.search(&Query::new(typed), 8)[..],
                found[..8.min(found.len())]
            );
        }
    }

    /// Made-up pages with about as much text as real ones.
    fn many(count: usize) -> Vec<Page> {
        const WORDS: [&str; 48] = [
            "river", "stone", "quartz", "lamp", "market", "weather", "engine", "garden", "music",
            "report", "street", "winter", "summer", "history", "science", "football", "recipe",
            "travel", "camera", "window", "browser", "memory", "network", "camping", "health",
            "school", "budget", "review", "video", "forest", "island", "planet", "coffee",
            "bicycle", "theater", "museum", "airport", "tickets", "library", "keyboard", "monitor",
            "battery", "charger", "kitchen", "paint", "ocean", "bridge", "castle",
        ];
        let mut state = 7_u64;
        let mut random = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        (0..count)
            .map(|number| {
                let mut words = |count: usize, between: &str| {
                    let word = (0..count).map(|_| WORDS[random(WORDS.len())]);
                    word.collect::<Vec<_>>().join(between)
                };
                let (path, title, about) = (words(4, "-"), words(7, " "), words(18, " "));
                Page {
                    url: format!(
                        "https://www.example{}.com/{path}/{number}",
                        random(count / 40 + 1)
                    ),
                    title: format!("{title} {}", random(100_000)),
                    about,
                    rank: rank(
                        NOW - random(90 * DAY as usize) as i64,
                        1.0 + random(8) as f64,
                    ),
                    is_chosen: random(20) == 0,
                }
            })
            .collect()
    }

    /// `cargo test --release speed -- --ignored --nocapture`
    #[test]
    #[ignore = "it only prints how long searching takes"]
    fn speed() {
        for count in [10_000, 100_000] {
            let pages = many(count);
            let started = std::time::Instant::now();
            let index = Index::new(pages);
            println!("{count} pages, made in {:?}", started.elapsed());
            let mut slowest = (0.0_f64, "");
            for typed in [
                "",
                "r",
                "ri",
                "riv",
                "river",
                "river stone",
                "quartz lamp memory",
                "example12",
                "example12.com/riv",
                "of",
                "zzz",
                "nothing at all",
                "ver",
                "1",
                "42",
                "427",
                "browser keyboard ocean castle",
                "ing",
            ] {
                let mut times: Vec<_> = (0..200)
                    .map(|_| {
                        let started = std::time::Instant::now();
                        std::hint::black_box(index.search(&Query::new(typed), 16));
                        std::hint::black_box(index.complete(typed, NOW));
                        started.elapsed().as_secs_f64() * 1e6
                    })
                    .collect();
                times.sort_by(f64::total_cmp);
                println!(
                    "{typed:32} {:8.1} µs, at most {:8.1}",
                    times[100], times[198]
                );
                if times[100] > slowest.0 {
                    slowest = (times[100], typed);
                }
            }
            println!("slowest: {slowest:?}");
        }
    }
}
