//! What to hide on pages: the selectors of the lists, found by what an element must have to match.
//!
//! Most of them, over 13,000, are for all sites. A page only gets those whose class, id, link,
//! attribute or element it has. The engine asks about each of these once, see
//! `engine/servo-embedder-traits/page_filter.rs`. So a page without ads gets none. Even a few that
//! match nothing would cost it time: selectors for attributes such as `class` and `style` keep
//! elements from sharing their style, and have it looked at again when a script changes them.

use std::sync::Arc;

use rustc_hash::FxHashSet;
use servo::page_filter::{self, AttributeTest, Feature, Names, Part};

use super::page_script::{PageScript, START};
use super::sorted::Table;
use crate::extensions::rules::{hash, hash_site};

/// A line such as `example.com,~www.example.com##.banner`.
#[derive(serde::Deserialize, serde::Serialize)]
pub struct HidingFilter<'a> {
    /// Separated by commas. None are all sites.
    pub sites: &'a str,
    pub selector: &'a str,
    pub is_exception: bool,
}

#[derive(Default)]
pub struct Hiding {
    /// All selectors, one after the other.
    text: Box<str>,
    /// By the hash of a site. The selectors to hide there, and those not to.
    sites: Table<Span>,
    exceptions: Table<Span>,
    /// Also by the hash of a site. See `page_script.rs`.
    scripts: Table<Span>,
    /// By [`class_key`] and [`id_key`].
    names: Table<Span>,
    /// By how a link's address or an id starts.
    links: Prefixes,
    ids: Prefixes,
    /// In the order of [`Names::attributes`] and [`Names::elements`].
    attributes: Box<[Span]>,
    elements: Box<[Span]>,
    /// For all pages, because nothing simple tells which need them.
    others: Box<[Span]>,
    /// All that a page can ask about.
    summary: Option<Arc<Names>>,
}

/// Where a selector is in the text.
#[derive(Clone, Copy)]
struct Span {
    start: u32,
    end: u32,
}

/// What an element must have for a selector to match it, or an element around it.
#[derive(Debug, PartialEq)]
enum Key {
    Class(String),
    Id(String),
    LinkPrefix(String),
    IdPrefix(String),
    Attribute(AttributeTest),
    /// In lower case, and no element of HTML.
    Element(String),
}

impl Hiding {
    pub fn new(filters: Vec<HidingFilter>) -> Self {
        // Exceptions for all sites.
        let never: FxHashSet<&str> = filters
            .iter()
            .filter(|filter| filter.is_exception && filter.sites.is_empty())
            .map(|filter| filter.selector)
            .collect();
        let mut text = String::new();
        let mut sites = Vec::new();
        let mut exceptions = Vec::new();
        let mut scripts = Vec::new();
        let mut names = Vec::new();
        let mut links = Vec::new();
        let mut ids = Vec::new();
        let (mut attributes, mut tests) = (Vec::new(), Vec::new());
        let (mut elements, mut element_names) = (Vec::new(), Vec::new());
        let mut others = Vec::new();
        let (mut classes, mut whole_ids) = (Vec::new(), Vec::new());
        for filter in filters {
            if never.contains(filter.selector) {
                continue;
            }
            let start = text.len() as u32;
            text.push_str(filter.selector);
            let span = Span {
                start,
                end: text.len() as u32,
            };
            let is_script = filter.selector.starts_with(START);
            let mut is_for_all = !is_script;
            for site in filter.sites.split(',').filter(|site| !site.is_empty()) {
                if let Some(site) = site.strip_prefix('~') {
                    exceptions.push((hash(site), span));
                    continue;
                }
                is_for_all = false;
                let list = if filter.is_exception {
                    &mut exceptions
                } else if is_script {
                    &mut scripts
                } else {
                    &mut sites
                };
                list.push((hash(site), span));
            }
            if !is_for_all || filter.is_exception {
                continue;
            }
            match key(filter.selector) {
                Some(Key::Class(name)) => {
                    names.push((class_key(&name), span));
                    classes.push(name);
                }
                Some(Key::Id(name)) => {
                    names.push((id_key(&name), span));
                    whole_ids.push(name);
                }
                Some(Key::LinkPrefix(prefix)) => links.push((prefix.into(), span)),
                Some(Key::IdPrefix(prefix)) => ids.push((prefix.into(), span)),
                Some(Key::Attribute(test)) => {
                    attributes.push(span);
                    tests.push(test);
                }
                Some(Key::Element(name)) => {
                    elements.push(span);
                    element_names.push(name.into());
                }
                None => others.push(span),
            }
        }
        fn starts(prefixes: &[(Box<str>, Span)]) -> impl Iterator<Item = &str> {
            prefixes.iter().map(|(prefix, _)| &**prefix)
        }
        let summary = Names::new(
            classes.iter().map(String::as_str),
            whole_ids.iter().map(String::as_str),
            starts(&links),
            starts(&ids),
            tests,
            element_names,
        );
        Self {
            summary: Some(Arc::new(summary)),
            text: text.into(),
            sites: Table::new(sites),
            exceptions: Table::new(exceptions),
            scripts: Table::new(scripts),
            names: Table::new(names),
            links: Prefixes::new(links),
            ids: Prefixes::new(ids),
            attributes: attributes.into(),
            elements: elements.into(),
            others: others.into(),
        }
    }

