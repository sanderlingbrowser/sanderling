//! Reads filter lists in the form of Adblock Plus, such as EasyList.
//! <https://help.adblockplus.org/hc/en-us/articles/360062733293-How-to-write-filters>

use std::collections::HashSet;
use std::thread;

use serde::{Deserialize, Serialize};

use super::hiding::{Hiding, HidingFilter};
use super::page_script::START;
use super::sorted::Hashes;
use crate::extensions::rules::{Facts, Filter, RuleSet, hash};

/// Comes with every version of the program.
const OWN: &str = include_str!("own.txt");

/// Into how many parts a list is split, to read them at the same time.
const PARTS: usize = 3;

/// Sanderling: magic and format version for compiled binary filter list caches.
/// Distinguishes `#[cfg(test)]` builds because `rules::Rule` carries an extra `id` field under test.
const CACHE_MAGIC: [u8; 8] = *b"SNDFILT1";
const CACHE_FORMAT: u32 = if cfg!(test) { 0x8000_0001 } else { 1 };

/// Sanderling: pre-parsed domain hashes and hiding filters captured alongside compiled `RuleSet`s
/// so `Filters::to_cache_bytes` can write a binary cache after publishing filters to readers.
pub(super) struct CacheData {
    domains: Vec<u64>,
    third_party_domains: Vec<u64>,
    window_domains: Vec<u64>,
    hiding_text: String,
    hiding_entries: Vec<(u32, u32, u32, u32, bool)>,
}

#[derive(Deserialize, Serialize)]
struct CacheHeader {
    magic: [u8; 8],
    format: u32,
    own_hash: u64,
    fingerprint: Vec<u8>,
}

#[derive(Deserialize, Serialize)]
struct CacheBody {
    domains: Vec<u64>,
    third_party_domains: Vec<u64>,
    window_domains: Vec<u64>,
    block: Vec<u8>,
    block_always: Vec<u8>,
    answer: Vec<u8>,
    allow: Vec<u8>,
    block_windows: Vec<u8>,
    block_windows_always: Vec<u8>,
    allow_windows: Vec<u8>,
    allowed_pages: Vec<u8>,
    no_hiding: Vec<u8>,
    no_generic_hiding: Vec<u8>,
    hiding_text: String,
    hiding_entries: Vec<(u32, u32, u32, u32, bool)>,
}

fn pack_hiding(filters: &[HidingFilter<'_>]) -> Option<(String, Vec<(u32, u32, u32, u32, bool)>)> {
    let total_bytes: usize = filters.iter().map(|f| f.sites.len() + f.selector.len()).sum();
    u32::try_from(total_bytes).ok()?;
    let mut text = String::with_capacity(total_bytes);
    let mut entries = Vec::with_capacity(filters.len());
    for filter in filters {
        let sites_start = text.len() as u32;
        text.push_str(filter.sites);
        let sites_end = text.len() as u32;
        let sel_start = text.len() as u32;
        text.push_str(filter.selector);
        let sel_end = text.len() as u32;
        entries.push((sites_start, sites_end, sel_start, sel_end, filter.is_exception));
    }
    Some((text, entries))
}

/// Everything from the lists, ready to be asked.
#[derive(Default)]
pub struct Filters {
    /// Whole domains, by their hashes. Most filters are of this kind.
    domains: Hashes,
    /// The same for requests from other sites only.
    third_party_domains: Hashes,
    block: RuleSet,
    /// These win over `allow`.
    block_always: RuleSet,
    /// These are answered with something empty, because the site fails without an answer.
    answer: RuleSet,
    allow: RuleSet,
    /// Whole domains that windows must not go to.
    window_domains: Hashes,
    /// The same for `block`, `block_always` and `allow`, only for windows that a page opens.
    block_windows: RuleSet,
    block_windows_always: RuleSet,
    allow_windows: RuleSet,
    /// Pages on which nothing is blocked or hidden.
    allowed_pages: RuleSet,
    /// Pages on which nothing is hidden.
    no_hiding: RuleSet,
    /// Pages on which only what is meant for them is hidden.
    no_generic_hiding: RuleSet,
    pub hiding: Hiding,
}

/// What to do with a request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Answer {
    Pass,
    Block,
    /// Something empty, but valid.
    Empty,
}

impl Filters {
    pub fn read(lists: &[&str]) -> Self {
        Self::read_inner(lists, false).0
    }

    /// Sanderling: parses filter lists and also returns the pre-parsed domain/hiding data needed
    /// to persist a compiled binary cache without re-reading raw lists on subsequent startups.
    pub(super) fn read_for_cache(lists: &[&str]) -> (Self, Option<CacheData>) {
        Self::read_inner(lists, true)
    }

