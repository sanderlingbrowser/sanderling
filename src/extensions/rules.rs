//! `chrome.declarativeNetRequest`: extensions' rules for blocking and changing requests.
//!
//! The rules are compiled into a few flat arrays, sorted by the hash of a word or a domain that a
//! request must have. A request only looks at the rules for its own words and domains. That
//! happens on the network's threads, through [`RequestFilter`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};

use http::{HeaderMap, HeaderName, HeaderValue};
use net::request_filter::{Action, Moment, Reply, RequestFilter, Stage, Verdict, Wait};
use net_traits::pub_domains::reg_suffix;
use net_traits::request::{Destination, Origin, Request, RequestMode};
use regex::bytes::{Captures, Regex, RegexBuilder};
use rustc_hash::FxHasher;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use servo::{ServoUrl, WebViewId};
use url::Url;

use super::identity::Returns;
use super::manifest::Extension;
use super::protocol::{SCHEME, may_fetch, way_through};
use super::requests::WebRequests;
use crate::ad_block::{AdBlocker, Answer};
use crate::local_network::LocalNetwork;

pub const RESOURCE_TYPES: [&str; 16] = [
    "main_frame",
    "sub_frame",
    "stylesheet",
    "script",
    "image",
    "font",
    "object",
    "xmlhttprequest",
    "ping",
    "csp_report",
    "media",
    "websocket",
    "webtransport",
    "webbundle",
    "other",
    "speculation",
];

/// A rule from a filter list of an ad blocker, which only says what a request must be like.
#[derive(Default)]
pub(crate) struct Filter<'a> {
    /// As in a rule's `urlFilter`, or a regular expression.
    pub pattern: &'a str,
    pub is_regex: bool,
    pub is_case_sensitive: bool,
    /// Of `RESOURCE_TYPES`. None are all but the page itself.
    pub types: Vec<&'static str>,
    pub other_types: Vec<&'static str>,
    /// Whether the request goes to another site than the page's. None if that does not matter.
    pub is_third_party: Option<bool>,
    /// The sites that ask, such as `example.com` or `example.*`.
    pub sites: Vec<&'a str>,
    pub other_sites: Vec<&'a str>,
    /// Where the request must not go.
    pub other_targets: Vec<&'a str>,
}

/// The version of `RuleSet`'s form in files, and of how it is made.
const FORMAT: u32 = 2;

const MAIN_FRAME: u16 = 1;
const SUB_FRAME: u16 = 2;

const METHODS: [&str; 9] = [
    "connect", "delete", "get", "head", "options", "patch", "post", "put", "other",
];

/// A tab that is not one, for requests from background pages.
const NO_TAB: i64 = -1;

/// Rules from one source, compiled. The form is written to files, so `FORMAT` has to change when
/// anything here does.
#[derive(Default, Deserialize, Serialize)]
pub struct RuleSet {
    rules: Vec<Rule>,
    /// All patterns, one after the other.
    patterns: Vec<u8>,
    /// All domain lists, each sorted.
    domains: Vec<u64>,
    /// For the few rules that have more than a pattern and types.
    details: Vec<Details>,
    /// The hash of a word or domain, and the rules that need it. Sorted.
    index: Vec<(u32, u32)>,
    /// Rules that every request has to look at.
    unindexed: Vec<u32>,
    /// Those that ask about the response's headers, which are looked at when it has come.
    for_responses: Option<Box<RuleSet>>,
}

