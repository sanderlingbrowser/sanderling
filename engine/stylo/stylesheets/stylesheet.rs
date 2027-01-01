/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::FxHashMap;
use crate::context::QuirksMode;
use crate::derives::*;
use crate::device::Device;
use crate::error_reporting::{ContextualParseError, ParseErrorReporter};
use crate::media_queries::MediaList;
use crate::parser::ParserContext;
use crate::shared_lock::{DeepCloneWithLock, Locked};
use crate::shared_lock::{SharedRwLock, SharedRwLockReadGuard};
use crate::stylesheets::loader::StylesheetLoader;
use crate::stylesheets::rule_parser::{State, TopLevelRuleParser};
use crate::stylesheets::rules_iterator::{EffectiveRules, EffectiveRulesIterator};
use crate::stylesheets::rules_iterator::{NestedRuleIterationCondition, RulesIterator};
use crate::stylesheets::{
    CssRule, CssRules, CustomMediaEvaluator, CustomMediaMap, Origin, UrlExtraData,
};
use crate::use_counters::UseCounters;
use crate::{Namespace, Prefix};
use cssparser::{Parser, StyleSheetParser};
#[cfg(feature = "gecko")]
use malloc_size_of::{MallocSizeOfOps, MallocUnconditionalShallowSizeOf};
use rayon::prelude::*;
use servo_arc::Arc;
use smallvec::SmallVec;
use std::borrow::Cow;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, Ordering};
use style_traits::ParsingMode;

use super::scope_rule::ImplicitScopeRoot;

/// A set of namespaces applying to a given stylesheet.
///
/// The namespace id is used in gecko
#[derive(Clone, Debug, Default, MallocSizeOf)]
#[allow(missing_docs)]
pub struct Namespaces {
    pub default: Option<Namespace>,
    pub prefixes: FxHashMap<Prefix, Namespace>,
}

/// The contents of a given stylesheet. This effectively maps to a
/// StyleSheetInner in Gecko.
#[derive(Debug)]
pub struct StylesheetContents {
    /// List of rules in the order they were found (important for
    /// cascading order)
    pub rules: Arc<Locked<CssRules>>,
    /// The origin of this stylesheet.
    pub origin: Origin,
    /// The url data this stylesheet should use.
    pub url_data: UrlExtraData,
    /// The namespaces that apply to this stylesheet.
    pub namespaces: Namespaces,
    /// The quirks mode of this stylesheet.
    pub quirks_mode: QuirksMode,
    /// This stylesheet's source map URL.
    pub source_map_url: Option<String>,
    /// This stylesheet's source URL.
    pub source_url: Option<String>,
    /// The use counters of the original stylesheet.
    pub use_counters: UseCounters,

    /// We don't want to allow construction outside of this file, to guarantee
    /// that all contents are created with Arc<>.
    _forbid_construction: (),
}

impl StylesheetContents {
    /// Parse a given CSS string, with a given url-data, origin, and
    /// quirks mode.
    pub fn from_str(
        css: &str,
        url_data: UrlExtraData,
        origin: Origin,
        shared_lock: &SharedRwLock,
        stylesheet_loader: Option<&dyn StylesheetLoader>,
        error_reporter: Option<&dyn ParseErrorReporter>,
        quirks_mode: QuirksMode,
        allow_import_rules: AllowImportRules,
        sanitization_data: Option<&mut SanitizationData>,
    ) -> Arc<Self> {
        let use_counters = UseCounters::default();
        let (namespaces, rules, source_map_url, source_url) = Stylesheet::parse_rules(
            css,
            &url_data,
            origin,
            shared_lock,
            stylesheet_loader,
            error_reporter,
            quirks_mode,
            Some(&use_counters),
            allow_import_rules,
            sanitization_data,
        );

        Arc::new(Self {
            rules: CssRules::new(rules, shared_lock),
            origin,
            url_data,
            namespaces,
            quirks_mode,
            source_map_url,
            source_url,
            use_counters,
            _forbid_construction: (),
        })
    }