    fn read_inner(lists: &[&str], capture_cache: bool) -> (Self, Option<CacheData>) {
        // The first page waits for this, so all processors help.
        let parts: Vec<&str> = lists
            .iter()
            .flat_map(|list| split(list, PARTS))
            .chain([OWN])
            .collect();
        let mut lines = Lines::default();
        thread::scope(|scope| {
            let threads: Vec<_> = parts
                .into_iter()
                .map(|part| scope.spawn(|| Lines::read(part)))
                .collect();
            for thread in threads {
                lines.append(thread.join().expect("a filter list could not be read"));
            }
        });
        // They are written as the filter that they take back.
        let removed: HashSet<&str> = lines.removed.iter().copied().collect();
        let rules = |filters: Vec<(&str, Filter<'_>)>| {
            let filters = filters.into_iter();
            RuleSet::from_filters(
                filters
                    .filter(|(line, _)| !removed.contains(line))
                    .map(|(_, filter)| filter),
            )
        };
        let mut domains_vec = lines.domains;
        let mut third_party_vec = lines.third_party_domains;
        let mut window_domains = lines.window_domains;
        for domain in lines.removed.iter().filter_map(|line| window_domain(line)) {
            let removed = hash(domain);
            window_domains.retain(|domain| *domain != removed);
        }
        let (cache_domains, cache_third_party, cache_windows) = if capture_cache {
            domains_vec.sort_unstable();
            domains_vec.dedup();
            third_party_vec.sort_unstable();
            third_party_vec.dedup();
            window_domains.sort_unstable();
            window_domains.dedup();
            (
                Some(domains_vec.clone()),
                Some(third_party_vec.clone()),
                Some(window_domains.clone()),
            )
        } else {
            (None, None, None)
        };
        let packed_hiding = capture_cache.then(|| pack_hiding(&lines.hiding)).flatten();
        let hiding = lines.hiding;
        let block = lines.block;
        let (hiding, block, domains) = thread::scope(|scope| {
            let hiding = scope.spawn(|| Hiding::new(hiding));
            let block = scope.spawn(|| rules(block));
            let domains = Hashes::new(domains_vec);
            let failed = "a filter list could not be read";
            (
                hiding.join().expect(failed),
                block.join().expect(failed),
                domains,
            )
        });
        let filters = Self {
            domains,
            third_party_domains: Hashes::new(third_party_vec),
            block,
            block_always: rules(lines.block_always),
            answer: rules(lines.answer),
            allow: rules(lines.allow),
            window_domains: Hashes::new(window_domains),
            block_windows: rules(lines.block_windows),
            block_windows_always: rules(lines.block_windows_always),
            allow_windows: rules(lines.allow_windows),
            allowed_pages: rules(lines.allowed_pages),
            no_hiding: rules(lines.no_hiding),
            no_generic_hiding: rules(lines.no_generic_hiding),
            hiding,
        };
        let cache_data = match (
            cache_domains,
            cache_third_party,
            cache_windows,
            packed_hiding,
        ) {
            (
                Some(domains),
                Some(third_party_domains),
                Some(window_domains),
                Some((hiding_text, hiding_entries)),
            ) => Some(CacheData {
                domains,
                third_party_domains,
                window_domains,
                hiding_text,
                hiding_entries,
            }),
            _ => None,
        };
        (filters, cache_data)
    }

    /// Sanderling: serializes compiled `RuleSet`s and pre-parsed domain/hiding tables into a
    /// binary cache blob keyed by `fingerprint` and the baked-in `OWN` list hash.
    pub(super) fn to_cache_bytes(&self, data: CacheData, fingerprint: Vec<u8>) -> Option<Vec<u8>> {
        let header = CacheHeader {
            magic: CACHE_MAGIC,
            format: CACHE_FORMAT,
            own_hash: hash(OWN),
            fingerprint,
        };
        let body = CacheBody {
            domains: data.domains,
            third_party_domains: data.third_party_domains,
            window_domains: data.window_domains,
            block: self.block.to_bytes()?,
            block_always: self.block_always.to_bytes()?,
            answer: self.answer.to_bytes()?,
            allow: self.allow.to_bytes()?,
            block_windows: self.block_windows.to_bytes()?,
            block_windows_always: self.block_windows_always.to_bytes()?,
            allow_windows: self.allow_windows.to_bytes()?,
            allowed_pages: self.allowed_pages.to_bytes()?,
            no_hiding: self.no_hiding.to_bytes()?,
            no_generic_hiding: self.no_generic_hiding.to_bytes()?,
            hiding_text: data.hiding_text,
            hiding_entries: data.hiding_entries,
        };
        let mut out = postcard::to_allocvec(&header).ok()?;
        let body_bytes = postcard::to_allocvec(&body).ok()?;
        out.extend_from_slice(&body_bytes);
        Some(out)
    }