    fn selector(&self, span: Span) -> &str {
        &self.text[span.start as usize..span.end as usize]
    }

    /// What is hidden on one page. `is_generic` is about what is for all sites.
    fn page(&self, host: &str, is_generic: bool) -> (Vec<Span>, FxHashSet<Box<str>>, PageScript) {
        let hashes = hash_site(host);
        let find = |table: &Table<Span>| -> Vec<Span> {
            hashes
                .iter()
                .flat_map(|hash| table.get(*hash))
                .copied()
                .collect()
        };
        let exceptions: FxHashSet<Box<str>> = find(&self.exceptions)
            .into_iter()
            .map(|span| self.selector(span).into())
            .collect();
        let mut spans = find(&self.sites);
        if is_generic {
            spans.extend(&self.others);
        }
        spans.retain(|span| !exceptions.contains(self.selector(*span)));
        let scripts = find(&self.scripts);
        let scripts = scripts.iter().map(|span| self.selector(*span));
        let script = PageScript::new(scripts.filter(|filter| !exceptions.contains(*filter)));
        (spans, exceptions, script)
    }

    fn find(&self, feature: Feature, found: &mut impl FnMut(&str)) {
        let mut found = |span: &Span| found(self.selector(*span));
        match feature {
            Feature::Class(name) => self.names.get(class_key(name)).for_each(found),
            Feature::Id(name) => {
                self.names.get(id_key(name)).for_each(&mut found);
                self.ids.find(name, &mut found);
            }
            Feature::Link(address) => self.links.find(address, &mut found),
            Feature::Attribute(place) => self.attributes.get(place).into_iter().for_each(found),
            Feature::Element(place) => self.elements.get(place).into_iter().for_each(found),
        }
    }
}

/// For one page. Keeps the lists as they were when the page was opened.
pub struct PageHiding {
    filters: Arc<super::filters::Filters>,
    selectors: Vec<Span>,
    exceptions: FxHashSet<Box<str>>,
    script: PageScript,
    is_generic: bool,
}

impl PageHiding {
    pub fn new(filters: Arc<super::filters::Filters>, host: &str, is_generic: bool) -> Self {
        let (selectors, exceptions, script) = filters.hiding.page(host, is_generic);
        Self {
            filters,
            selectors,
            exceptions,
            script,
            is_generic,
        }
    }
}

impl page_filter::Hiding for PageHiding {
    fn selectors(&self, add: &mut dyn FnMut(&str)) {
        let hiding = &self.filters.hiding;
        for span in &self.selectors {
            add(hiding.selector(*span));
        }
    }