    /// Creates a new StylesheetContents with the specified pre-parsed rules,
    /// origin, URL data, and quirks mode.
    ///
    /// Since the rules have already been parsed, and the intention is that
    /// this function is used for read only User Agent style sheets, an empty
    /// namespace map is used, and the source map and source URLs are set to
    /// None.
    ///
    /// An empty namespace map should be fine, as it is only used for parsing,
    /// not serialization of existing selectors.  Since UA sheets are read only,
    /// we should never need the namespace map.
    pub fn from_shared_data(
        rules: Arc<Locked<CssRules>>,
        origin: Origin,
        url_data: UrlExtraData,
        quirks_mode: QuirksMode,
    ) -> Arc<Self> {
        debug_assert!(rules.is_static());
        Arc::new(Self {
            rules,
            origin,
            url_data,
            namespaces: Namespaces::default(),
            quirks_mode,
            source_map_url: None,
            source_url: None,
            use_counters: UseCounters::default(),
            _forbid_construction: (),
        })
    }

    /// Returns a reference to the list of rules.
    #[inline]
    pub fn rules<'a, 'b: 'a>(&'a self, guard: &'b SharedRwLockReadGuard) -> &'a [CssRule] {
        &self.rules.read_with(guard).0
    }

    /// Measure heap usage.
    #[cfg(feature = "gecko")]
    pub fn size_of(&self, guard: &SharedRwLockReadGuard, ops: &mut MallocSizeOfOps) -> usize {
        if self.rules.is_static() {
            return 0;
        }
        // Measurement of other fields may be added later.
        self.rules.unconditional_shallow_size_of(ops)
            + self.rules.read_with(guard).size_of(guard, ops)
    }

    /// Return an iterator using the condition `C`.
    #[inline]
    pub fn iter_rules<'a, 'b, C, CMM>(
        &'a self,
        device: &'a Device,
        custom_media: CMM,
        guard: &'a SharedRwLockReadGuard<'b>,
    ) -> RulesIterator<'a, 'b, C, CMM>
    where
        C: NestedRuleIterationCondition,
        CMM: Deref<Target = CustomMediaMap>,
    {
        RulesIterator::new(
            device,
            self.quirks_mode,
            custom_media,
            guard,
            self.rules(guard).iter(),
        )
    }

    /// Return an iterator over the effective rules within the style-sheet, as
    /// according to the supplied `Device`.
    #[inline]
    pub fn effective_rules<'a, 'b, CMM: Deref<Target = CustomMediaMap>>(
        &'a self,
        device: &'a Device,
        custom_media: CMM,
        guard: &'a SharedRwLockReadGuard<'b>,
    ) -> EffectiveRulesIterator<'a, 'b, CMM> {
        self.iter_rules::<EffectiveRules, CMM>(device, custom_media, guard)
    }

    /// Perform a deep clone, of this stylesheet, with an explicit URL data if needed.
    pub fn deep_clone(
        &self,
        lock: &SharedRwLock,
        url_data: Option<&UrlExtraData>,
        guard: &SharedRwLockReadGuard,
    ) -> Arc<Self> {
        // Make a deep clone of the rules, using the new lock.
        let rules = self
            .rules
            .read_with(guard)
            .deep_clone_with_lock(lock, guard);

        let url_data = url_data.cloned().unwrap_or_else(|| self.url_data.clone());

        Arc::new(Self {
            rules: Arc::new(lock.wrap(rules)),
            quirks_mode: self.quirks_mode,
            origin: self.origin,
            url_data,
            namespaces: self.namespaces.clone(),
            source_map_url: self.source_map_url.clone(),
            source_url: self.source_url.clone(),
            use_counters: self.use_counters.clone(),
            _forbid_construction: (),
        })
    }
}