    /// Sanderling: loads compiled filters from a cached binary blob if its header, format, `OWN`
    /// hash, and source list fingerprint all match. Rebuilds `RuleSet`s, `Hashes`, and `Hiding`
    /// in parallel while validating every span and table.
    pub(super) fn from_cache_bytes(bytes: &[u8], expected_fingerprint: &[u8]) -> Option<Self> {
        let (header, rest) = postcard::take_from_bytes::<CacheHeader>(bytes).ok()?;
        if header.magic != CACHE_MAGIC
            || header.format != CACHE_FORMAT
            || header.own_hash != hash(OWN)
            || header.fingerprint.as_slice() != expected_fingerprint
        {
            return None;
        }
        let CacheBody {
            domains,
            third_party_domains,
            window_domains,
            block,
            block_always,
            answer,
            allow,
            block_windows,
            block_windows_always,
            allow_windows,
            allowed_pages,
            no_hiding,
            no_generic_hiding,
            hiding_text,
            hiding_entries,
        } = postcard::from_bytes(rest).ok()?;

        let text = hiding_text.as_str();
        let mut hiding_filters = Vec::with_capacity(hiding_entries.len());
        for (sites_start, sites_end, sel_start, sel_end, is_exception) in hiding_entries {
            let sites = text.get(sites_start as usize..sites_end as usize)?;
            let selector = text.get(sel_start as usize..sel_end as usize)?;
            hiding_filters.push(HidingFilter {
                sites,
                selector,
                is_exception,
            });
        }

        let (hiding, block, domains, rest_rules) = thread::scope(|scope| {
            let hiding = scope.spawn(|| Hiding::new(hiding_filters));
            let block = scope.spawn(|| RuleSet::from_bytes(&block));
            let domains = Hashes::new(domains);
            let rest_rules = (|| -> Option<_> {
                Some((
                    Hashes::new(third_party_domains),
                    RuleSet::from_bytes(&block_always)?,
                    RuleSet::from_bytes(&answer)?,
                    RuleSet::from_bytes(&allow)?,
                    Hashes::new(window_domains),
                    RuleSet::from_bytes(&block_windows)?,
                    RuleSet::from_bytes(&block_windows_always)?,
                    RuleSet::from_bytes(&allow_windows)?,
                    RuleSet::from_bytes(&allowed_pages)?,
                    RuleSet::from_bytes(&no_hiding)?,
                    RuleSet::from_bytes(&no_generic_hiding)?,
                ))
            })();
            (
                hiding.join().ok(),
                block.join().ok().flatten(),
                domains,
                rest_rules,
            )
        });
        let (hiding, block) = (hiding?, block?);
        let (
            third_party_domains,
            block_always,
            answer,
            allow,
            window_domains,
            block_windows,
            block_windows_always,
            allow_windows,
            allowed_pages,
            no_hiding,
            no_generic_hiding,
        ) = rest_rules?;

        Some(Self {
            domains,
            third_party_domains,
            block,
            block_always,
            answer,
            allow,
            window_domains,
            block_windows,
            block_windows_always,
            allow_windows,
            allowed_pages,
            no_hiding,
            no_generic_hiding,
            hiding,
        })
    }

    #[cfg(test)]
    pub fn describe(&self) -> String {
        [
            &self.block,
            &self.block_always,
            &self.answer,
            &self.allow,
            &self.block_windows,
            &self.allow_windows,
        ]
        .map(|rules| {
            format!(
                "{} rules, {} for each request",
                rules.len(),
                rules.unindexed()
            )
        })
        .join("; ")
    }

    /// Not for pages that the user opens, which are never blocked.
    pub fn check(&self, facts: &Facts) -> Answer {
        if self.block_always.has_match(facts) {
            return Answer::Block;
        }
        let is_in = |domains: &Hashes| facts.domains.iter().any(|domain| domains.contains(*domain));
        let answer = if is_in(&self.domains)
            || (facts.is_third_party && is_in(&self.third_party_domains))
            || self.block.has_match(facts)
        {
            Answer::Block
        } else if self.answer.has_match(facts) {
            Answer::Empty
        } else {
            return Answer::Pass;
        };
        if self.allow.has_match(facts) {
            return Answer::Pass;
        }
        answer
    }