#[derive(Deserialize, Serialize)]
struct Rule {
    #[cfg(test)]
    id: u32,
    priority: u32,
    pattern: Span,
    /// Into `details`, plus one. 0 if there are none.
    details: u32,
    types: u16,
    kind: Kind,
    flags: u8,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
struct Span {
    start: u32,
    length: u32,
}

#[derive(Default, Deserialize, Serialize)]
struct Details {
    request_domains: Span,
    excluded_request_domains: Span,
    initiator_domains: Span,
    excluded_initiator_domains: Span,
    /// None for all. Otherwise one bit for each of `METHODS`.
    methods: Option<u16>,
    tabs: Vec<i64>,
    excluded_tabs: Vec<i64>,
    regex: Option<Box<LazyRegex>>,
    redirect: Option<Box<Redirect>>,
    response_headers: Vec<HeaderChange>,
    /// What the response must have one of, and what it must not have.
    response_has: Vec<HeaderCondition>,
    response_has_not: Vec<HeaderCondition>,
}

/// In the order in which they win at the same priority.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
enum Kind {
    ModifyHeaders,
    Redirect,
    UpgradeScheme,
    Block,
    AllowAllRequests,
    Allow,
}

const ANCHOR_START: u8 = 1;
const ANCHOR_DOMAIN: u8 = 2;
const ANCHOR_END: u8 = 4;
const CASE_SENSITIVE: u8 = 8;
const FIRST_PARTY: u8 = 16;
const THIRD_PARTY: u8 = 32;

// The rules as extensions write them.

#[derive(Deserialize)]
struct JsonRule {
    id: u32,
    #[serde(default = "one")]
    priority: u32,
    action: JsonAction,
    #[serde(default)]
    condition: JsonCondition,
}

fn one() -> u32 {
    1
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonAction {
    #[serde(rename = "type")]
    kind: String,
    redirect: Option<Redirect>,
    #[serde(default)]
    response_headers: Vec<HeaderChange>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct JsonCondition {
    url_filter: Option<String>,
    regex_filter: Option<String>,
    is_url_filter_case_sensitive: bool,
    resource_types: Vec<String>,
    excluded_resource_types: Vec<String>,
    request_methods: Vec<String>,
    excluded_request_methods: Vec<String>,
    request_domains: Vec<String>,
    excluded_request_domains: Vec<String>,
    #[serde(alias = "domains")]
    initiator_domains: Vec<String>,
    #[serde(alias = "excludedDomains")]
    excluded_initiator_domains: Vec<String>,
    domain_type: Option<String>,
    tab_ids: Vec<i64>,
    excluded_tab_ids: Vec<i64>,
    response_headers: Vec<HeaderCondition>,
    excluded_response_headers: Vec<HeaderCondition>,
}

impl JsonCondition {
    fn is_about_response(&self) -> bool {
        !self.response_headers.is_empty() || !self.excluded_response_headers.is_empty()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct HeaderCondition {
    header: String,
    /// Patterns with `*` and `?`. Any value will do if there are none.
    #[serde(default, deserialize_with = "or_default")]
    values: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    excluded_values: Vec<String>,
}

/// Takes null for nothing.
fn or_default<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    // The compiled form always has a value, and does not say which kind it is.
    if deserializer.is_human_readable() {
        Option::deserialize(deserializer).map(Option::unwrap_or_default)
    } else {
        T::deserialize(deserializer)
    }
}

impl HeaderCondition {
    fn is_met(&self, headers: &HeaderMap) -> bool {
        let sent: Vec<_> = headers.get_all(&self.header).iter().collect();
        let fits = |patterns: &[String], value: &[u8]| {
            let value = value.to_ascii_lowercase();
            let mut patterns = patterns.iter();
            patterns.any(|p| is_glob_match(p.to_ascii_lowercase().as_bytes(), &value))
        };
        let one_fits = |patterns| sent.iter().any(|value| fits(patterns, value.as_bytes()));
        !sent.is_empty()
            && !one_fits(&self.excluded_values)
            && (self.values.is_empty() || one_fits(&self.values))
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Redirect {
    extension_path: Option<String>,
    regex_substitution: Option<String>,
    transform: Option<Transform>,
    url: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Transform {
    scheme: Option<String>,
    username: Option<String>,
    password: Option<String>,
    host: Option<String>,
    port: Option<String>,
    path: Option<String>,
    query: Option<String>,
    query_transform: Option<QueryTransform>,
    fragment: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct QueryTransform {
    #[serde(default)]
    remove_params: Vec<String>,
    #[serde(default)]
    add_or_replace_params: Vec<Parameter>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Parameter {
    key: String,
    value: String,
    #[serde(default)]
    replace_only: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct HeaderChange {
    header: String,
    operation: String,
    value: Option<String>,
}

impl RuleSet {
    /// Reads rules from JSON. Leaves out those that Sanderling cannot follow, and returns how many
    /// these are.
    ///
    /// Leaves out the rules with ids in `disabled`, which are not counted.
    pub fn from_json(
        json: &[u8],
        disabled: &BTreeSet<u32>,
    ) -> Result<(Self, usize), serde_json::Error> {
        let mut rules: Vec<JsonRule> = serde_json::from_slice(json)?;
        rules.retain(|rule| !disabled.contains(&rule.id));
        Ok(Self::compile(rules, true))
    }

    /// From the JSON text of each rule. Their regular expressions have been checked.
    pub fn from_texts<'a>(texts: impl Iterator<Item = &'a str>) -> Result<(Self, usize), String> {
        let rules = texts
            .map(|text| {
                serde_json::from_str::<JsonRule>(text).map_err(|error| {
                    let rule: Value = serde_json::from_str(text).unwrap_or_default();
                    format!("Rule with id {} was not understood: {error}", rule["id"])
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Self::compile(rules, false))
    }

    /// For [`RuleSet::has_match`].
    pub(crate) fn from_filters<'a>(filters: impl Iterator<Item = Filter<'a>>) -> Self {
        let own = |texts: Vec<&str>| texts.into_iter().map(str::to_owned).collect();
        let rules = filters
            .map(|filter| JsonRule {
                id: 0,
                priority: 1,
                action: JsonAction {
                    kind: "block".into(),
                    redirect: None,
                    response_headers: Vec::new(),
                },
                condition: JsonCondition {
                    url_filter: (!filter.is_regex).then(|| filter.pattern.to_owned()),
                    regex_filter: filter.is_regex.then(|| filter.pattern.to_owned()),
                    is_url_filter_case_sensitive: filter.is_case_sensitive,
                    resource_types: own(filter.types),
                    excluded_resource_types: own(filter.other_types),
                    domain_type: filter.is_third_party.map(|is_third_party| {
                        let name = if is_third_party {
                            "thirdParty"
                        } else {
                            "firstParty"
                        };
                        name.to_owned()
                    }),
                    initiator_domains: own(filter.sites),
                    excluded_initiator_domains: own(filter.other_sites),
                    excluded_request_domains: own(filter.other_targets),
                    ..JsonCondition::default()
                },
            })
            .collect();
        // They are only compiled when an address could match. One that is wrong matches nothing.
        Self::compile(rules, false).0
    }

    /// Whether any rule's condition is true.
    pub(crate) fn has_match(&self, facts: &Facts) -> bool {
        self.numbers(facts).any(|number| {
            let rule = &self.rules[number as usize];
            self.is_match(rule, self.details_of(rule), facts)
        })
    }

    #[cfg(test)]
    pub(crate) fn unindexed(&self) -> usize {
        self.unindexed.len()
    }

    pub fn len(&self) -> usize {
        self.rules.len() + self.for_responses.as_ref().map_or(0, |set| set.len())
    }

    fn compile(json: Vec<JsonRule>, check_regexes: bool) -> (Self, usize) {
        let (for_responses, others): (Vec<_>, Vec<_>) = json
            .into_iter()
            .partition(|rule| rule.condition.is_about_response());
        let (mut set, mut left_out) = Self::compile_alike(others, check_regexes);
        if !for_responses.is_empty() {
            let (more, more_left_out) = Self::compile_alike(for_responses, check_regexes);
            set.for_responses = Some(Box::new(more));
            left_out += more_left_out;
        }
        (set, left_out)
    }

    fn compile_alike(json: Vec<JsonRule>, check_regexes: bool) -> (Self, usize) {
        let total = json.len();
        let mut set = Self::default();
        // The words of each rule, to index it by its rarest one.
        let mut words: Vec<Vec<u64>> = Vec::with_capacity(total);
        let mut domains_of: Vec<Vec<u64>> = Vec::with_capacity(total);
        let mut counts: HashMap<u64, u32> = HashMap::new();
        for rule in json {
            let Some((rule_words, rule_domains)) = set.add(rule, check_regexes) else {
                continue;
            };
            for word in &rule_words {
                *counts.entry(*word).or_default() += 1;
            }
            words.push(rule_words);
            domains_of.push(rule_domains);
        }
        for (number, (words, domains)) in (0..).zip(words.iter().zip(domains_of)) {
            let rarest = words.iter().min_by_key(|word| counts[word]);
            match rarest {
                Some(word) if domains.len() != 1 => set.index.push((short(*word), number)),
                _ if !domains.is_empty() => {
                    set.index
                        .extend(domains.into_iter().map(|domain| (short(domain), number)));
                }
                Some(word) => set.index.push((short(*word), number)),
                None => set.unindexed.push(number),
            }
        }
        set.index.sort_unstable();
        set.rules.shrink_to_fit();
        set.patterns.shrink_to_fit();
        set.domains.shrink_to_fit();
        set.details.shrink_to_fit();
        set.index.shrink_to_fit();
        let left_out = total - set.rules.len();
        (set, left_out)
    }

    /// The form for `from_bytes`.
    pub fn to_bytes(&self) -> Option<Vec<u8>> {
        postcard::to_stdvec(&(FORMAT, self)).ok()
    }

    /// None if it was written by another version, or is damaged.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (format, bytes) = postcard::take_from_bytes::<u32>(bytes).ok()?;
        let set: Self = (format == FORMAT).then(|| postcard::from_bytes(bytes).ok())??;
        set.is_whole().then_some(set)
    }

    /// Bundled ad-block rules only match requests. Their on-disk representation ends with
    /// a zero for the absent response set. Reject a nested set before deserializing it.
    pub(crate) fn from_filter_list<'de, D: Deserializer<'de>>(source: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct RequestRules {
            rules: Vec<Rule>,
            patterns: Vec<u8>,
            domains: Vec<u64>,
            details: Vec<Details>,
            index: Vec<(u32, u32)>,
            unindexed: Vec<u32>,
            has_responses: bool,
        }
        let file = RequestRules::deserialize(source)?;
        if file.has_responses {
            return Err(serde::de::Error::custom("response rules in filter list"));
        }
        let set = Self {
            rules: file.rules, patterns: file.patterns, domains: file.domains, details: file.details,
            index: file.index, unindexed: file.unindexed, for_responses: None,
        };
        if !set.index.is_sorted() || !set.is_whole() {
            return Err(serde::de::Error::custom("invalid filter rule index"));
        }
        Ok(set)
    }

    /// Whether nothing points outside of the arrays.
    fn is_whole(&self) -> bool {
        let is_in = |span: &Span, length| {
            let end = span.start.checked_add(span.length);
            end.is_some_and(|end| end as usize <= length)
        };
        let numbers = self.index.iter().map(|(_, number)| number);
        self.rules.iter().all(|rule| {
            is_in(&rule.pattern, self.patterns.len()) && rule.details as usize <= self.details.len()
        }) && self.details.iter().all(|details| {
            [
                &details.request_domains,
                &details.excluded_request_domains,
                &details.initiator_domains,
                &details.excluded_initiator_domains,
            ]
            .iter()
            .all(|span| is_in(span, self.domains.len()))
        }) && numbers
            .chain(&self.unindexed)
            .all(|number| (*number as usize) < self.rules.len())
            && self.for_responses.as_ref().is_none_or(|set| set.is_whole())
    }

    /// Returns the hashes that a request can be recognized by: words, of which it needs all, and
    /// domains, of which it needs one.
    fn add(&mut self, json: JsonRule, check_regexes: bool) -> Option<(Vec<u64>, Vec<u64>)> {
        let condition = json.condition;
        let kind = match json.action.kind.as_str() {
            "allow" => Kind::Allow,
            "allowAllRequests" => Kind::AllowAllRequests,
            "block" => Kind::Block,
            "upgradeScheme" => Kind::UpgradeScheme,
            "redirect" if json.action.redirect.is_some() => Kind::Redirect,
            // Changes to a request's headers are not supported yet.
            "modifyHeaders" if !json.action.response_headers.is_empty() => Kind::ModifyHeaders,
            _ => return None,
        };
        let mut flags = match condition.domain_type.as_deref() {
            Some("firstParty") => FIRST_PARTY,
            Some("thirdParty") => THIRD_PARTY,
            _ => 0,
        };
        let types = match (
            bits(&RESOURCE_TYPES, &condition.resource_types),
            bits(&RESOURCE_TYPES, &condition.excluded_resource_types),
        ) {
            (0, 0) => !MAIN_FRAME,
            (0, excluded) => !excluded,
            (types, _) => types,
        };
        let methods = match (
            bits(&METHODS, &condition.request_methods),
            bits(&METHODS, &condition.excluded_request_methods),
        ) {
            (0, 0) => None,
            (0, excluded) => Some(!excluded),
            (methods, _) => Some(methods),
        };
        let regex = condition.regex_filter.as_ref().map(|text| {
            let text = regex_text(text, condition.is_url_filter_case_sensitive);
            Box::new(LazyRegex::from(text))
        });
        if check_regexes && regex.as_ref().is_some_and(|regex| regex.get().is_none()) {
            return None;
        }

        let mut pattern = condition.url_filter.unwrap_or_default();
        if condition.is_url_filter_case_sensitive {
            flags |= CASE_SENSITIVE;
        } else {
            pattern.make_ascii_lowercase();
        }
        let mut pattern = pattern.as_str();
        if let Some(rest) = pattern.strip_prefix("||") {
            flags |= ANCHOR_DOMAIN;
            pattern = rest;
        } else if let Some(rest) = pattern.strip_prefix('|') {
            flags |= ANCHOR_START;
            pattern = rest;
        }
        if let Some(rest) = pattern.strip_suffix('|') {
            flags |= ANCHOR_END;
            pattern = rest;
        }
        if flags & (ANCHOR_START | ANCHOR_DOMAIN) == 0 {
            pattern = pattern.trim_start_matches('*');
        }
        if flags & ANCHOR_END == 0 {
            pattern = pattern.trim_end_matches('*');
        }
        let words = words_of_pattern(&pattern.to_ascii_lowercase(), flags);
        let pattern = {
            let start = self.patterns.len() as u32;
            self.patterns.extend(pattern.as_bytes());
            Span {
                start,
                length: pattern.len() as u32,
            }
        };

        let domains_to_index = if condition.request_domains.is_empty() {
            let hash = |domain: &String| hash_initiator(hash(domain));
            condition.initiator_domains.iter().map(hash).collect()
        } else {
            condition.request_domains.iter().map(|d| hash(d)).collect()
        };
        let mut details = Details {
            request_domains: self.add_domains(&condition.request_domains),
            excluded_request_domains: self.add_domains(&condition.excluded_request_domains),
            initiator_domains: self.add_domains(&condition.initiator_domains),
            excluded_initiator_domains: self.add_domains(&condition.excluded_initiator_domains),
            methods,
            tabs: condition.tab_ids,
            excluded_tabs: condition.excluded_tab_ids,
            regex,
            redirect: None,
            response_headers: Vec::new(),
            response_has: condition.response_headers,
            response_has_not: condition.excluded_response_headers,
        };
        match kind {
            Kind::Redirect => details.redirect = json.action.redirect.map(Box::new),
            Kind::ModifyHeaders => details.response_headers = json.action.response_headers,
            _ => {}
        }
        let details = if details.is_empty() {
            0
        } else {
            self.details.push(details);
            self.details.len() as u32
        };
        self.rules.push(Rule {
            #[cfg(test)]
            id: json.id,
            priority: json.priority,
            pattern,
            details,
            types,
            kind,
            flags,
        });
        Some((words, domains_to_index))
    }

    fn add_domains(&mut self, domains: &[String]) -> Span {
        let start = self.domains.len();
        self.domains
            .extend(domains.iter().map(|domain| hash(domain)));
        self.domains[start..].sort_unstable();
        Span {
            start: start as u32,
            length: domains.len() as u32,
        }
    }

    /// Calls `found` for every rule whose condition is true.
    fn matches<'a>(&'a self, facts: &Facts, found: &mut impl FnMut(&'a Rule, Option<&'a Details>)) {
        for number in self.numbers(facts) {
            let rule = &self.rules[number as usize];
            let details = self.details_of(rule);
            if self.is_match(rule, details, facts) {
                found(rule, details);
            }
        }
    }

    /// The rules that a request has to look at.
    fn numbers<'a>(&'a self, facts: &'a Facts) -> impl Iterator<Item = u32> + 'a {
        let indexed = facts.hashes.iter().flat_map(|hash| {
            let start = self.index.partition_point(|(other, _)| other < hash);
            let entries = self.index[start..].iter();
            entries
                .take_while(move |(other, _)| other == hash)
                .map(|(_, number)| *number)
        });
        indexed.chain(self.unindexed.iter().copied())
    }

    fn details_of(&self, rule: &Rule) -> Option<&Details> {
        let index = (rule.details as usize).checked_sub(1)?;
        Some(&self.details[index])
    }

    fn is_match(&self, rule: &Rule, details: Option<&Details>, facts: &Facts) -> bool {
        if rule.types & facts.kind == 0
            || (rule.flags & FIRST_PARTY != 0 && facts.is_third_party)
            || (rule.flags & THIRD_PARTY != 0 && !facts.is_third_party)
        {
            return false;
        }
        if let Some(details) = details {
            let has = |list: Span, domains: &[u64]| {
                let list = &self.domains[list.range()];
                domains.iter().any(|hash| list.binary_search(hash).is_ok())
            };
            let is_in = |list: Span, domains: &[u64]| list.length == 0 || has(list, domains);
            if details.methods.is_some_and(|m| m & facts.method == 0)
                || !is_in(details.request_domains, &facts.domains)
                || !is_in(details.initiator_domains, &facts.initiators)
                || has(details.excluded_request_domains, &facts.domains)
                || has(details.excluded_initiator_domains, &facts.initiators)
                || (!details.tabs.is_empty() && !details.tabs.contains(&facts.tab))
                || details.excluded_tabs.contains(&facts.tab)
                || details
                    .regex
                    .as_ref()
                    .is_some_and(|regex| !regex.is_match(facts))
            {
                return false;
            }
        }
        let pattern = &self.patterns[rule.pattern.range()];
        let url = if rule.flags & CASE_SENSITIVE != 0 {
            &facts.url
        } else {
            &facts.lower_url
        };
        is_pattern_match(pattern, rule.flags, url.as_bytes(), facts.host.clone())
    }
}

impl Span {
    fn range(self) -> std::ops::Range<usize> {
        self.start as usize..(self.start + self.length) as usize
    }
}

impl Details {
    fn is_empty(&self) -> bool {
        self.request_domains.length == 0
            && self.excluded_request_domains.length == 0
            && self.initiator_domains.length == 0
            && self.excluded_initiator_domains.length == 0
            && self.methods.is_none()
            && self.tabs.is_empty()
            && self.excluded_tabs.is_empty()
            && self.regex.is_none()
            && self.redirect.is_none()
            && self.response_headers.is_empty()
            && self.response_has.is_empty()
            && self.response_has_not.is_empty()
    }

    fn fits_response(&self, headers: &HeaderMap) -> bool {
        (self.response_has.is_empty() || self.response_has.iter().any(|it| it.is_met(headers)))
            && !self.response_has_not.iter().any(|it| it.is_met(headers))
    }
}

/// What the rules can ask about a request.
pub(crate) struct Facts {
    url: String,
    lower_url: String,
    /// Where the host is in the URL.
    host: std::ops::Range<usize>,
    /// One bit.
    kind: u16,
    method: u16,
    pub(crate) is_third_party: bool,
    tab: i64,
    /// Hashes of the host and of the domains it is in.
    pub(crate) domains: Vec<u64>,
    /// The same for the site that asks, also with `*` for the end, as in `example.*`.
    initiators: Vec<u64>,
    /// All that rules can be indexed by.
    hashes: Vec<u32>,
}

/// The index in `RESOURCE_TYPES`.
pub fn resource_type(request: &Request) -> usize {
    let name = match request.destination {
        Destination::Document => "main_frame",
        Destination::Frame | Destination::IFrame => "sub_frame",
        Destination::Style => "stylesheet",
        Destination::Script
        | Destination::Worker
        | Destination::SharedWorker
        | Destination::ServiceWorker => "script",
        Destination::Image => "image",
        Destination::Font => "font",
        Destination::Object | Destination::Embed => "object",
        Destination::Audio | Destination::Video | Destination::Track => "media",
        Destination::Report => "csp_report",
        _ if matches!(request.mode, RequestMode::WebSocket { .. }) => "websocket",
        Destination::None if request.keep_alive => "ping",
        Destination::None => "xmlhttprequest",
        _ => "other",
    };
    let index = RESOURCE_TYPES.iter().position(|other| *other == name);
    index.expect("all of these are in the list")
}

impl Facts {
    /// A page that is opened, for rules about whole pages.
    pub(crate) fn of_page(url: &Url) -> Self {
        Self::of(url, url.host_str(), MAIN_FRAME, 1 << 2, NO_TAB)
    }

    /// A frame in a page.
    pub(crate) fn of_frame(url: &Url, page: &Url) -> Self {
        Self::of(url, page.host_str(), SUB_FRAME, 1 << 2, NO_TAB)
    }

    /// An image in a page.
    pub(crate) fn of_image(url: &Url, page: &Url) -> Self {
        Self::of(
            url,
            page.host_str(),
            bits(&RESOURCE_TYPES, &["image"]),
            1 << 2,
            NO_TAB,
        )
    }

    /// What a page loads. `kind` is one of `RESOURCE_TYPES`.
    #[cfg(test)]
    pub(crate) fn of_type(url: &Url, page: &Url, kind: &str) -> Self {
        let kind = bits(&RESOURCE_TYPES, &[kind]);
        Self::of(url, page.host_str(), kind, 1 << 2, NO_TAB)
    }

    pub(crate) fn new(request: &Request, url: &Url, tab: i64) -> Self {
        let initiator = match &request.origin {
            Origin::Origin(origin) => origin.host().map(ToString::to_string),
            Origin::Client => None,
        };
        let method = request.method.as_str().to_ascii_lowercase();
        Self::of(
            url,
            initiator.as_deref(),
            1 << resource_type(request),
            match bits(&METHODS, &[method.as_str()]) {
                0 => bits(&METHODS, &["other"]),
                method => method,
            },
            tab,
        )
    }

    fn of(url: &Url, initiator: Option<&str>, kind: u16, method: u16, tab: i64) -> Self {
        let mut url = url.clone();
        url.set_fragment(None);
        let host = url.host_str().unwrap_or_default();
        let host_start = url[..url::Position::BeforeHost].len();
        let lower_url = url.as_str().to_ascii_lowercase();
        let domains = hash_domains(host);
        let initiators = initiator.map(hash_site).unwrap_or_default();
        let mut hashes: Vec<u32> = words(&lower_url)
            .map(|word| hash(word.1))
            .chain(domains.iter().copied())
            .chain(initiators.iter().map(|domain| hash_initiator(*domain)))
            .map(short)
            .collect();
        hashes.sort_unstable();
        hashes.dedup();
        Self {
            host: host_start..host_start + host.len(),
            kind,
            method,
            is_third_party: match initiator {
                Some(initiator) => reg_suffix(initiator) != reg_suffix(host),
                // The user opens a page, or a page without an address of its own asks.
                None => kind != MAIN_FRAME,
            },
            tab,
            domains,
            initiators,
            hashes,
            lower_url,
            url: url.into(),
        }
    }
}

/// Fails also if the pattern would take too much memory. Only ASCII letters are letters, as in
/// Chrome.
pub fn regex(text: &str, is_case_sensitive: bool) -> Result<Regex, regex::Error> {
    build(&regex_text(text, is_case_sensitive))
}

fn build(text: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(text)
        .unicode(false)
        .size_limit(2 << 20)
        .build()
}

/// The pattern with all that it takes to make it again.
fn regex_text(text: &str, is_case_sensitive: bool) -> String {
    let flags = if is_case_sensitive { "" } else { "(?i)" };
    format!("{flags}{text}")
}

/// A regular expression that is only compiled once a URL has the text that it asks for. An ad
/// blocker can have a thousand of them, at some 20 KB each, and hardly ever needs one.
#[derive(Deserialize, Serialize)]
#[serde(from = "String", into = "String")]
struct LazyRegex {
    text: Box<str>,
    /// In lower case. Empty if there is none.
    required: Box<str>,
    /// None inside if it is not valid.
    compiled: OnceLock<Option<Box<Regex>>>,
}

impl LazyRegex {
    fn get(&self) -> Option<&Regex> {
        self.compiled
            .get_or_init(|| build(&self.text).ok().map(Box::new))
            .as_deref()
    }

    fn is_match(&self, facts: &Facts) -> bool {
        facts.lower_url.contains(&*self.required)
            && self
                .get()
                .is_some_and(|regex| regex.is_match(facts.url.as_bytes()))
    }
}

impl From<String> for LazyRegex {
    fn from(text: String) -> Self {
        Self {
            required: required_text(&text).into(),
            text: text.into(),
            compiled: OnceLock::new(),
        }
    }
}

impl Clone for LazyRegex {
    fn clone(&self) -> Self {
        Self::from(String::from(&*self.text))
    }
}

impl From<LazyRegex> for String {
    fn from(regex: LazyRegex) -> Self {
        regex.text.into()
    }
}

/// The longest text that every match of a regular expression has in it, in lower case. It can
/// miss some, but never returns text that a match could be without.
fn required_text(pattern: &str) -> String {
    let pattern = pattern.strip_prefix("(?i)").unwrap_or(pattern);
    // Other flags can change what all of it means.
    if pattern.replace("(?:", "(").contains("(?") {
        return String::new();
    }
    let mut longest = String::new();
    let mut current = String::new();
    let mut depth = 0;
    let mut characters = pattern.chars().peekable();
    while let Some(character) = characters.next() {
        let literal = match character {
            '\\' => match characters.next() {
                Some(escaped) if escaped.is_ascii_punctuation() => Some(escaped),
                // Such as `\d`. A few, such as `\x2F` and `\pL`, are longer.
                Some('d' | 'D' | 'w' | 'W' | 's' | 'S' | 'b' | 'B') => None,
                _ => return String::new(),
            },
            '[' => {
                // The first character can be a `]` that does not end the class.
                characters.next_if_eq(&'^');
                characters.next_if_eq(&']');
                loop {
                    match characters.next() {
                        Some('\\') => _ = characters.next(),
                        Some(']') => break,
                        // Classes inside classes.
                        Some('[') | None => return String::new(),
                        Some(_) => {}
                    }
                }
                None
            }
            '(' => {
                depth += 1;
                None
            }
            ')' => {
                depth -= 1;
                None
            }
            '|' if depth == 0 => return String::new(),
            '{' => {
                characters.by_ref().find(|character| *character == '}');
                None
            }
            '.' | '^' | '$' | '*' | '+' | '?' | '|' => None,
            _ => Some(character),
        };
        let is_optional = matches!(characters.peek(), Some('?' | '*' | '{'));
        match literal {
            Some(literal) if depth == 0 && literal.is_ascii() && !is_optional => {
                current.push(literal.to_ascii_lowercase());
            }
            _ => {
                if current.len() > longest.len() {
                    longest.clone_from(&current);
                }
                current.clear();
            }
        }
    }
    if current.len() > longest.len() {
        longest = current;
    }
    longest
}

fn bits(names: &[&str], wanted: &[impl AsRef<str>]) -> u16 {
    wanted
        .iter()
        .filter_map(|wanted| names.iter().position(|name| *name == wanted.as_ref()))
        .fold(0, |bits, position| bits | 1 << position)
}

pub(crate) fn hash(text: &str) -> u64 {
    let mut hasher = FxHasher::default();
    text.hash(&mut hasher);
    hasher.finish()
}

/// For the index, where a rare mistake only means that a rule is looked at for nothing.
fn short(hash: u64) -> u32 {
    (hash >> 32) as u32
}

/// Keeps rules for a page's domain apart from those for a request's.
fn hash_initiator(hash: u64) -> u64 {
    hash.rotate_left(17) ^ 0x9e37_79b9_7f4a_7c15
}

/// Of `a.b.com`, `b.com` and `com`.
fn hash_domains(host: &str) -> Vec<u64> {
    let host = host.trim_end_matches('.');
    std::iter::once(0)
        .chain(host.match_indices('.').map(|(index, _)| index + 1))
        .map(|start| hash(&host[start..]))
        .collect()
}

/// The same, and for `www.example.co.uk` also `www.example.*` and `example.*`.
pub(crate) fn hash_site(host: &str) -> Vec<u64> {
    let host = host.trim_end_matches('.');
    let mut hashes = hash_domains(host);
    let site = reg_suffix(host);
    if let Some(dot) = site.find('.') {
        let name = &host[..host.len() - site.len() + dot];
        let starts = std::iter::once(0).chain(name.match_indices('.').map(|(index, _)| index + 1));
        hashes.extend(starts.map(|start| hash(&format!("{}.*", &name[start..]))));
    }
    hashes
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'%'
}

/// The runs of letters, digits and `%`, with where they start.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.split(|c: char| !c.is_ascii() || !is_word_byte(c as u8))
        .filter(|word| word.len() > 1)
        .map(|word| (word.as_ptr() as usize - text.as_ptr() as usize, word))
}

/// The words that any URL with this pattern must have, on their own.
fn words_of_pattern(pattern: &str, flags: u8) -> Vec<u64> {
    let bytes = pattern.as_bytes();
    words(pattern)
        .filter(|(start, word)| {
            let end = start + word.len();
            let is_start_clear = match start.checked_sub(1) {
                None => flags & (ANCHOR_START | ANCHOR_DOMAIN) != 0,
                Some(before) => bytes[before] != b'*',
            };
            let is_end_clear = match bytes.get(end) {
                None => flags & ANCHOR_END != 0,
                Some(after) => *after != b'*',
            };
            is_start_clear && is_end_clear
        })
        .map(|(_, word)| hash(word))
        .collect()
}

fn is_pattern_match(pattern: &[u8], flags: u8, url: &[u8], host: std::ops::Range<usize>) -> bool {
    let is_end_anchored = flags & ANCHOR_END != 0;
    if flags & ANCHOR_DOMAIN != 0 {
        // At the start of the host or after one of its dots.
        return host.clone().any(|start| {
            (start == host.start || url[start - 1] == b'.')
                && is_match_here(pattern, &url[start..], false, is_end_anchored)
        });
    }
    if pattern.is_empty() {
        return true;
    }
    is_match_here(pattern, url, flags & ANCHOR_START == 0, is_end_anchored)
}

/// `*` in the pattern is any text, and `?` is one character or none.
fn is_glob_match(pattern: &[u8], text: &[u8]) -> bool {
    // Whether the pattern so far fits the first characters of the text, for each number of them.
    let mut fits = vec![false; text.len() + 1];
    fits[0] = true;
    for wanted in pattern {
        let mut before = fits[0];
        fits[0] = before && matches!(wanted, b'*' | b'?');
        for (index, byte) in text.iter().enumerate() {
            let old = fits[index + 1];
            fits[index + 1] = match wanted {
                b'*' => old || fits[index],
                b'?' => old || before,
                _ => before && byte == wanted,
            };
            before = old;
        }
    }
    fits[text.len()]
}

/// `*` in the pattern is any text, and `^` is a separator or the end.
fn is_match_here(
    pattern: &[u8],
    text: &[u8],
    can_start_later: bool,
    is_end_anchored: bool,
) -> bool {
    let is_separator =
        |byte: u8| !(byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'%'));
    let (mut p, mut t) = (0, 0);
    // Where to go on after a mismatch.
    let mut retry = can_start_later.then_some((0, 0));
    loop {
        if p == pattern.len() {
            if !is_end_anchored || t == text.len() {
                return true;
            }
        } else if pattern[p] == b'*' {
            p += 1;
            retry = Some((p, t));
            continue;
        } else if t == text.len() {
            // Nothing is left, which only a separator can be.
            return pattern[p..].iter().all(|byte| matches!(byte, b'^' | b'*'));
        } else if pattern[p] == text[t] || (pattern[p] == b'^' && is_separator(text[t])) {
            p += 1;
            t += 1;
            continue;
        }
        match retry {
            Some((from, at)) if at < text.len() => {
                retry = Some((from, at + 1));
                (p, t) = (from, at + 1);
            }
            _ => return false,
        }
    }
}

/// Every extension's rules, shared with the network's threads.
#[derive(Default)]
pub struct Rules {
    /// By extension id, the ones that are ready. Replaced as a whole.
    active: RwLock<Arc<Vec<ExtensionRules>>>,
    /// How many extensions' rules are still being read. Requests wait for them, so that the first
    /// page is filtered too.
    loading: Mutex<usize>,
    loaded: Condvar,
    pages: Mutex<Pages>,
    /// Whether requests were blocked since this was last asked.
    has_blocked: AtomicBool,
    pub ad_blocker: OnceLock<Arc<AdBlocker>>,
    pub local_network: Arc<LocalNetwork>,
    /// For scripts that listen instead of having rules.
    pub web_requests: WebRequests,
    pub returns: Returns,
    /// Those whose files are served, by id, with or without rules.
    pub extensions: RwLock<HashMap<String, Arc<Extension>>>,
}

/// One extension's.
#[derive(Clone)]
pub struct ExtensionRules {
    extension: Arc<Extension>,
    /// By the ids in the manifest, those that are switched on.
    pub files: BTreeMap<String, Arc<RuleSet>>,
    /// Added by scripts.
    pub dynamic: Arc<RuleSet>,
    /// Added by scripts, until the browser closes.
    pub session: Arc<RuleSet>,
}

impl ExtensionRules {
    /// None while the extension does not have the permission for them.
    fn sets(&self) -> impl Iterator<Item = &RuleSet> {
        let sets = self.files.values().chain([&self.dynamic, &self.session]);
        let may_use = self.extension.may_call("declarativeNetRequest");
        sets.filter(move |_| may_use).map(Arc::as_ref)
    }
}

#[derive(Default)]
struct Pages {
    /// Those of extensions, which are not in a tab.
    background: HashSet<WebViewId>,
    tabs: HashMap<WebViewId, i64>,
    /// For pages with a rule that allows all of their requests: its extension and priority.
    allowed: HashMap<WebViewId, Vec<(String, u32)>>,
    /// How many requests each extension blocked for the page that is open now.
    blocked: HashMap<WebViewId, HashMap<String, u32>>,
}

struct Winner<'a> {
    rule: &'a Rule,
    details: Option<&'a Details>,
}

impl Rules {
    /// Starts with no rules. See `change`.
    pub fn add(&self, extension: Arc<Extension>) {
        let mut active = self.active.write().unwrap_or_else(PoisonError::into_inner);
        Arc::make_mut(&mut active).push(ExtensionRules {
            extension,
            files: BTreeMap::new(),
            dynamic: Arc::default(),
            session: Arc::default(),
        });
    }

    /// Does nothing if the extension is gone, or there is another version of it by now.
    pub fn change(&self, extension: &Arc<Extension>, change: impl FnOnce(&mut ExtensionRules)) {
        self.change_active(|active| {
            let mut active = active.iter_mut();
            if let Some(rules) = active.find(|rules| Arc::ptr_eq(&rules.extension, extension)) {
                change(rules);
            }
        });
    }

    pub fn remove(&self, extension_id: &str) {
        self.change_active(|active| active.retain(|rules| rules.extension.id != extension_id));
    }

    fn change_active(&self, change: impl FnOnce(&mut Vec<ExtensionRules>)) {
        let mut active = self.active.write().unwrap_or_else(PoisonError::into_inner);
        // Requests that are being checked go on with the old rules.
        change(Arc::make_mut(&mut active));
        let about_responses = active
            .iter()
            .any(|rules| rules.sets().any(|set| set.for_responses.is_some()));
        self.web_requests.set_watches_responses(about_responses);
    }

    pub fn count_from_files(&self, extension_id: &str) -> usize {
        self.active()
            .iter()
            .filter(|rules| rules.extension.id == extension_id)
            .flat_map(|rules| rules.files.values())
            .map(|set| set.len())
            .sum()
    }

    /// Requests wait from here until as many calls of `end_loading`.
    pub fn begin_loading(&self) {
        *lock(&self.loading) += 1;
    }

    pub fn end_loading(&self) {
        *lock(&self.loading) -= 1;
        self.loaded.notify_all();
    }

    pub fn set_tab(&self, webview: WebViewId, id: u64) {
        lock(&self.pages).tabs.insert(webview, id as i64);
    }

    pub fn is_background(&self, webview: WebViewId) -> bool {
        lock(&self.pages).background.contains(&webview)
    }

    pub fn set_background(&self, webview: WebViewId) {
        lock(&self.pages).background.insert(webview);
    }

    pub fn page_closed(&self, webview: WebViewId) {
        let mut pages = lock(&self.pages);
        pages.background.remove(&webview);
        pages.tabs.remove(&webview);
        pages.allowed.remove(&webview);
        pages.blocked.remove(&webview);
    }

    /// How many requests of a tab's page an extension has blocked.
    pub fn blocked(&self, webview: WebViewId, extension_id: &str) -> u32 {
        let pages = lock(&self.pages);
        let blocked = pages.blocked.get(&webview);
        blocked
            .and_then(|by_extension| by_extension.get(extension_id))
            .copied()
            .unwrap_or_default()
    }

    /// Whether `blocked` may have changed since this was last called.
    pub fn take_has_blocked(&self) -> bool {
        self.has_blocked.swap(false, Ordering::Relaxed)
    }

    fn active(&self) -> Arc<Vec<ExtensionRules>> {
        let mut loading = lock(&self.loading);
        while *loading > 0 {
            loading = self
                .loaded
                .wait(loading)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(loading);
        self.active
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Rules {
    /// None if no rules are for this request.
    fn facts(&self, request: &Request) -> Option<Facts> {
        // As in Chrome.
        if request.is_browsers_own {
            return None;
        }
        let url = request.current_url();
        if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") {
            return None;
        }
        // An extension's own requests are its own business.
        if let Origin::Origin(origin) = &request.origin
            && origin.scheme() == Some(SCHEME)
        {
            return None;
        }
        if self.active().is_empty() {
            return None;
        }
        let pages = lock(&self.pages);
        let tab = match request.target_webview_id {
            Some(id) if !pages.background.contains(&id) => {
                // 0 for a tab that no script knows yet.
                pages.tabs.get(&id).copied().unwrap_or_default()
            }
            _ => NO_TAB,
        };
        drop(pages);
        Some(Facts::new(request, url.as_url(), tab))
    }

    fn count_blocked(&self, webview: Option<WebViewId>, extension: &Extension) {
        if let Some(webview) = webview {
            *lock(&self.pages)
                .blocked
                .entry(webview)
                .or_default()
                .entry(extension.id.clone())
                .or_default() += 1;
            self.has_blocked.store(true, Ordering::Relaxed);
        }
    }

    /// Follows the rules that ask about the response's headers.
    fn check_response(&self, request: &Request, headers: &HeaderMap) -> Reply {
        let mut reply = Reply::default();
        let active = self.active();
        if !active
            .iter()
            .any(|rules| rules.sets().any(|set| set.for_responses.is_some()))
        {
            return reply;
        }
        let Some(facts) = self.facts(request) else {
            return reply;
        };
        let url = request.current_url();
        let mut header_changes = Vec::new();
        for rules in active.iter() {
            let extension = &rules.extension;
            let mut found: Vec<Winner> = Vec::new();
            for set in rules.sets().filter_map(|set| set.for_responses.as_ref()) {
                set.matches(&facts, &mut |rule, details| {
                    if details.is_some_and(|details| details.fits_response(headers)) {
                        found.push(Winner { rule, details });
                    }
                });
            }
            if found.is_empty() {
                continue;
            }
            // Rules that allow a request also do that here.
            let mut allowed = None;
            for set in rules.sets() {
                set.matches(&facts, &mut |rule, _| {
                    if matches!(rule.kind, Kind::Allow | Kind::AllowAllRequests) {
                        allowed = allowed.max(Some(rule.priority));
                    }
                });
            }
            if let Some(webview) = request
                .target_webview_id
                .filter(|_| facts.kind != MAIN_FRAME)
            {
                let pages = lock(&self.pages);
                for (id, priority) in pages.allowed.get(&webview).into_iter().flatten() {
                    if *id == extension.id {
                        allowed = allowed.max(Some(*priority));
                    }
                }
            }
            for winner in &found {
                if matches!(winner.rule.kind, Kind::Allow | Kind::AllowAllRequests) {
                    allowed = allowed.max(Some(winner.rule.priority));
                }
            }
            found.retain(|winner| Some(winner.rule.priority) > allowed);
            let decision = found
                .iter()
                .filter(|winner| winner.rule.kind != Kind::ModifyHeaders)
                .max_by_key(|winner| winner.order());
            match decision.map(|winner| (winner.rule.kind, winner.details)) {
                Some((Kind::Block, _)) => {
                    self.count_blocked(request.target_webview_id, extension);
                    reply.action = Action::Block;
                    return reply;
                }
                Some((Kind::Redirect, Some(details))) if extension.has_access_to(url.as_url()) => {
                    let target = details.redirect_target(&facts, extension);
                    if let Some(target) = target.filter(|target| target != url.as_url()) {
                        reply.action = Action::Redirect(ServoUrl::from_url(target));
                    }
                }
                _ => {}
            }
            if extension.has_access_to(url.as_url()) {
                found.retain(|winner| winner.rule.kind == Kind::ModifyHeaders);
                found.sort_by_key(|change| std::cmp::Reverse(change.rule.priority));
                let details = found.iter().filter_map(|change| change.details);
                header_changes.extend(details.flat_map(|d| d.response_headers.iter().cloned()));
            }
        }
        if !header_changes.is_empty() {
            let mut headers = headers.clone();
            change_headers(&mut headers, &header_changes);
            reply.headers = Some(headers);
        }
        reply
    }
}

impl RequestFilter for Rules {
    fn watch(&self, moment: Moment) -> Option<Wait> {
        let reply = match moment.headers {
            Some(headers) if moment.stage == Stage::HeadersReceived => {
                self.check_response(moment.request, headers)
            }
            _ => Reply::default(),
        };
        if !matches!(reply.action, Action::Continue) {
            return Some(Box::pin(async { reply }));
        }
        let Some(headers) = reply.headers else {
            return self.web_requests.watch(moment);
        };
        let wait = self.web_requests.watch(Moment {
            headers: Some(&headers),
            ..moment
        });
        Some(Box::pin(async {
            let mut reply = match wait {
                Some(wait) => wait.await,
                None => Reply::default(),
            };
            reply.headers.get_or_insert(headers);
            reply
        }))
    }

    fn check(&self, request: &Request) -> Verdict {
        if !self.local_network.may_ask(request) {
            return Verdict {
                action: Action::Block,
                ..Verdict::default()
            };
        }
        if is_return(request, |page, url| self.returns.catch(page, url)) {
            return Verdict {
                action: Action::Block,
                ..Verdict::default()
            };
        }
        if let Some(through) = self.way_for_extension(request) {
            return Verdict {
                action: Action::Substitute(through),
                ..Verdict::default()
            };
        }
        let mut verdict = self.check_for_extensions(request, true);
        // An extension may have a script to put in place of a tracker's, which is better than
        // nothing at all.
        if matches!(verdict.action, Action::Continue)
            && let Some(blocker) = self.ad_blocker.get()
        {
            verdict.action = match blocker.check(request) {
                Answer::Pass => Action::Continue,
                Answer::Block => Action::Block,
                Answer::Empty => Action::Empty,
            };
        }
        // An extension can send a request to another address, but not in place of a web page.
        if let Action::Redirect(url) = &verdict.action
            && !self.local_network.may_go(request, url.as_url())
        {
            verdict.action = Action::Block;
        }
        verdict
    }

    // The ad blocker lets every page through, so it need not know.
    fn check_early_page(&self, request: &Request) -> Verdict {
        if !self.local_network.may_ask(request)
            || is_return(request, |page, url| self.returns.is_return(page, url))
        {
            return Verdict {
                action: Action::Block,
                ..Verdict::default()
            };
        }
        self.check_for_extensions(request, false)
    }

    fn check_addresses(&self, host: &str, addresses: &mut Vec<SocketAddr>) {
        self.local_network.check_addresses(host, addresses);
    }

    fn may_keep(&self, host: &str) -> bool {
        self.local_network.may_keep(host)
    }

    fn check_kept(&self, host: &str) -> bool {
        self.local_network.check_kept(host)
    }
}

impl Rules {
    /// An extension's own pages can read from the sites that it has permission for. This is the
    /// address that such a request goes through, see `protocol.rs`. What other sites answer follows
    /// the usual rules between sites.
    fn way_for_extension(&self, request: &Request) -> Option<ServoUrl> {
        let Origin::Origin(origin) = &request.origin else {
            return None;
        };
        let is_for_script = request.destination == Destination::None
            && matches!(request.mode, RequestMode::CorsMode | RequestMode::NoCors);
        let id = origin.host().filter(|_| is_for_script && origin.scheme() == Some(SCHEME))?;
        let id = id.to_string();
        let url = request.current_url();
        let extensions = self.extensions.read();
        let extensions = extensions.unwrap_or_else(PoisonError::into_inner);
        may_fetch(extensions.get(&id)?, &url).then(|| way_through(&id, &url))
    }

    /// Nothing is noted about the tab if `is_opened` is false.
    fn check_for_extensions(&self, request: &Request, is_opened: bool) -> Verdict {
        let Some(facts) = self.facts(request) else {
            return Verdict::default();
        };
        let active = self.active();
        let url = request.current_url();
        let webview = request.target_webview_id;
        let is_page = facts.kind == MAIN_FRAME;
        if is_page
            && is_opened
            && let Some(webview) = webview
        {
            let mut pages = lock(&self.pages);
            pages.allowed.remove(&webview);
            pages.blocked.remove(&webview);
        }

        let mut verdict = Verdict::default();
        let mut header_changes = Vec::new();
        for rules in active.iter() {
            let extension = &rules.extension;
            let mut winner: Option<Winner> = None;
            let mut changes: Vec<Winner> = Vec::new();
            for set in rules.sets() {
                set.matches(&facts, &mut |rule, details| {
                    let new = Winner { rule, details };
                    if rule.kind == Kind::ModifyHeaders {
                        changes.push(new);
                    } else if winner.as_ref().is_none_or(|old| old.order() < new.order()) {
                        winner = Some(new);
                    }
                });
            }
            let allowed_priority = webview.filter(|_| !is_page).and_then(|webview| {
                let pages = lock(&self.pages);
                let mut allowed = pages.allowed.get(&webview)?.iter();
                Some(allowed.find(|(id, _)| *id == extension.id)?.1)
            });
            if allowed_priority.is_some_and(|p| {
                winner
                    .as_ref()
                    .is_none_or(|winner| winner.rule.priority <= p)
            }) {
                winner = None;
                changes.retain(|change| Some(change.rule.priority) > allowed_priority);
            }
            if let Some(winner) = &winner {
                match winner.rule.kind {
                    Kind::Allow | Kind::AllowAllRequests => {
                        changes.retain(|change| change.rule.priority > winner.rule.priority);
                        if winner.rule.kind == Kind::AllowAllRequests
                            && is_page
                            && is_opened
                            && let Some(webview) = webview
                        {
                            lock(&self.pages)
                                .allowed
                                .entry(webview)
                                .or_default()
                                .push((extension.id.clone(), winner.rule.priority));
                        }
                    }
                    Kind::Block => {
                        self.count_blocked(webview.filter(|_| is_opened), extension);
                        verdict.action = Action::Block;
                        return verdict;
                    }
                    Kind::UpgradeScheme => {
                        let mut url = url.as_url().clone();
                        let scheme = if url.scheme() == "ws" { "wss" } else { "https" };
                        if matches!(url.scheme(), "http" | "ws") && url.set_scheme(scheme).is_ok() {
                            verdict.action = Action::Redirect(ServoUrl::from_url(url));
                        }
                    }
                    Kind::Redirect if extension.has_access_to(url.as_url()) => {
                        let target = winner
                            .details
                            .and_then(|details| details.redirect_target(&facts, extension));
                        if let Some(target) = target.filter(|target| target != url.as_url()) {
                            let is_document = facts.kind & (MAIN_FRAME | SUB_FRAME) != 0;
                            let is_file = target.scheme() == SCHEME;
                            let target = ServoUrl::from_url(target);
                            verdict.action = if is_file && !is_document {
                                Action::Substitute(target)
                            } else {
                                Action::Redirect(target)
                            };
                        }
                    }
                    Kind::Redirect | Kind::ModifyHeaders => {}
                }
            }
            if extension.has_access_to(url.as_url()) {
                changes.sort_by_key(|change| std::cmp::Reverse(change.rule.priority));
                header_changes.extend(
                    changes
                        .iter()
                        .filter_map(|change| change.details)
                        .flat_map(|details| details.response_headers.iter().cloned()),
                );
            }
        }
        if !header_changes.is_empty() {
            verdict.headers = Some(Box::new(move |headers| {
                change_headers(headers, &header_changes)
            }));
        }
        verdict
    }
}

impl Winner<'_> {
    fn order(&self) -> (u32, Kind) {
        (self.rule.priority, self.rule.kind)
    }
}

impl Details {
    fn redirect_target(&self, facts: &Facts, extension: &Extension) -> Option<Url> {
        let redirect = self.redirect.as_ref()?;
        let target = if let Some(path) = &redirect.extension_path {
            extension.url(path)?
        } else if let Some(url) = &redirect.url {
            Url::parse(url).ok()?
        } else if let Some(substitution) = &redirect.regex_substitution {
            let captures = self.regex.as_ref()?.get()?.captures(facts.url.as_bytes())?;
            Url::parse(&substitute(&facts.url, &captures, substitution)).ok()?
        } else {
            redirect
                .transform
                .as_ref()?
                .apply(Url::parse(&facts.url).ok()?)?
        };
        let is_allowed = matches!(target.scheme(), "http" | "https" | "ws" | "wss" | "data")
            || (target.scheme() == super::protocol::SCHEME
                && target.host_str() == Some(&extension.id));
        is_allowed.then_some(target)
    }
}

/// Replaces the part of the text that matched, with `\1` for a group in the substitution.
fn substitute(text: &str, captures: &Captures, substitution: &str) -> String {
    let mut output = String::new();
    let mut characters = substitution.chars();
    while let Some(character) = characters.next() {
        match (character, characters.clone().next()) {
            ('\\', Some(next)) => {
                characters.next();
                match next.to_digit(10) {
                    Some(group) => {
                        output += captures
                            .get(group as usize)
                            .and_then(|group| std::str::from_utf8(group.as_bytes()).ok())
                            .unwrap_or_default();
                    }
                    None => output.push(next),
                }
            }
            _ => output.push(character),
        }
    }
    let matched = captures.get(0).map_or(0..0, |matched| matched.range());
    let before = text.get(..matched.start).unwrap_or_default();
    let after = text.get(matched.end..).unwrap_or_default();
    format!("{before}{output}{after}")
}

impl Transform {
    fn apply(&self, mut url: Url) -> Option<Url> {
        if let Some(scheme) = &self.scheme {
            url.set_scheme(scheme).ok()?;
        }
        if let Some(username) = &self.username {
            url.set_username(username).ok()?;
        }
        if let Some(password) = &self.password {
            url.set_password(Some(password).filter(|p| !p.is_empty()).map(String::as_str))
                .ok()?;
        }
        if let Some(host) = &self.host {
            url.set_host(Some(host)).ok()?;
        }
        if let Some(port) = &self.port {
            url.set_port(port.parse().ok()).ok()?;
        }
        if let Some(path) = &self.path {
            url.set_path(path);
        }
        let after = |text: &str, sign: char| {
            let text = text.strip_prefix(sign).unwrap_or(text);
            (!text.is_empty()).then(|| text.to_owned())
        };
        if let Some(query) = &self.query {
            url.set_query(after(query, '?').as_deref());
        }
        if let Some(fragment) = &self.fragment {
            url.set_fragment(after(fragment, '#').as_deref());
        }
        if let Some(change) = &self.query_transform {
            change.apply(&mut url);
        }
        Some(url)
    }
}

impl QueryTransform {
    /// Keeps the other parameters exactly as they are.
    fn apply(&self, url: &mut Url) {
        let mut to_add: Vec<_> = self.add_or_replace_params.iter().collect();
        let mut parts: Vec<String> = Vec::new();
        for part in url.query().unwrap_or_default().split('&') {
            let key = part.split('=').next().unwrap_or_default();
            let (key, _) = url::form_urlencoded::parse(key.as_bytes())
                .next()
                .unwrap_or_default();
            if part.is_empty() || self.remove_params.iter().any(|removed| *removed == key) {
                continue;
            }
            match to_add.iter().position(|parameter| parameter.key == key) {
                Some(index) => parts.push(to_add.remove(index).encode()),
                None => parts.push(part.to_owned()),
            }
        }
        parts.extend(
            to_add
                .iter()
                .filter(|parameter| !parameter.replace_only)
                .map(|parameter| parameter.encode()),
        );
        let query = parts.join("&");
        url.set_query((!query.is_empty()).then_some(&query));
    }
}

impl Parameter {
    fn encode(&self) -> String {
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair(&self.key, &self.value)
            .finish()
    }
}

fn change_headers(headers: &mut HeaderMap, changes: &[HeaderChange]) {
    for change in changes {
        let Ok(name) = HeaderName::try_from(change.header.as_str()) else {
            continue;
        };
        let value = change.value.as_deref().unwrap_or_default();
        match (change.operation.as_str(), HeaderValue::from_str(value)) {
            ("remove", _) => {
                headers.remove(name);
            }
            ("set", Ok(value)) => {
                headers.insert(name, value);
            }
            ("append", Ok(value)) => {
                headers.append(name, value);
            }
            _ => {}
        }
    }
}

/// Whether this is a tab's own page, and `check` says that it leads back to an extension.
fn is_return(request: &Request, check: impl FnOnce(WebViewId, &Url) -> bool) -> bool {
    request.destination == Destination::Document
        && (request.target_webview_id)
            .is_some_and(|page| check(page, request.current_url().as_url()))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The ids of the rules that apply to a script.
    fn matches(rules: Value, url: &str, initiator: &str) -> Vec<u32> {
        let (set, left_out) = {
            let texts: Vec<_> = rules
                .as_array()
                .unwrap()
                .iter()
                .map(Value::to_string)
                .collect();
            RuleSet::from_texts(texts.iter().map(String::as_str)).unwrap()
        };
        assert_eq!(left_out, 0);
        // The same after a stay in a file.
        let bytes = set.to_bytes().unwrap();
        assert!(RuleSet::from_bytes(&bytes[..bytes.len() - 1]).is_none());
        let set = RuleSet::from_bytes(&bytes).unwrap();
        let script = bits(&RESOURCE_TYPES, &["script"]);
        let facts = Facts::of(&Url::parse(url).unwrap(), Some(initiator), script, 4, 1);
        let mut ids = Vec::new();
        set.matches(&facts, &mut |rule, _| ids.push(rule.id));
        ids.sort_unstable();
        ids
    }

    fn is_match(filter: &str, url: &str) -> bool {
        let rules = json!([{ "id": 1, "action": { "type": "block" }, "condition": { "urlFilter": filter } }]);
        !matches(rules, url, "site.com").is_empty()
    }

    #[test]
    fn response_headers() {
        let rule = json!({
            "id": 1,
            "action": { "type": "redirect", "redirect": { "regexSubstitution": "https://b.com/#\\0" } },
            "condition": {
                "regexFilter": "^.*\\.css$",
                "responseHeaders": [{ "header": "Content-Type", "values": ["text/*"], "excludedValues": null }],
                "excludedResponseHeaders": [{ "header": "x-no" }, { "header": "content-type", "values": ["text/htm?"] }],
            },
        });
        let (set, left_out) = RuleSet::from_texts([rule.to_string().as_str()].into_iter()).unwrap();
        assert_eq!((set.len(), left_out), (1, 0));
        let set = RuleSet::from_bytes(&set.to_bytes().unwrap()).unwrap();
        let url = Url::parse("https://a.com/x.css").unwrap();
        let facts = Facts::of(&url, None, 8, 4, 1);
        // The request alone does not say.
        set.matches(&facts, &mut |_, _| panic!("this waits for the response"));
        let fits = |headers: &[(&'static str, &'static str)]| {
            let headers = headers.iter().map(|(name, value)| {
                (
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            });
            let headers: HeaderMap = headers.collect();
            let mut fits = false;
            let set = set.for_responses.as_ref().unwrap();
            set.matches(&facts, &mut |_, details| {
                fits = details.unwrap().fits_response(&headers)
            });
            fits
        };
        assert!(fits(&[("content-type", "Text/CSS")]));
        assert!(!fits(&[("content-type", "image/png")]));
        assert!(!fits(&[("content-type", "text/html")]));
        assert!(!fits(&[("content-type", "text/css"), ("x-no", "")]));
        assert!(!fits(&[]));
    }

    #[test]
    fn patterns() {
        let url = "https://ads.example.com/Banner/ad_1.js?x=1";
        for filter in [
            "",
            "*",
            "banner",
            "/banner/",
            "||example.com^",
            "||ads.example.com/",
            "|https://ads.",
            "x=1|",
            "ad_1.js",
            "||example.com*x=1",
            "^banner^",
            "x=1^",
            "/banner/*.js?",
            "||ads.example.com^*/ad_",
        ] {
            assert!(is_match(filter, url), "{filter}");
        }
        for filter in [
            "||ple.com^",
            "||banner",
            "|http://ads",
            "x=|",
            "banner^ad^",
            "||example.org^",
            "/banner/*.css",
            "||example.com.evil",
        ] {
            assert!(!is_match(filter, url), "{filter}");
        }
    }

    #[test]
    fn conditions() {
        let rules = json!([
            { "id": 1, "action": { "type": "block" }, "condition": { "requestDomains": ["ads.com", "b.com"] } },
            { "id": 2, "action": { "type": "block" }, "condition": { "initiatorDomains": ["site.com"] } },
            { "id": 3, "action": { "type": "block" }, "condition": { "urlFilter": "ads", "excludedInitiatorDomains": ["site.com"] } },
            { "id": 4, "action": { "type": "block" }, "condition": { "resourceTypes": ["image"] } },
            { "id": 5, "action": { "type": "block" }, "condition": { "domainType": "thirdParty" } },
            { "id": 6, "action": { "type": "block" }, "condition": { "domainType": "firstParty" } },
            { "id": 7, "action": { "type": "block" }, "condition": { "requestMethods": ["post"] } },
            { "id": 8, "action": { "type": "block" }, "condition": { "regexFilter": "^https?://x\\.ads\\.com/\\d+$" } },
        ]);
        assert_eq!(
            matches(rules.clone(), "https://x.ads.com/12", "www.site.com"),
            [1, 2, 5, 8]
        );
        assert_eq!(matches(rules, "https://x.ads.com/a", "ads.com"), [1, 3, 6]);
    }

    #[test]
    fn redirects() {
        let transform: Transform = serde_json::from_value(json!({ "queryTransform": {
            "removeParams": ["utm_source"],
            "addOrReplaceParams": [{ "key": "a", "value": "2 3" }, { "key": "z", "value": "", "replaceOnly": true }],
        } }))
        .unwrap();
        let url = Url::parse("https://a.com/?b=%20x&utm_source=1&a=1").unwrap();
        assert_eq!(
            transform.apply(url).unwrap().as_str(),
            "https://a.com/?b=%20x&a=2+3"
        );

        let regex = Regex::new("^https://a\\.com/(.*)$").unwrap();
        let text = "https://a.com/page";
        let captures = regex.captures(text.as_bytes()).unwrap();
        assert_eq!(
            substitute(text, &captures, "https://b.com/\\1#\\0"),
            "https://b.com/page#https://a.com/page"
        );
    }

    #[test]
    fn required_texts() {
        for (pattern, required) in [
            (
                r"^[^:]+:\/\/([^:/]+\.)?TrustKiwi\.com\/zn\/.*",
                "trustkiwi.com/zn/",
            ),
            (r"^.*\/\?usid=.*?&utid=.*", "/?usid="),
            (r"(?i)^https?://a", "http"),
            (r"^https?://abc+d{2}efghijk?", "://abc"),
            (r"a|bcd", ""),
            (r"ab(cd|ef)g", "ab"),
            (r"[]a]bc[\]x]", "bc"),
            (r"(?x)a b c", ""),
            (r"\x41bc", ""),
        ] {
            assert_eq!(required_text(pattern), required, "{pattern}");
            assert!(regex(pattern, true).is_ok(), "{pattern}");
        }
    }
}