/// The structure servo uses to represent a stylesheet.
#[derive(Debug)]
pub struct Stylesheet {
    /// The contents of this stylesheet.
    pub contents: Locked<Arc<StylesheetContents>>,
    /// The lock used for objects inside this stylesheet
    pub shared_lock: SharedRwLock,
    /// List of media associated with the Stylesheet.
    pub media: Arc<Locked<MediaList>>,
    /// Whether this stylesheet should be disabled.
    pub disabled: AtomicBool,
}

/// A trait to represent a given stylesheet in a document.
pub trait StylesheetInDocument: ::std::fmt::Debug {
    /// Get whether this stylesheet is enabled.
    fn enabled(&self) -> bool;

    /// Get the media associated with this stylesheet.
    fn media<'a>(&'a self, guard: &'a SharedRwLockReadGuard) -> Option<&'a MediaList>;

    /// Returns a reference to the contents of the stylesheet.
    fn contents<'a>(&'a self, guard: &'a SharedRwLockReadGuard) -> &'a StylesheetContents;

    /// Returns whether the style-sheet applies for the current device.
    fn is_effective_for_device(
        &self,
        device: &Device,
        custom_media: &CustomMediaMap,
        guard: &SharedRwLockReadGuard,
    ) -> bool {
        let media = match self.media(guard) {
            Some(m) => m,
            None => return true,
        };
        media.evaluate(
            device,
            self.contents(guard).quirks_mode,
            &mut CustomMediaEvaluator::new(custom_media, guard),
        )
    }

    /// Return the implicit scope root for this stylesheet, if one exists.
    fn implicit_scope_root(&self) -> Option<ImplicitScopeRoot>;
}

impl StylesheetInDocument for Stylesheet {
    fn media<'a>(&'a self, guard: &'a SharedRwLockReadGuard) -> Option<&'a MediaList> {
        Some(self.media.read_with(guard))
    }

    fn enabled(&self) -> bool {
        !self.disabled()
    }

    #[inline]
    fn contents<'a>(&'a self, guard: &'a SharedRwLockReadGuard) -> &'a StylesheetContents {
        self.contents.read_with(guard)
    }

    fn implicit_scope_root(&self) -> Option<ImplicitScopeRoot> {
        None
    }
}

/// A simple wrapper over an `Arc<Stylesheet>`, with pointer comparison, and
/// suitable for its use in a `StylesheetSet`.
#[derive(Clone, Debug, MallocSizeOf)]
pub struct DocumentStyleSheet(
    #[ignore_malloc_size_of = "Arc"] pub Arc<Stylesheet>,
    /// Sanderling: the root of `@scope` rules without a selector, if it isn't the document element.
    pub Option<ImplicitScopeRoot>,
);

impl PartialEq for DocumentStyleSheet {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl StylesheetInDocument for DocumentStyleSheet {
    fn media<'a>(&'a self, guard: &'a SharedRwLockReadGuard) -> Option<&'a MediaList> {
        self.0.media(guard)
    }

    fn enabled(&self) -> bool {
        self.0.enabled()
    }

    #[inline]
    fn contents<'a>(&'a self, guard: &'a SharedRwLockReadGuard) -> &'a StylesheetContents {
        self.0.contents(guard)
    }

    fn implicit_scope_root(&self) -> Option<ImplicitScopeRoot> {
        self.1
    }
}

/// The kind of sanitization to use when parsing a stylesheet.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SanitizationKind {
    /// Perform no sanitization.
    None,
    /// Allow only @font-face, style rules, and @namespace.
    Standard,
    /// Allow everything but conditional rules.
    NoConditionalRules,
}

/// Whether @import rules are allowed.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AllowImportRules {
    /// @import rules will be parsed.
    Yes,
    /// @import rules will not be parsed.
    No,
}

impl SanitizationKind {
    fn allows(self, rule: &CssRule, guard: &SharedRwLockReadGuard) -> bool {
        if !self.allows_self(rule) {
            return false;
        }
        for child in rule.children(guard) {
            if !self.allows(child, guard) {
                return false;
            }
        }
        true
    }