    /// Whether a page must not open a window. Windows have rules of their own, so the facts are
    /// those of a frame that goes to the same place.
    pub fn blocks_window(&self, facts: &Facts) -> bool {
        let mut domains = facts.domains.iter();
        self.block_windows_always.has_match(facts)
            || ((domains.any(|domain| self.window_domains.contains(*domain))
                || self.block_windows.has_match(facts))
                && !self.allow_windows.has_match(facts))
    }

    pub fn is_allowed_page(&self, page: &Facts) -> bool {
        self.allowed_pages.has_match(page)
    }

    /// Whether to hide anything on a page, and whether that includes what is hidden everywhere.
    pub fn hides(&self, page: &Facts) -> (bool, bool) {
        let hides = !self.no_hiding.has_match(page);
        (hides, hides && !self.no_generic_hiding.has_match(page))
    }
}

/// The filters of all lists by kind.
#[derive(Default)]
struct Lines<'a> {
    domains: Vec<u64>,
    third_party_domains: Vec<u64>,
    /// With the text of each, for `removed`.
    block: Vec<(&'a str, Filter<'a>)>,
    block_always: Vec<(&'a str, Filter<'a>)>,
    answer: Vec<(&'a str, Filter<'a>)>,
    allow: Vec<(&'a str, Filter<'a>)>,
    window_domains: Vec<u64>,
    block_windows: Vec<(&'a str, Filter<'a>)>,
    block_windows_always: Vec<(&'a str, Filter<'a>)>,
    allow_windows: Vec<(&'a str, Filter<'a>)>,
    allowed_pages: Vec<(&'a str, Filter<'a>)>,
    no_hiding: Vec<(&'a str, Filter<'a>)>,
    no_generic_hiding: Vec<(&'a str, Filter<'a>)>,
    removed: Vec<&'a str>,
    hiding: Vec<HidingFilter<'a>>,
}

impl<'a> Lines<'a> {
    fn read(text: &'a str) -> Self {
        let mut lines = Self::default();
        text.lines().for_each(|line| lines.add(line));
        lines
    }

    fn append(&mut self, other: Self) {
        self.domains.extend(other.domains);
        self.third_party_domains.extend(other.third_party_domains);
        self.block.extend(other.block);
        self.block_always.extend(other.block_always);
        self.answer.extend(other.answer);
        self.allow.extend(other.allow);
        self.window_domains.extend(other.window_domains);
        self.block_windows.extend(other.block_windows);
        self.block_windows_always.extend(other.block_windows_always);
        self.allow_windows.extend(other.allow_windows);
        self.allowed_pages.extend(other.allowed_pages);
        self.no_hiding.extend(other.no_hiding);
        self.no_generic_hiding.extend(other.no_generic_hiding);
        self.removed.extend(other.removed);
        self.hiding.extend(other.hiding);
    }

    fn add(&mut self, line: &'a str) {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['!', '[']) {
            return;
        }
        if let Some(filter) = hiding_filter(line) {
            self.hiding.extend(filter);
            return;
        }
        // The usual case, without going through the rest.
        if let Some(rest) = line.strip_prefix("||") {
            if let Some(domain) = rest.strip_suffix('^').filter(|text| is_domain(text)) {
                return self.domains.push(hash(domain));
            }
            let domain = rest.strip_suffix("^$third-party");
            if let Some(domain) = domain.filter(|text| is_domain(text)) {
                return self.third_party_domains.push(hash(domain));
            }
            if let Some(domain) = window_domain(line) {
                return self.window_domains.push(hash(domain));
            }
        }
        // Whatever is not understood is left out, as other ad blockers do.
        let _ = self.add_with_options(line);
    }

