//! What to hide on pages: the selectors of the lists, found by what an element must have to match.
//!
//! Most of them, over 13,000, are for all sites. A page only gets those whose class, id or link it
//! has. The engine asks about each of these once, see `engine/servo-embedder-traits/page_filter.rs`.

use std::sync::Arc;

use rustc_hash::FxHashSet;
use servo::page_filter::{self, Feature, Names};

use super::page_script::{PageScript, START};
use super::sorted::Table;
use crate::extensions::rules::{hash, hash_site};

/// A line such as `example.com,~www.example.com##.banner`.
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
    /// For all pages, because nothing simple tells which need them.
    others: Box<[Span]>,
    /// What is in `names`, `links` and `ids`, for pages in other processes.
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
    let mut rest = selector.chars();
    while let Some(character) = rest.next() {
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
                prefix(attribute).filter(|_| depth == 0)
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
            _ => None,
        };
        // The last one, which is closest to the element itself. Whole names are better than starts.
        let is_name = |key: &Key| matches!(key, Key::Class(_) | Key::Id(_));
        if let Some(new) = new
            && (is_name(&new) || !best.as_ref().is_some_and(is_name))
        {
            best = Some(new);
        }
    }
    best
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
        assert_eq!(key("div.a > #b.c:not(.d)"), class("c"));
        assert_eq!(key(r".md\:ad\[5\] > div"), class("md:ad[5]"));
        assert_eq!(key(".a, .b"), None);
        assert_eq!(key(":is(.a, .b)"), None);
        assert_eq!(key("amp-ad"), None);
        assert_eq!(key(r#"[title="a.b#c"]"#), None);
        assert_eq!(
            key(r#"[href^="https://a.b/"] > img"#),
            Some(Key::LinkPrefix("https://a.b/".into()))
        );
        assert_eq!(
            key(r#"div[id^="gpt-"][style]"#),
            Some(Key::IdPrefix("gpt-".into()))
        );
        assert_eq!(key(r#"a[href^="http"].x"#), class("x"));
        assert_eq!(key(r#"a[href*="http"]"#), None);
        assert_eq!(key(r#"a[href^="http" i]"#), None);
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
        let list = "##.ad\n##.ad.top\n###x\n##ad-slot\nsite.com##.own\nsite.*,~a.site.com##.own2\n\
                    b.site.com#@#.ad\n~c.org##.not-c\n#@##never\n###never";
        let all = [
            Feature::Class("ad"),
            Feature::Class("top"),
            Feature::Id("x"),
        ];
        assert_eq!(
            hidden(list, "z.net", true, &all),
            ["ad-slot", ".ad", ".ad.top", "#x"]
        );
        assert_eq!(hidden(list, "z.net", false, &all), [""; 0]);
        assert_eq!(hidden(list, "www.site.com", false, &all), [".own", ".own2"]);
        assert_eq!(hidden(list, "www.site.co.uk", false, &all), [".own2"]);
        assert_eq!(hidden(list, "a.site.com", false, &all), [".own"]);
        assert_eq!(
            hidden(list, "b.site.com", true, &all),
            [".own", ".own2", "ad-slot", ".ad.top", "#x"]
        );
        let not_c = [Feature::Class("not-c"), Feature::Id("never")];
        assert_eq!(hidden(list, "c.org", true, &not_c), ["ad-slot"]);
        assert_eq!(hidden(list, "d.org", true, &not_c), ["ad-slot", ".not-c"]);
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