    fn allows_self(self, rule: &CssRule) -> bool {
        debug_assert_ne!(self, SanitizationKind::None);
        // NOTE(emilio): If this becomes more complex (not filtering just by
        // top-level rules), we should thread all the data through nested rules
        // and such. But this doesn't seem necessary at the moment.
        let is_standard = matches!(self, SanitizationKind::Standard);
        match *rule {
            CssRule::Document(..) |
            CssRule::Media(..) |
            CssRule::CustomMedia(..) |
            CssRule::Supports(..) |
            CssRule::Import(..) |
            CssRule::Container(..) |
            // TODO(emilio): Perhaps Layer should not be always sanitized? But
            // we sanitize @media and co, so this seems safer for now.
            CssRule::LayerStatement(..) |
            CssRule::LayerBlock(..) |
            // TODO(dshin): Same comment as Layer applies - shouldn't give away
            // something like display size - erring on the side of "safe" for now.
            CssRule::Scope(..) |
            CssRule::StartingStyle(..) |
            CssRule::AppearanceBase(..) => false,

            CssRule::FontFace(..) |
            CssRule::Namespace(..) |
            CssRule::Style(..) |
            CssRule::NestedDeclarations(..) |
            CssRule::PositionTry(..) => true,

            CssRule::Keyframes(..) |
            CssRule::Page(..) |
            CssRule::Margin(..) |
            CssRule::Property(..) |
            CssRule::FontFeatureValues(..) |
            CssRule::FontPaletteValues(..) |
            CssRule::CounterStyle(..) |
            CssRule::ViewTransition(..) => !is_standard,
        }
    }
}

/// A struct to hold the data relevant to style sheet sanitization.
#[derive(Debug)]
pub struct SanitizationData {
    kind: SanitizationKind,
    output: String,
}

impl SanitizationData {
    /// Create a new input for sanitization.
    #[inline]
    pub fn new(kind: SanitizationKind) -> Option<Self> {
        if matches!(kind, SanitizationKind::None) {
            return None;
        }
        Some(Self {
            kind,
            output: String::new(),
        })
    }

    /// Take the sanitized output.
    #[inline]
    pub fn take(self) -> String {
        self.output
    }
}

/// Sanderling: minimum stylesheet size (in bytes) to attempt parallel chunked CSS parsing.
const PARALLEL_PARSE_MIN_BYTES: usize = 16 * 1024;
/// Sanderling: minimum remaining body slice (after `@import`/`@namespace` preamble) to split.
const PARALLEL_PARSE_MIN_REMAINING_BYTES: usize = 12 * 1024;
/// Sanderling: target minimum chunk size (in bytes) per worker task.
const PARALLEL_PARSE_TARGET_CHUNK_BYTES: usize = 8 * 1024;
/// Sanderling: cap parallel CSS chunks to avoid excessive overhead on many-core machines.
const PARALLEL_PARSE_MAX_CHUNKS: usize = 8;

#[inline]
fn is_css_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

#[inline]
fn is_css_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80
}

/// Sanderling: advance past a CSS backslash escape sequence per CSS Syntax Level 3 §4.3.7.
#[inline]
fn skip_css_escape(bytes: &[u8], backslash_pos: usize) -> usize {
    let len = bytes.len();
    let mut i = backslash_pos + 1;
    if i >= len {
        return len;
    }
    let next = bytes[i];
    if matches!(next, b'\n' | b'\r' | b'\x0c') {
        return i;
    }
    if next.is_ascii_hexdigit() {
        let hex_end = (i + 6).min(len);
        while i < hex_end && bytes[i].is_ascii_hexdigit() {
            i += 1;
        }
        if i < len {
            match bytes[i] {
                b' ' | b'\t' | b'\n' | b'\x0c' => i += 1,
                b'\r' => {
                    i += 1;
                    if i < len && bytes[i] == b'\n' {
                        i += 1;
                    }
                },
                _ => {},
            }
        }
        i
    } else {
        i += 1;
        while i < len && (bytes[i] & 0b1100_0000) == 0b1000_0000 {
            i += 1;
        }
        i
    }
}