    fn add_with_options(&mut self, line: &'a str) -> Option<()> {
        let (is_exception, text) = match line.strip_prefix("@@") {
            Some(text) => (true, text),
            None => (false, line),
        };
        let (pattern, options) = split_options(text);
        let mut filter = Filter {
            pattern,
            ..Filter::default()
        };
        if let Some(regex) = pattern
            .strip_prefix('/')
            .and_then(|pattern| pattern.strip_suffix('/'))
            .filter(|regex| !regex.is_empty())
        {
            filter.pattern = regex;
            filter.is_regex = true;
        } else if !pattern.is_ascii() {
            return None;
        }

        let mut kinds = Kinds::default();
        for option in split_at_commas(options) {
            let (option, is_not) = match option.strip_prefix('~') {
                Some(option) => (option, true),
                None => (option, false),
            };
            let (name, value) = option.split_once('=').unwrap_or((option, ""));
            match name {
                "third-party" | "3p" => filter.is_third_party = Some(!is_not),
                "first-party" | "1p" => filter.is_third_party = Some(is_not),
                "match-case" => filter.is_case_sensitive = true,
                "important" => kinds.is_important = true,
                "badfilter" => kinds.is_removal = true,
                "domain" | "from" => {
                    for site in value.split('|') {
                        match site.strip_prefix('~') {
                            Some(site) => filter.other_sites.push(site),
                            // Regular expressions for sites.
                            None if site.starts_with('/') => return None,
                            None => filter.sites.push(site),
                        }
                    }
                }
                "denyallow" => filter.other_targets.extend(value.split('|')),
                "redirect" => {
                    // Others are scripts that take the place of the site's own.
                    let is_empty = value.starts_with("noop") || value.starts_with("1x1");
                    kinds.wants_answer = is_empty;
                }
                "document" | "doc" if !is_not => kinds.is_document = true,
                "elemhide" | "ehide" => kinds.is_no_hiding = true,
                "generichide" | "ghide" => kinds.is_no_generic_hiding = true,
                "popup" => kinds.is_popup = !is_not,
                "all" => kinds.is_all = true,
                "document" | "doc" => {}
                _ if value.is_empty() => {
                    let kind = resource_type(name)?;
                    if is_not {
                        filter.other_types.push(kind);
                    } else {
                        filter.types.push(kind);
                    }
                }
                _ => return None,
            }
        }
        if kinds.is_removal {
            // What it takes back is the same without this option.
            self.removed.push(without_badfilter(line)?);
            return Some(());
        }

        let is_for_pages =
            kinds.is_document || kinds.is_no_hiding || kinds.is_no_generic_hiding || kinds.is_popup;
        if is_exception {
            let for_pages = |filter: &Filter<'a>| Filter {
                pattern: filter.pattern,
                is_regex: filter.is_regex,
                is_case_sensitive: filter.is_case_sensitive,
                types: vec!["main_frame", "sub_frame"],
                sites: filter.sites.clone(),
                other_sites: filter.other_sites.clone(),
                ..Filter::default()
            };
            for (applies, list) in [
                (kinds.is_document, &mut self.allowed_pages),
                (kinds.is_no_hiding, &mut self.no_hiding),
                (kinds.is_no_generic_hiding, &mut self.no_generic_hiding),
            ] {
                if applies {
                    list.push((line, for_pages(&filter)));
                }
            }
        }
        if kinds.is_popup || kinds.is_all {
            let list = match () {
                () if is_exception => &mut self.allow_windows,
                () if kinds.is_important => &mut self.block_windows_always,
                () => &mut self.block_windows,
            };
            let for_windows = Filter {
                pattern: filter.pattern,
                is_regex: filter.is_regex,
                is_case_sensitive: filter.is_case_sensitive,
                is_third_party: filter.is_third_party,
                sites: filter.sites.clone(),
                other_sites: filter.other_sites.clone(),
                other_targets: filter.other_targets.clone(),
                ..Filter::default()
            };
            list.push((line, for_windows));
        }
        // Without a type it is for all requests, unless it is only for pages or windows.
        if is_for_pages && !kinds.is_all && filter.types.is_empty() {
            return Some(());
        }
        let list = match () {
            () if is_exception => &mut self.allow,
            () if kinds.wants_answer => &mut self.answer,
            () if kinds.is_important => &mut self.block_always,
            () => &mut self.block,
        };
        list.push((line, filter));
        Some(())
    }
}

/// What the options say apart from the conditions.
#[derive(Default)]
struct Kinds {
    is_important: bool,
    is_removal: bool,
    wants_answer: bool,
    is_document: bool,
    is_no_hiding: bool,
    is_no_generic_hiding: bool,
    /// For windows that a page opens.
    is_popup: bool,
    /// For all requests and for windows.
    is_all: bool,
}