    fn script(&self) -> Option<&str> {
        self.script.source.as_deref()
    }

    fn blocks_some_scripts(&self) -> bool {
        self.script.blocks_some()
    }

    fn blocks_script(&self, text: &str) -> bool {
        self.script.blocks(text)
    }

    fn selectors_for(&self, feature: Feature, add: &mut dyn FnMut(&str)) {
        if self.is_generic {
            self.filters.hiding.find(feature, &mut |selector| {
                if !self.exceptions.contains(selector) {
                    add(selector);
                }
            });
        }
    }

    fn names(&self) -> Option<Arc<Names>> {
        self.filters
            .hiding
            .summary
            .clone()
            .filter(|_| self.is_generic)
    }
}

fn class_key(name: &str) -> u64 {
    hash(name)
}

fn id_key(name: &str) -> u64 {
    hash(name).rotate_left(29) ^ 0x9e37_79b9_7f4a_7c15
}

/// Texts to look for at the start of others.
#[derive(Default)]
struct Prefixes(Box<[(Box<str>, Span)]>);

impl Prefixes {
    fn new(mut prefixes: Vec<(Box<str>, Span)>) -> Self {
        prefixes.sort_by(|(one, _), (other, _)| one.cmp(other));
        Self(prefixes.into())
    }

    /// Calls `found` for all that `text` starts with.
    fn find(&self, text: &str, found: &mut impl FnMut(&Span)) {
        // They come before the text in the order. The closest entry before it that is no such
        // start shows how much shorter the next one has to be.
        let mut text = text.as_bytes();
        let mut end = self.0.len();
        loop {
            end = self.0[..end].partition_point(|(prefix, _)| prefix.as_bytes() <= text);
            let Some((prefix, span)) = end.checked_sub(1).map(|last| &self.0[last]) else {
                return;
            };
            let prefix = prefix.as_bytes();
            let same = prefix.iter().zip(text).take_while(|(a, b)| a == b).count();
            if same == prefix.len() {
                found(span);
                end -= 1;
            } else if same == 0 {
                return;
            }
            text = &text[..same];
        }
    }
}

/// Looks for something that an element or one around it must have. The contents of `:not()` and
/// the like do not count.
fn key(selector: &str) -> Option<Key> {
    let mut best = None;
    let mut depth = 0;
    // What the element is called whose part of the selector is being read.
    let mut element: Option<String> = None;
    let mut rest = selector.chars();
    loop {
        let start = rest.clone();
        let Some(character) = rest.next() else {
            return best;
        };
        let new = match character {
            '(' => {
                depth += 1;
                None
            }
            ')' => {
                depth -= 1;
                None
            }
            '\\' => {
                rest.next();
                None
            }
            '[' => {
                let attribute = attribute(&mut rest)?;
                (depth == 0)
                    .then(|| prefix(attribute).or_else(|| test(attribute, element.as_deref())))
                    .flatten()
            }
            // Either side of a comma can match alone.
            ',' if depth == 0 => return None,
            '.' | '#' if depth == 0 => {
                let name = name(&mut rest)?;
                Some(if character == '.' {
                    Key::Class(name)
                } else {
                    Key::Id(name)
                })
            }
            ':' if depth == 0 => {
                rest = rest.as_str().trim_start_matches(':').chars();
                name(&mut rest)?;
                None
            }
            ' ' | '>' | '+' | '~' if depth == 0 => {
                element = None;
                None
            }
            // Has a namespace.
            '|' if depth == 0 => return None,
            _ if depth == 0 && (character.is_alphabetic() || matches!(character, '-' | '_')) => {
                rest = start;
                let name = name(&mut rest)?.to_lowercase();
                element = Some(name.clone());
                is_unknown(&name).then_some(Key::Element(name))
            }
            _ => None,
        };
        // The last one of the best, which is closest to the element itself.
        if let Some(new) = new
            && best.as_ref().is_none_or(|best| rank(&new) >= rank(best))
        {
            best = Some(new);
        }
    }
}