/// Sanderling: spec-accurate single-pass byte scanner that finds safe top-level CSS rule
/// boundaries in `State::Body` and splits `css` into up to `desired_chunks` contiguous slices.
/// Recovers from `<bad-url-token>` in unquoted `url(...)` (e.g., inline SVG data URIs),
/// unclosed `(`/`[` before `}`, and stray top-level `}` per CSS Syntax Level 3 error recovery.
/// Returns `None` on unclosed blocks/strings/URLs, bad strings, or when fewer than 2 chunks
/// result, falling back to sequential parsing.
fn find_top_level_css_chunks<'a>(
    css: &'a str,
    desired_chunks: usize,
) -> Option<SmallVec<[&'a str; PARALLEL_PARSE_MAX_CHUNKS]>> {
    if desired_chunks < 2 {
        return None;
    }

    let bytes = css.as_bytes();
    let len = bytes.len();
    let target_size = len / desired_chunks;
    let min_tail = PARALLEL_PARSE_TARGET_CHUNK_BYTES / 2;

    let mut splits: SmallVec<[usize; PARALLEL_PARSE_MAX_CHUNKS]> = SmallVec::new();
    let mut next_target = target_size;
    let mut stack: SmallVec<[u8; 32]> = SmallVec::new();
    let mut rule_started = false;
    let mut is_at_rule = false;
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];

        // Comments: `/* ... */` (escapes are not processed inside comments).
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut closed = false;
            while i + 1 < len {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                break;
            }
            continue;
        }

        // Strings: `"..."` or `'...'` (with backslash escapes and escaped newlines).
        if b == b'"' || b == b'\'' {
            if stack.is_empty() && !rule_started {
                rule_started = true;
                is_at_rule = false;
            }
            let quote = b;
            i += 1;
            let mut closed = false;
            while i < len {
                let sb = bytes[i];
                if sb == quote {
                    i += 1;
                    closed = true;
                    break;
                } else if sb == b'\\' {
                    i += 1;
                    if i < len {
                        if bytes[i] == b'\r' && i + 1 < len && bytes[i + 1] == b'\n' {
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                } else if matches!(sb, b'\n' | b'\r' | b'\x0c') {
                    // `<bad-string-token>`: fall back to sequential parser.
                    return None;
                } else {
                    i += 1;
                }
            }
            if !closed {
                return None;
            }
            continue;
        }

        // Backslash escapes outside strings/comments (e.g. Tailwind `.\[a\:b\]`).
        if b == b'\\' {
            if stack.is_empty() && !rule_started {
                rule_started = true;
                is_at_rule = false;
            }
            i = skip_css_escape(bytes, i);
            continue;
        }

        // Top-level whitespace and HTML comment delimiters (`<!--` / `-->`).
        if stack.is_empty() {
            if is_css_whitespace(b) {
                i += 1;
                continue;
            }
            if !rule_started {
                if b == b'<' && i + 4 <= len && &bytes[i..i + 4] == b"<!--" {
                    i += 4;
                    continue;
                }
                if b == b'-' && i + 3 <= len && &bytes[i..i + 3] == b"-->" {
                    i += 3;
                    continue;
                }
            }
        }

        // Unquoted `url(...)` tokens per CSS Syntax Level 3 §4.3.6 (where `/*` is not a comment
        // and `{`/`}` are literal URL bytes, not block delimiters).
        if (b == b'u' || b == b'U')
            && i + 4 <= len
            && bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
            && (i == 0 || !is_css_ident_byte(bytes[i - 1]))
        {
            if stack.is_empty() && !rule_started {
                rule_started = true;
                is_at_rule = false;
            }
            i += 4;
            while i < len && is_css_whitespace(bytes[i]) {
                i += 1;
            }
            if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                stack.push(b')');
            } else {
                // Sanderling: consume both valid unquoted `<url-token>` and CSS Syntax Level 3
                // §4.3.14 `<bad-url-token>` remnants (e.g., unquoted inline SVG data URIs with
                // `"`, `'`, or `(`) up to the closing unescaped `)`, handling valid `\` escapes.
                let mut closed = false;
                while i < len {
                    let ub = bytes[i];
                    if ub == b')' {
                        i += 1;
                        closed = true;
                        break;
                    } else if ub == b'\\' {
                        if i + 1 < len && matches!(bytes[i + 1], b'\n' | b'\r' | b'\x0c') {
                            // Invalid escape enters `<bad-url-token>` recovery; consume `\` as a
                            // plain byte and keep scanning for the closing `)`.
                            i += 1;
                        } else {
                            i = skip_css_escape(bytes, i);
                        }
                    } else {
                        i += 1;
                    }
                }
                if !closed {
                    return None;
                }
            }
            continue;
        }

        if stack.is_empty() && !rule_started {
            rule_started = true;
            is_at_rule = b == b'@';
        }

        match b {
            b'{' => stack.push(b'}'),
            b'(' => stack.push(b')'),
            b'[' => stack.push(b']'),
            b'}' => {
                // Sanderling: unwind any unclosed `(` or `[` inside an enclosing `{}` block up to
                // the matching `}` (CSS error recovery), and ignore stray top-level `}` instead
                // of aborting parallel parsing for the entire stylesheet.
                if let Some(pos) = stack.iter().rposition(|&c| c == b'}') {
                    stack.truncate(pos);
                    if stack.is_empty() {
                        let end = i + 1;
                        rule_started = false;
                        is_at_rule = false;
                        if splits.len() + 1 < desired_chunks
                            && end >= next_target
                            && len - end >= min_tail
                        {
                            splits.push(end);
                            next_target = end + target_size;
                        }
                    }
                } else if stack.is_empty() {
                    rule_started = false;
                    is_at_rule = false;
                }
            },
            b')' | b']' => {
                if stack.last() == Some(&b) {
                    stack.pop();
                }
            },
            b';' if stack.is_empty() && is_at_rule => {
                let end = i + 1;
                rule_started = false;
                is_at_rule = false;
                if splits.len() + 1 < desired_chunks
                    && end >= next_target
                    && len - end >= min_tail
                {
                    splits.push(end);
                    next_target = end + target_size;
                }
            },
            _ => {},
        }

        i += 1;
    }

    if !stack.is_empty() || splits.is_empty() {
        return None;
    }

    let mut chunks: SmallVec<[&'a str; PARALLEL_PARSE_MAX_CHUNKS]> =
        SmallVec::with_capacity(splits.len() + 1);
    let mut start = 0;
    for split in splits {
        chunks.push(&css[start..split]);
        start = split;
    }
    chunks.push(&css[start..]);
    Some(chunks)
}