/// None if the line is not about hiding, and nothing inside if it needs more than a stylesheet.
fn hiding_filter(line: &str) -> Option<Option<HidingFilter<'_>>> {
    // `#` also occurs in addresses.
    let start = [line.find("##"), line.find("#@#")]
        .into_iter()
        .flatten()
        .min();
    let other = ["#?#", "#$#", "#%#", "#@?#", "#@$#", "#$?#"];
    let Some(start) = start.filter(|start| !line[..*start].contains(['/', '|', '$'])) else {
        return other.iter().any(|mark| line.contains(mark)).then_some(None);
    };
    if other.iter().any(|mark| line[..start].contains(mark)) {
        return Some(None);
    }
    let is_exception = line[start..].starts_with("#@#");
    let selector = line[start + if is_exception { 3 } else { 2 }..].trim();
    // Changed responses, and what only ad blockers have. Braces would end the rule.
    let is_script = selector.starts_with(START);
    let is_plain = !selector.is_empty()
        && !selector.starts_with(['+', '^'])
        && !selector.contains(['{', '}'])
        && ![
            ":-abp-",
            ":has-text(",
            ":upward(",
            ":remove(",
            ":matches-",
            ":xpath(",
        ]
        .iter()
        .any(|special| selector.contains(special))
        && has_harmless_style(selector);
    Some((is_plain || is_script).then_some(HidingFilter {
        sites: &line[..start],
        selector,
        is_exception,
    }))
}

/// Whether what follows `:style(`, if there is any, is all of the rest and loads nothing.
fn has_harmless_style(selector: &str) -> bool {
    selector
        .split_once(":style(")
        .is_none_or(|(selector, style)| {
            !selector.is_empty()
                && style
                    .strip_suffix(')')
                    .is_some_and(|style| !style.contains(['(', ')', '\\', '@']))
        })
}

/// Parts of about the same size that end where a line does.
fn split(text: &str, parts: usize) -> Vec<&str> {
    let mut rest = text;
    let mut found = Vec::with_capacity(parts);
    for left in (2..=parts).rev() {
        let bytes = &rest.as_bytes()[rest.len() / left..];
        let Some(end) = bytes.iter().position(|byte| *byte == b'\n') else {
            break;
        };
        let (part, others) = rest.split_at(rest.len() / left + end + 1);
        found.push(part);
        rest = others;
    }
    found.push(rest);
    found
}

/// `ads.com` for `||ads.com^$popup`, which most filters for windows are like.
fn window_domain(line: &str) -> Option<&str> {
    line.strip_prefix("||")?
        .strip_suffix("^$popup")
        .filter(|text| is_domain(text))
}

fn is_domain(text: &str) -> bool {
    text.contains('.')
        && text
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_'))
}

/// Separates `$script,third-party` from the pattern before it.
fn split_options(text: &str) -> (&str, &str) {
    // `$` can be in the pattern too, and in the values of options.
    let is_option = |option: &str| {
        let option = option.strip_prefix('~').unwrap_or(option);
        let name = option.split('=').next().unwrap_or_default();
        !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    };
    text.rmatch_indices('$')
        .map(|(index, _)| (&text[..index], &text[index + 1..]))
        .find(|(_, options)| split_at_commas(options).all(is_option))
        .unwrap_or((text, ""))
}

fn split_at_commas(options: &str) -> impl Iterator<Item = &str> {
    options.split(',').filter(|option| !option.is_empty())
}

fn resource_type(name: &str) -> Option<&'static str> {
    Some(match name {
        "script" => "script",
        "image" => "image",
        "stylesheet" | "css" => "stylesheet",
        "font" => "font",
        "media" => "media",
        "object" => "object",
        "xmlhttprequest" | "xhr" => "xmlhttprequest",
        "subdocument" | "frame" => "sub_frame",
        "ping" | "beacon" => "ping",
        "websocket" => "websocket",
        "other" => "other",
        _ => return None,
    })
}

/// Only for filters where it is the last or the first option.
fn without_badfilter(line: &str) -> Option<&str> {
    line.strip_suffix(",badfilter")
        .or_else(|| line.strip_suffix("$badfilter"))
}