/// How well something tells ads from all else, and how little it takes to look for it.
fn rank(key: &Key) -> u8 {
    match key {
        // Many pages have a `center`, but few an `ad`, for `.ad.center`.
        Key::Class(name) | Key::Id(name) if is_about_ads(name) => 6,
        Key::Id(_) => 5,
        Key::Class(_) => 4,
        Key::LinkPrefix(_) | Key::IdPrefix(_) => 3,
        // Pages change styles a lot, and the text of one has to be made first.
        Key::Attribute(test) if &*test.name == "style" => 0,
        Key::Attribute(test) if test.part == Part::Any => 1,
        Key::Attribute(_) | Key::Element(_) => 2,
    }
}

fn is_about_ads(name: &str) -> bool {
    name.split(['-', '_']).any(|word| {
        word.get(..2)
            .is_some_and(|start| start.eq_ignore_ascii_case("ad"))
    })
}

/// Whether HTML certainly has no element with this name. It has none with more letters than these.
fn is_unknown(name: &str) -> bool {
    name.contains('-') || (name.len() >= 10 && !matches!(name, "blockquote" | "figcaption"))
}

/// Goes to the end of `[name="value"]`, and returns what is inside.
fn attribute<'a>(rest: &mut std::str::Chars<'a>) -> Option<&'a str> {
    let text = rest.as_str();
    let mut quote = None;
    while let Some(character) = rest.next() {
        match (character, quote) {
            ('\\', _) => _ = rest.next(),
            ('"' | '\'', None) => quote = Some(character),
            (_, Some(open)) if character == open => quote = None,
            (']', None) => return Some(&text[..text.len() - rest.as_str().len() - 1]),
            _ => {}
        }
    }
    None
}

fn prefix(attribute: &str) -> Option<Key> {
    let (name, value) = attribute.split_once('=')?;
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    // Something after the quote says that upper and lower case are the same.
    let value = value[1..].strip_suffix(quote)?;
    if value.is_empty() || value.contains(['\\', quote]) {
        return None;
    }
    match name.strip_suffix('^').unwrap_or(name) {
        "href" => Some(Key::LinkPrefix(value.into())),
        "id" => Some(Key::IdPrefix(value.into())),
        _ => None,
    }
}

/// What to look for because of `name^="value"` and the like. Where this cannot be told exactly, the
/// test is right for more than the selector.
fn test(attribute: &str, element: Option<&str>) -> Option<Key> {
    let (name, value) = match attribute.split_once('=') {
        Some((name, value)) => (name, Some(value.trim())),
        None => (attribute, None),
    };
    let mut name = name.trim();
    let mut part = Part::Any;
    if value.is_some() {
        part = Part::Whole;
        for (sign, meaning) in [
            ('^', Part::Start),
            ('|', Part::Start),
            ('$', Part::End),
            ('*', Part::Somewhere),
            ('~', Part::Somewhere),
        ] {
            if let Some(before) = name.strip_suffix(sign) {
                (name, part) = (before.trim(), meaning);
                break;
            }
        }
    }
    let is_plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_');
    if name.is_empty() || !name.chars().all(is_plain) {
        return None;
    }
    let value = value.unwrap_or_default();
    // Something after the quote says whether upper and lower case are the same.
    let value = match value.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        Some(quote) => value[1..].split(quote).next(),
        None => value.split_whitespace().next(),
    }
    .unwrap_or_default();
    // Escapes are not read.
    let (part, value) = if value.contains('\\') {
        (Part::Any, "")
    } else {
        (part, value)
    };
    Some(Key::Attribute(AttributeTest {
        element: element.map(Into::into),
        name: name.into(),
        part,
        value: value.into(),
    }))
}