impl Stylesheet {
    fn parse_rules(
        css: &str,
        url_data: &UrlExtraData,
        origin: Origin,
        shared_lock: &SharedRwLock,
        stylesheet_loader: Option<&dyn StylesheetLoader>,
        error_reporter: Option<&dyn ParseErrorReporter>,
        quirks_mode: QuirksMode,
        use_counters: Option<&UseCounters>,
        allow_import_rules: AllowImportRules,
        mut sanitization_data: Option<&mut SanitizationData>,
    ) -> (Namespaces, Vec<CssRule>, Option<String>, Option<String>) {
        let mut input = Parser::new(css);

        let context = ParserContext::new(
            origin,
            url_data,
            None,
            ParsingMode::DEFAULT,
            quirks_mode,
            /* namespaces = */ Default::default(),
            error_reporter,
            use_counters,
            /* attr_taint */ Default::default(),
        );

        let mut rule_parser = TopLevelRuleParser {
            shared_lock,
            loader: stylesheet_loader,
            context,
            state: State::Start,
            dom_error: None,
            insert_rule_context: None,
            allow_import_rules,
            declaration_parser_state: Default::default(),
            first_declaration_block: Default::default(),
            wants_first_declaration_block: false,
            error_reporting_state: Default::default(),
            rules: Vec::new(),
        };

        // Sanderling: for large stylesheets without sanitization or error reporting, parse only
        // the preamble sequentially until `State::Body` (fixing namespaces and `@import` rules),
        // split the remaining body at top-level rule boundaries, and parse chunks in parallel
        // on `STYLE_THREAD_POOL` while concatenating rules in exact source order.
        if css.len() >= PARALLEL_PARSE_MIN_BYTES
            && sanitization_data.is_none()
            && error_reporter.is_none()
        {
            let pool_guard = crate::global_style_data::STYLE_THREAD_POOL.pool();
            if let Some(pool) = pool_guard
                .as_ref()
                .filter(|pool| pool.current_num_threads() >= 2)
            {
                {
                    let mut iter = StyleSheetParser::new(&mut input, &mut rule_parser);
                    while iter.parser.state != State::Body {
                        if iter.next().is_none() {
                            break;
                        }
                    }
                }

                if rule_parser.state == State::Body {
                    let body_start = input.position().byte_index();
                    let remaining = &css[body_start..];
                    if remaining.len() >= PARALLEL_PARSE_MIN_REMAINING_BYTES {
                        let desired_chunks = pool
                            .current_num_threads()
                            .min(PARALLEL_PARSE_MAX_CHUNKS)
                            .min((remaining.len() / PARALLEL_PARSE_TARGET_CHUNK_BYTES).max(2));
                        if let Some(chunks) =
                            find_top_level_css_chunks(remaining, desired_chunks)
                        {
                            let mut source_map_url =
                                input.current_source_map_url().map(String::from);
                            let mut source_url = input.current_source_url().map(String::from);
                            let namespaces_ref: &Namespaces = &*rule_parser.context.namespaces;
                            let parse_chunks =
                                || -> Vec<(Vec<CssRule>, Option<String>, Option<String>)> {
                                    chunks
                                        .par_iter()
                                        .map(|chunk| {
                                            let mut chunk_input = Parser::new(chunk);
                                            let chunk_context = ParserContext::new(
                                                origin,
                                                url_data,
                                                None,
                                                ParsingMode::DEFAULT,
                                                quirks_mode,
                                                Cow::Borrowed(namespaces_ref),
                                                None,
                                                use_counters,
                                                Default::default(),
                                            );
                                            let mut chunk_rule_parser = TopLevelRuleParser {
                                                shared_lock,
                                                loader: None,
                                                context: chunk_context,
                                                state: State::Body,
                                                dom_error: None,
                                                insert_rule_context: None,
                                                allow_import_rules: AllowImportRules::No,
                                                declaration_parser_state: Default::default(),
                                                first_declaration_block: Default::default(),
                                                wants_first_declaration_block: false,
                                                error_reporting_state: Default::default(),
                                                rules: Vec::new(),
                                            };
                                            {
                                                let mut iter = StyleSheetParser::new(
                                                    &mut chunk_input,
                                                    &mut chunk_rule_parser,
                                                );
                                                while iter.next().is_some() {}
                                            }
                                            let chunk_source_map_url = chunk_input
                                                .current_source_map_url()
                                                .map(String::from);
                                            let chunk_source_url = chunk_input
                                                .current_source_url()
                                                .map(String::from);
                                            (
                                                chunk_rule_parser.rules,
                                                chunk_source_map_url,
                                                chunk_source_url,
                                            )
                                        })
                                        .collect()
                                };

                            let results = if pool.current_thread_index().is_none() {
                                pool.install(parse_chunks)
                            } else {
                                parse_chunks()
                            };

                            let extra_rules: usize = results.iter().map(|(r, _, _)| r.len()).sum();
                            rule_parser.rules.reserve(extra_rules);
                            for (mut chunk_rules, chunk_source_map_url, chunk_source_url) in results
                            {
                                rule_parser.rules.append(&mut chunk_rules);
                                if chunk_source_map_url.is_some() {
                                    source_map_url = chunk_source_map_url;
                                }
                                if chunk_source_url.is_some() {
                                    source_url = chunk_source_url;
                                }
                            }

                            return (
                                rule_parser.context.namespaces.into_owned(),
                                rule_parser.rules,
                                source_map_url,
                                source_url,
                            );
                        }
                    }
                }
            }
        }

        {
            let mut iter = StyleSheetParser::new(&mut input, &mut rule_parser);
            while let Some(result) = iter.next() {
                match result {
                    Ok(rule_start) => {
                        // TODO(emilio, nesting): sanitize nested CSS rules, probably?
                        if let Some(ref mut data) = sanitization_data {
                            if let Some(rule) = iter.parser.rules.last()
                                && !data.kind.allows(rule, &shared_lock.read())
                            {
                                iter.parser.rules.pop();
                                continue;
                            }
                            let end = iter.input.position().byte_index();
                            data.output.push_str(&css[rule_start.byte_index()..end]);
                        }
                    },
                    Err((error, slice, location)) => {
                        let error = ContextualParseError::InvalidRule(slice, error);
                        iter.parser.context.log_css_error(location, error);
                    },
                }
            }
        }

        let source_map_url = input.current_source_map_url().map(String::from);
        let source_url = input.current_source_url().map(String::from);
        (
            rule_parser.context.namespaces.into_owned(),
            rule_parser.rules,
            source_map_url,
            source_url,
        )
    }