/// Whether this looks like a filter list, and not like an error page or half of one.
pub fn is_list(text: &str) -> bool {
    text.starts_with("[Adblock") && text.lines().count() > 10_000 && text.ends_with('\n')
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::*;

    fn frame(url: &str, page: &str) -> Facts {
        Facts::of_frame(&Url::parse(url).unwrap(), &Url::parse(page).unwrap())
    }

    fn check(list: &str, url: &str, page: &str) -> Answer {
        Filters::read(&[list]).check(&frame(url, page))
    }

    #[test]
    fn parts() {
        for text in [
            "",
            "a",
            "a\n",
            "ä\nö\n\nüüü\nb",
            "one\ntwo\nthree\nfour\nfive\nsix\n",
        ] {
            let parts = split(text, 3);
            assert_eq!(parts.concat(), text);
            assert!(parts.iter().rev().skip(1).all(|part| part.ends_with('\n')));
        }
    }

    #[test]
    fn domains() {
        let list = "[Adblock Plus 2.0]\n! ||comment.com^\n||ads.com^\n||track.org^$third-party\n";
        let page = "https://site.com/";
        for url in [
            "https://ads.com/",
            "http://a.b.ads.com:81/x",
            "https://track.org/",
        ] {
            assert_eq!(check(list, url, page), Answer::Block, "{url}");
        }
        for url in ["https://bads.com/", "https://com/", "https://comment.com/"] {
            assert_eq!(check(list, url, page), Answer::Pass, "{url}");
        }
        assert_eq!(
            check(list, "https://track.org/", "https://www.track.org/"),
            Answer::Pass
        );
    }

    #[test]
    fn options() {
        let page = "https://www.site.com/";
        let url = "https://cdn.net/ads/Banner.html?x=$y";
        for filter in [
            "/ads/",
            "||cdn.net/ads/$subdocument",
            "/ads/*$~script,domain=site.com|other.com",
            "/ads/$domain=site.*",
            "/ads/$third-party",
            "/ads/$frame,3p",
            r"/^https:\/\/cdn\.net\/ads\/[A-Z]/$match-case,subdocument",
            "/ads/$popup,subdocument",
            "/ads/$~popup",
            "/ads/$all",
        ] {
            assert_eq!(check(filter, url, page), Answer::Block, "{filter}");
        }
        for filter in [
            "/ads/$script",
            "/ads/$~subdocument",
            "/ads/$domain=~site.com",
            "/ads/$domain=other.*",
            "/ads/$~third-party",
            "/ads/banner$match-case",
            "/ads/$denyallow=cdn.net",
            "/ads/$popup",
            "||cdn.net^$popup",
            "||cdn.net^$popup,important",
            "/ads/$popup,script",
            "/ads/$document",
            "/ads/$csp=script-src 'none'",
            "/ads/$unknown",
        ] {
            assert_eq!(check(filter, url, page), Answer::Pass, "{filter}");
        }
    }

    #[test]
    fn exceptions() {
        let page = "https://site.com/";
        let url = "https://ads.com/ok/frame";
        let block = "||ads.com^\n";
        assert_eq!(
            check(&format!("{block}@@||ads.com/ok/"), url, page),
            Answer::Pass
        );
        assert_eq!(
            check(&format!("{block}@@/ok/$script"), url, page),
            Answer::Block
        );
        assert_eq!(
            check("||ads.com^$important\n@@||ads.com/ok/", url, page),
            Answer::Block
        );
        assert_eq!(
            check("/ok/$subdocument\n/ok/$subdocument,badfilter", url, page),
            Answer::Pass
        );
        assert_eq!(
            check("/ok/$subdocument,redirect=noopjs", url, page),
            Answer::Empty
        );
    }

    /// Sites lock out visitors whose browser does not run these checks.
    #[test]
    fn robot_checks_run() {
        let lists = [
            include_str!("../../lists/easylist.txt"),
            include_str!("../../lists/easyprivacy.txt"),
        ];
        let filters = Filters::read(&lists);
        let check = |url: &str, page: &str, kind: &str| {
            let (url, page) = (Url::parse(url).unwrap(), Url::parse(page).unwrap());
            filters.check(&Facts::of_type(&url, &page, kind))
        };
        let times = "https://www.nytimes.com/";
        let journal = "https://www.wsj.com/";
        for (url, page, kind) in [
            ("https://dd.nytimes.com/tags.js", times, "script"),
            ("https://dd.nytimes.com/js/", times, "xmlhttprequest"),
            (
                "https://dd.reuters.com/tags.js",
                "https://www.reuters.com/",
                "script",
            ),
            ("https://js.datadome.co/tags.js", journal, "script"),
            ("https://api-js.datadome.co/js/", journal, "xmlhttprequest"),
            (
                "https://geo.captcha-delivery.com/captcha/",
                journal,
                "sub_frame",
            ),
            (
                "https://client.perimeterx.net/PXabc/main.min.js",
                journal,
                "script",
            ),
            (
                "https://collector-pxabc.px-cdn.net/api/v2/collector",
                journal,
                "xmlhttprequest",
            ),
            (
                "https://challenges.cloudflare.com/turnstile/v0/api.js",
                journal,
                "script",
            ),
        ] {
            assert_eq!(check(url, page, kind), Answer::Pass, "{url}");
        }
        for (url, kind) in [
            ("https://a.et.nytimes.com/track", "xmlhttprequest"),
            ("https://b.px-cloud.net/b/s", "ping"),
            ("https://www.datadome.co/pixel.gif", "image"),
            (
                "https://securepubads.g.doubleclick.net/tag/js/gpt.js",
                "script",
            ),
        ] {
            assert_ne!(check(url, journal, kind), Answer::Pass, "{url}");
        }
    }

    #[test]
    fn windows() {
        let blocks = |list: &str| {
            let url = "https://www.ads.com/go/Now?x=1";
            Filters::read(&[list]).blocks_window(&frame(url, "https://www.site.com/"))
        };
        for list in [
            "||ads.com^$popup",
            "||ads.com^$document,popup",
            "||ads.com^$popup,third-party",
            "/go/now?$popup",
            "/go/Now?$popup,match-case",
            r"/^https:\/\/www\.ads\.com\/go\//$popup",
            "/go/now?$popup,script",
            "/go/now?$script,popup,~image",
            "/go/now?$all",
            "$popup,domain=site.com",
            "/go/now?$popup,domain=other.com|site.*",
            "||ads.com^$popup\n@@||ads.com^",
            "||ads.com^$popup\n@@||ads.com^$popup,domain=other.com",
            "||ads.com^$popup,important\n@@||ads.com^$popup",
            "||ads.com^$popup\n||other.com^$popup,badfilter",
        ] {
            assert!(blocks(list), "{list}");
        }
        for list in [
            "||ads.com^",
            "||ads.com^$third-party",
            "||ads.com^$important",
            "||ads.com^$document",
            "||ads.com^$subdocument",
            "||ads.com^$~popup",
            "||ads.com^$script,~popup",
            "||ds.com^$popup",
            "||ads.com^$popup,~third-party",
            "/go/now?$popup,match-case",
            "/go/now?$popup,domain=other.com",
            "/go/now?$popup,domain=~site.com",
            "/go/now?$popup,denyallow=ads.com",
            "||ads.com^$popup\n@@||ads.com/go/$popup",
            "||ads.com^$popup\n@@||ads.com/go/$popup,script",
            "||ads.com^$popup\n@@$popup,domain=site.com",
            "||ads.com^$popup\n||ads.com^$popup,badfilter",
            "/go/now?$popup\n/go/now?$popup,badfilter",
        ] {
            assert!(!blocks(list), "{list}");
        }
        // The other half of a filter that is for both.
        let script = "/go/now?$popup,script";
        assert_eq!(Filters::read(&[script]).block.len(), 1);
        assert_eq!(Filters::read(&["/go/now?$popup"]).block.len(), 0);
    }

    #[test]
    fn pages() {
        let filters = Filters::read(&[
            "@@||a.com^$document\n@@||b.com^$elemhide\n@@||c.com^$generichide\n@@||d.com^$ghide,script",
        ]);
        let page = |url| Facts::of_page(&Url::parse(url).unwrap());
        assert!(filters.is_allowed_page(&page("https://www.a.com/x")));
        assert!(!filters.is_allowed_page(&page("https://b.com/")));
        assert_eq!(filters.hides(&page("https://b.com/")), (false, false));
        assert_eq!(filters.hides(&page("https://c.com/")), (true, false));
        assert_eq!(filters.hides(&page("https://d.com/")), (true, false));
        assert_eq!(filters.hides(&page("https://e.com/")), (true, true));
    }

    #[test]
    fn hiding_lines() {
        let read = |line| {
            hiding_filter(line).map(|filter| {
                filter.map(|filter| (filter.sites, filter.selector, filter.is_exception))
            })
        };
        assert_eq!(read("##.ad"), Some(Some(("", ".ad", false))));
        assert_eq!(read("###ad"), Some(Some(("", "#ad", false))));
        assert_eq!(
            read("a.com,~b.a.com##.x"),
            Some(Some(("a.com,~b.a.com", ".x", false)))
        );
        assert_eq!(
            read("a.com##+js(set, a, {})"),
            Some(Some(("a.com", "+js(set, a, {})", false)))
        );
        assert_eq!(
            read("a.com##.x:style(height: 0 !important)"),
            Some(Some(("a.com", ".x:style(height: 0 !important)", false)))
        );
        assert_eq!(read("a.com#@#.x"), Some(Some(("a.com", ".x", true))));
        assert_eq!(read("a.com#@##x"), Some(Some(("a.com", "#x", true))));
        for line in [
            "a.com#?#.x:-abp-contains(y)",
            "a.com##^script:has-text(Ad)",
            "a.com##.x:has-text(Ad)",
            "a.com##.x:style(background: url(//b.com))",
            "a.com##:style(height: 0)",
            "a.com##x{}*{}",
            "a.com#$#hide",
        ] {
            assert_eq!(read(line), Some(None), "{line}");
        }
        assert_eq!(read("||a.com/#x"), None);
        assert_eq!(read("/ads/$script"), None);
    }
}