/// Reads a name with its escapes, and stops before what follows.
fn name(rest: &mut std::str::Chars) -> Option<String> {
    let mut name = String::new();
    while let Some(character) = rest.clone().next() {
        match character {
            '\\' => {
                rest.next();
                let escaped = rest.next()?;
                // An escape by number.
                if escaped.is_ascii_hexdigit() {
                    return None;
                }
                name.push(escaped);
            }
            _ if character.is_alphanumeric()
                || matches!(character, '-' | '_')
                || !character.is_ascii() =>
            {
                name.push(character);
                rest.next();
            }
            _ => break,
        }
    }
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ad_block::filters::Filters;

    #[test]
    fn keys() {
        let class = |name: &str| Some(Key::Class(name.into()));
        let id = |name: &str| Some(Key::Id(name.into()));
        assert_eq!(key(".ad"), class("ad"));
        assert_eq!(key("#ad-top"), id("ad-top"));
        assert_eq!(key("div.a > .b.c:not(.d)"), class("c"));
        assert_eq!(key("#a.b"), id("a"));
        assert_eq!(key(".top-ads.center"), class("top-ads"));
        assert_eq!(key(".Ad > .item"), class("Ad"));
        assert_eq!(key(".header.é"), class("é"));
        assert_eq!(key(r".md\:ad\[5\] > div"), class("md:ad[5]"));
        assert_eq!(key(".a, .b"), None);
        assert_eq!(key(":is(.a, .b)"), None);
        assert_eq!(key("div"), None);
        assert_eq!(key("blockquote"), None);
        assert_eq!(key("svg|a.b"), None);
        let element = |name: &str| Some(Key::Element(name.into()));
        assert_eq!(key("AMP-ad"), element("amp-ad"));
        assert_eq!(key("ad-box > p:first-child"), element("ad-box"));
        assert_eq!(key("topadblock"), element("topadblock"));
        assert_eq!(key("p:not(ad-box)"), None);
        assert_eq!(key("div.x > ad-box"), class("x"));
        let attribute = |element: Option<&str>, name: &str, part, value: &str| {
            Some(Key::Attribute(AttributeTest {
                element: element.map(Into::into),
                name: name.into(),
                part,
                value: value.into(),
            }))
        };
        for (selector, name, part, value) in [
            (r#"[title="a.b#c"]"#, "title", Part::Whole, "a.b#c"),
            ("[data-ad]", "data-ad", Part::Any, ""),
            ("[data-ad=x]", "data-ad", Part::Whole, "x"),
            (r#"[class^="ad-" i]"#, "class", Part::Start, "ad-"),
            (r#"[lang|="ad"]"#, "lang", Part::Start, "ad"),
            (r#"[class$='-ad']"#, "class", Part::End, "-ad"),
            (r#"[id*="ad"]"#, "id", Part::Somewhere, "ad"),
            (r#"[rel~="ad"]"#, "rel", Part::Somewhere, "ad"),
            (r#"[data-ad="\61 d"]"#, "data-ad", Part::Any, ""),
            (r#"[style="a"][rel="b"]"#, "rel", Part::Whole, "b"),
            (r#"[rel="b"][data-ad]"#, "rel", Part::Whole, "b"),
        ] {
            assert_eq!(key(selector), attribute(None, name, part, value));
        }
        assert_eq!(
            key(r#"b > A:hover[style="x"]:not([title="c"]) i"#),
            attribute(Some("a"), "style", Part::Whole, "x")
        );
        assert_eq!(
            key(r#"[href^="https://a.b/"] > img"#),
            Some(Key::LinkPrefix("https://a.b/".into()))
        );
        assert_eq!(
            key(r#"div[id^="gpt-"][style]"#),
            Some(Key::IdPrefix("gpt-".into()))
        );
        assert_eq!(key(r#"a[href^="http"].x"#), class("x"));
        assert_eq!(
            key(r#"a[href*="http"]"#),
            attribute(Some("a"), "href", Part::Somewhere, "http")
        );
        assert_eq!(
            key(r#"a[href^="http" i]"#),
            attribute(Some("a"), "href", Part::Start, "http")
        );
    }

    #[test]
    fn prefixes() {
        let texts = [
            "ab",
            "abc",
            "abcd",
            "abd",
            "b",
            "https://a.com/",
            "https://b.com/x",
        ];
        let span = |end| Span { start: 0, end };
        let set = Prefixes::new(
            texts
                .iter()
                .zip(0..)
                .map(|(text, n)| ((*text).into(), span(n)))
                .collect(),
        );
        let find = |text: &str| {
            let mut found = Vec::new();
            set.find(text, &mut |span| found.push(texts[span.end as usize]));
            found.sort_unstable();
            found
        };
        assert_eq!(find("abcz"), ["ab", "abc"]);
        assert_eq!(find("abcd"), ["ab", "abc", "abcd"]);
        assert_eq!(find("https://a.com/z"), ["https://a.com/"]);
        assert_eq!(find("https://b.com/"), [""; 0]);
        assert_eq!(find("a"), [""; 0]);
        assert_eq!(find(""), [""; 0]);
        assert_eq!(find("zz"), [""; 0]);
    }

    fn hidden(list: &str, host: &str, is_generic: bool, features: &[Feature]) -> Vec<String> {
        use page_filter::Hiding;
        let page = PageHiding::new(Arc::new(Filters::read(&[list])), host, is_generic);
        let mut found = Vec::new();
        page.selectors(&mut |selector| found.push(selector.to_owned()));
        for feature in features {
            let before = found.len();
            page.selectors_for(*feature, &mut |selector| found.push(selector.to_owned()));
            let may_have = page.names().is_some_and(|names| names.may_have(*feature));
            assert!(may_have || found.len() == before, "{feature:?}");
        }
        found
    }

    #[test]
    fn pages() {
        let list = "##.ad\n##.ad.top\n###x\n##ad-slot\n##[ad]\nsite.com##.own\nsite.*,~a.site.com##.own2\n\
                    b.site.com#@#.ad\n~c.org##.not-c\n#@##never\n###never";
        let all = [
            Feature::Class("ad"),
            Feature::Class("top"),
            Feature::Id("x"),
            Feature::Element(0),
            Feature::Attribute(0),
        ];
        assert_eq!(
            hidden(list, "z.net", true, &all),
            [".ad", ".ad.top", "#x", "ad-slot", "[ad]"]
        );
        assert_eq!(hidden(list, "z.net", false, &all), [""; 0]);
        assert_eq!(hidden(list, "www.site.com", false, &all), [".own", ".own2"]);
        assert_eq!(hidden(list, "www.site.co.uk", false, &all), [".own2"]);
        assert_eq!(hidden(list, "a.site.com", false, &all), [".own"]);
        assert_eq!(
            hidden(list, "b.site.com", true, &all),
            [".own", ".own2", ".ad.top", "#x", "ad-slot", "[ad]"]
        );
        let not_c = [Feature::Class("not-c"), Feature::Id("never")];
        assert_eq!(hidden(list, "c.org", true, &not_c), [""; 0]);
        assert_eq!(hidden(list, "d.org", true, &not_c), [".not-c"]);
    }

    #[test]
    fn scripts() {
        use page_filter::Hiding;
        let list = "a.com,b.com##+js(set, x, 1)\nb.a.com#@#+js(set, x, 1)\n##+js(set, y, 1)\n\
                    c.com##+js(rmnt, script, abc)";
        let filters = Arc::new(Filters::read(&[list]));
        let page = |host| PageHiding::new(filters.clone(), host, true);
        assert!(
            page("www.a.com")
                .script()
                .is_some_and(|script| script.contains(r#"["set","x","1"]"#))
        );
        for host in ["b.a.com", "z.com", "c.com"] {
            assert_eq!(page(host).script(), None, "{host}");
        }
        assert!(page("c.com").blocks_script("--abc--"));
        assert!(!page("a.com").blocks_script("--abc--"));
    }
}