    /// Creates an empty stylesheet and parses it with a given base url, origin and media.
    pub fn from_str(
        css: &str,
        url_data: UrlExtraData,
        origin: Origin,
        media: Arc<Locked<MediaList>>,
        shared_lock: SharedRwLock,
        stylesheet_loader: Option<&dyn StylesheetLoader>,
        error_reporter: Option<&dyn ParseErrorReporter>,
        quirks_mode: QuirksMode,
        allow_import_rules: AllowImportRules,
    ) -> Self {
        // FIXME: Consider adding use counters to Servo?
        let contents = StylesheetContents::from_str(
            css,
            url_data,
            origin,
            &shared_lock,
            stylesheet_loader,
            error_reporter,
            quirks_mode,
            allow_import_rules,
            /* sanitized_output = */ None,
        );

        Stylesheet {
            contents: shared_lock.wrap(contents),
            shared_lock,
            media,
            disabled: AtomicBool::new(false),
        }
    }

    /// Returns whether the stylesheet has been explicitly disabled through the
    /// CSSOM.
    pub fn disabled(&self) -> bool {
        self.disabled.load(Ordering::SeqCst)
    }

    /// Records that the stylesheet has been explicitly disabled through the
    /// CSSOM.
    ///
    /// Returns whether the the call resulted in a change in disabled state.
    ///
    /// Disabled stylesheets remain in the document, but their rules are not
    /// added to the Stylist.
    pub fn set_disabled(&self, disabled: bool) -> bool {
        self.disabled.swap(disabled, Ordering::SeqCst) != disabled
    }
}

#[cfg(feature = "servo")]
impl Clone for Stylesheet {
    fn clone(&self) -> Self {
        // Create a new lock for our clone.
        let lock = self.shared_lock.clone();
        let guard = self.shared_lock.read();

        // Make a deep clone of the media, using the new lock.
        let media = self.media.read_with(&guard).clone();
        let media = Arc::new(lock.wrap(media));
        let contents = lock.wrap(
            self.contents
                .read_with(&guard)
                .deep_clone(&lock, None, &guard),
        );

        Stylesheet {
            contents,
            media,
            shared_lock: lock,
            disabled: AtomicBool::new(self.disabled.load(Ordering::SeqCst)),
        }
    }
}
