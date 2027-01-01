/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::hash_map::Entry;
use std::hash::Hasher;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc as StdArc, OnceLock};

use cssparser::SourceLocation;
use parking_lot::RwLock;
use rustc_hash::{FxHashMap, FxHasher};
use servo_arc::Arc as ServoArc;
use style::context::QuirksMode;
use style::error_reporting::ParseErrorReporter;
use style::media_queries::MediaList;
use style::shared_lock::{Locked, SharedRwLock};
use style::stylesheets::import_rule::{ImportLayer, ImportSupportsCondition};
use style::stylesheets::{
    AllowImportRules, CssRule, ImportRule, Origin, StylesheetContents,
    StylesheetLoader as StyleStylesheetLoader, UrlExtraData,
};
use style::values::CssUrl;

use crate::css::stylesheet_loader::ElementStylesheetLoader;
use crate::dom::element::Element;
use crate::dom::node::NodeTraits;
use crate::dom::window::{CSSErrorReporter, Window};

/// Sanderling: soft cap triggering eviction of unreferenced cache entries (`strong_count == 1`).
const MAX_SHARED_CACHE_ENTRIES: usize = 512;
/// Sanderling: hard cap preventing unbounded cache growth if >1024 distinct sheets are live at once.
const MAX_HARD_CACHE_ENTRIES: usize = 1024;

static NEXT_LOCK_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Sanderling: identifies the current `ScriptThread`'s `SharedRwLock` so entries are shared
    /// freely across `<style>`, external `<link>` (even when parsed on `STYLE_THREAD_POOL`), and
    /// `CSSStyleSheet::replaceSync()` within the same `ScriptThread`, while never mixing
    /// `StylesheetContents` wrapped with incompatible `SharedRwLock` instances across threads.
    static CURRENT_LOCK_ID: u64 = NEXT_LOCK_ID.fetch_add(1, Ordering::Relaxed);
}

/// Sanderling: returns the window's CSS error reporter only when DevTools is attached or
/// info-level logging is enabled, avoiding per-rule selector cloning, error formatting, and
/// discarded `ReportCSSError` messages while enabling Stylo's parallel chunked CSS parser.
pub(crate) fn active_css_error_reporter(window: &Window) -> Option<&CSSErrorReporter> {
    #[cfg(feature = "devtools")]
    let devtools_active = window.as_global_scope().devtools_chan().is_some();
    #[cfg(not(feature = "devtools"))]
    let devtools_active = false;

    if devtools_active || log::log_enabled!(log::Level::Info) {
        Some(window.css_error_reporter())
    } else {
        None
    }
}

/// Sanderling: computes two orthogonal 64-bit hashes plus exact byte length for `text` without
/// allocating `String`s or interning into the global `Atom` table. The primary lane uses
/// `FxHasher` and the secondary lane uses a word-wise 64-bit FNV-1a mixer with Murmur3 `fmix64`
/// avalanche, giving ~128-bit collision resistance at memory-bandwidth speed.
fn hash_str_pair(text: &str) -> (u64, u64, usize) {
    let bytes = text.as_bytes();
    let mut primary = FxHasher::default();
    primary.write(bytes);

    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut secondary = FNV_OFFSET ^ (bytes.len() as u64);
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        secondary ^= word;
        secondary = secondary.wrapping_mul(FNV_PRIME).rotate_left(13);
    }
    for &byte in chunks.remainder() {
        secondary ^= u64::from(byte);
        secondary = secondary.wrapping_mul(FNV_PRIME);
    }
    secondary ^= secondary >> 33;
    secondary = secondary.wrapping_mul(0xff51_afd7_ed55_8ccd);
    secondary ^= secondary >> 33;
    secondary = secondary.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    secondary ^= secondary >> 33;

    (primary.finish(), secondary, bytes.len())
}

/// Sanderling: returns `true` if `css` could contain a top-level `@import` rule in its preamble.
/// Prevents `CSSStyleSheet::replaceSync()` (`AllowImportRules::No`) from caching a sheet with
/// stripped `@import` rules under the same key as `<style>` / `<link>` (`AllowImportRules::Yes`),
/// and gates asynchronous inline `<style>` parsing on `STYLE_THREAD_POOL`.
pub(crate) fn preamble_may_contain_import(css: &str) -> bool {
    let bytes = css.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        i = 3;
    }

    loop {
        loop {
            while i < len && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c') {
                i += 1;
            }
            if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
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
                    return false;
                }
                continue;
            }
            if i + 4 <= len && &bytes[i..i + 4] == b"<!--" {
                i += 4;
                continue;
            }
            if i + 3 <= len && &bytes[i..i + 3] == b"-->" {
                i += 3;
                continue;
            }
            break;
        }

        if i >= len || bytes[i] != b'@' {
            return false;
        }
        i += 1;
        if i >= len {
            return false;
        }
        if bytes[i] == b'\\' {
            return true;
        }

        let kw_start = i;
        while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
        {
            i += 1;
        }
        if i < len && bytes[i] == b'\\' {
            return true;
        }

        let kw = &bytes[kw_start..i];
        if kw.eq_ignore_ascii_case(b"import") {
            return true;
        }
        if !kw.eq_ignore_ascii_case(b"charset") && !kw.eq_ignore_ascii_case(b"layer") {
            return false;
        }

        while i < len {
            match bytes[i] {
                b';' => {
                    i += 1;
                    break;
                },
                b'{' => return false,
                b'"' | b'\'' => {
                    let quote = bytes[i];
                    i += 1;
                    while i < len {
                        if bytes[i] == quote {
                            i += 1;
                            break;
                        } else if bytes[i] == b'\\' {
                            i = (i + 2).min(len);
                        } else {
                            i += 1;
                        }
                    }
                },
                b'/' if i + 1 < len && bytes[i + 1] == b'*' => {
                    i += 2;
                    while i + 1 < len {
                        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                },
                _ => i += 1,
            }
        }
    }
}

/// Sanderling: returns `true` if `css` could resolve relative URLs against `url_data`
/// (via `url(...)`, `src(...)`, `image-set(...)`, custom properties, or backslash escapes).
fn css_may_depend_on_base_url(css: &str) -> bool {
    let bytes = css.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        match bytes[i] {
            b'\\' => return true,
            b'-' if i + 1 < len &&
                bytes[i + 1] == b'-' &&
                (i == 0 ||
                    !(bytes[i - 1].is_ascii_alphanumeric() ||
                        bytes[i - 1] == b'_' ||
                        bytes[i - 1] == b'-')) =>
            {
                return true;
            },
            b'u' | b'U' if i + 4 <= len && bytes[i..i + 4].eq_ignore_ascii_case(b"url(") => {
                return true;
            },
            b's' | b'S' if i + 4 <= len && bytes[i..i + 4].eq_ignore_ascii_case(b"src(") => {
                return true;
            },
            b'i' | b'I'
                if i + 10 <= len && bytes[i..i + 10].eq_ignore_ascii_case(b"image-set(") =>
            {
                return true;
            },
            _ => {},
        }
        i += 1;
    }
    false
}

/// Sanderling: allocation-free lookup identity for [`StylesheetContentsCache`], shared across
/// inline `<style>`, external `<link>`, and `CSSStyleSheet::replaceSync()`.
#[derive(Clone, Copy, Eq, Hash, MallocSizeOf, PartialEq)]
pub(crate) struct StylesheetContentsCacheId {
    lock_id: u64,
    text_hash_primary: u64,
    text_hash_secondary: u64,
    text_len: usize,
    url_hash_primary: u64,
    url_hash_secondary: u64,
    url_len: usize,
    origin: u8,
    #[ignore_malloc_size_of = "defined in style crate"]
    quirks_mode: QuirksMode,
}

impl StylesheetContentsCacheId {
    fn new(
        lock_id: u64,
        stylesheet_text: &str,
        base_url: &str,
        origin: Origin,
        quirks_mode: QuirksMode,
    ) -> Self {
        let (text_hash_primary, text_hash_secondary, text_len) = hash_str_pair(stylesheet_text);
        let (url_hash_primary, url_hash_secondary, url_len) = hash_str_pair(base_url);
        Self {
            lock_id,
            text_hash_primary,
            text_hash_secondary,
            text_len,
            url_hash_primary,
            url_hash_secondary,
            url_len,
            origin: origin as u8,
            quirks_mode,
        }
    }
}

/// Tracks how many stylesheets share the same [`StylesheetContents`] via [`StdArc::strong_count`],
/// while remaining `Send + Sync` for external `<link>` parsing on `STYLE_THREAD_POOL`.
#[derive(Clone, Eq, Hash, MallocSizeOf, PartialEq)]
pub(crate) struct StylesheetContentsCacheKey {
    #[conditional_malloc_size_of]
    id: StdArc<StylesheetContentsCacheId>,
}

impl StylesheetContentsCacheKey {
    fn new(id: StylesheetContentsCacheId) -> Self {
        Self {
            id: StdArc::new(id),
        }
    }
}

type SharedCacheMap = FxHashMap<
    StylesheetContentsCacheId,
    (StylesheetContentsCacheKey, ServoArc<StylesheetContents>),
>;

fn shared_cache() -> &'static RwLock<SharedCacheMap> {
    static SHARED_CACHE: OnceLock<RwLock<SharedCacheMap>> = OnceLock::new();
    SHARED_CACHE.get_or_init(|| RwLock::new(FxHashMap::default()))
}

fn evict_unused_if_full(cache: &mut SharedCacheMap) {
    if cache.len() >= MAX_SHARED_CACHE_ENTRIES {
        // Sanderling: only evict entries with zero live owners (`strong_count == 1`), so live
        // sheets retain exact sharing counts for copy-on-write safety.
        cache.retain(|_, (key, _)| StdArc::strong_count(&key.id) > 1);
    }
}

/// Sanderling: wrapper over a `StyleStylesheetLoader` that records whether any `@import` rule
/// was encountered during parsing, allowing off-main-thread `<link>` parses on `STYLE_THREAD_POOL`
/// to skip caching `@import` sheets without acquiring `shared_lock.read()`.
struct ImportTrackingLoader<'a> {
    inner: &'a dyn StyleStylesheetLoader,
    saw_import: AtomicBool,
}

impl StyleStylesheetLoader for ImportTrackingLoader<'_> {
    fn request_stylesheet(
        &self,
        url: CssUrl,
        location: SourceLocation,
        lock: &SharedRwLock,
        media: ServoArc<Locked<MediaList>>,
        supports: Option<ImportSupportsCondition>,
        layer: ImportLayer,
    ) -> ServoArc<Locked<ImportRule>> {
        self.saw_import.store(true, Ordering::Relaxed);
        self.inner
            .request_stylesheet(url, location, lock, media, supports, layer)
    }
}

pub(crate) struct StylesheetContentsCache;

impl StylesheetContentsCache {
    /// Sanderling: returns the cache lock namespace ID for the calling `ScriptThread`.
    #[inline]
    pub(crate) fn current_lock_id() -> u64 {
        CURRENT_LOCK_ID.with(|id| *id)
    }

    fn contents_can_be_cached(contents: &StylesheetContents, shared_lock: &SharedRwLock) -> bool {
        let guard = shared_lock.read();
        let rules = contents.rules(&guard);
        // The copy-on-write can not be performed when the modification happens on the
        // imported stylesheet, because it containing cssom has no owner dom node.
        !(rules.is_empty() || rules.iter().any(|rule| matches!(rule, CssRule::Import(_))))
    }

    fn lookup(
        cache_id: &StylesheetContentsCacheId,
    ) -> Option<(StylesheetContentsCacheKey, ServoArc<StylesheetContents>)> {
        let cache = shared_cache().read();
        cache
            .get(cache_id)
            .map(|(owner_key, contents)| (owner_key.clone(), contents.clone()))
    }

    fn insert_or_get_existing(
        cache_id: StylesheetContentsCacheId,
        contents: ServoArc<StylesheetContents>,
    ) -> (
        Option<StylesheetContentsCacheKey>,
        ServoArc<StylesheetContents>,
    ) {
        let mut cache = shared_cache().write();
        match cache.entry(cache_id) {
            Entry::Occupied(occupied_entry) => {
                // Another thread parsed and inserted the identical sheet concurrently; share
                // its `Arc<StylesheetContents>` for consistent pointer identity.
                let (owner_key, existing_contents) = occupied_entry.get();
                (Some(owner_key.clone()), existing_contents.clone())
            },
            Entry::Vacant(_) => {
                evict_unused_if_full(&mut cache);
                if cache.len() >= MAX_HARD_CACHE_ENTRIES {
                    return (None, contents);
                }
                let cache_key = StylesheetContentsCacheKey::new(cache_id);
                cache.insert(cache_id, (cache_key.clone(), contents.clone()));
                (Some(cache_key), contents)
            },
        }
    }

    pub(crate) fn get_or_insert_with(
        stylesheet_text: &str,
        shared_lock: &SharedRwLock,
        url_data: UrlExtraData,
        quirks_mode: QuirksMode,
        element: &Element,
    ) -> (
        Option<StylesheetContentsCacheKey>,
        ServoArc<StylesheetContents>,
    ) {
        if stylesheet_text.is_empty() {
            let contents = StylesheetContents::from_str(
                "",
                url_data,
                Origin::Author,
                shared_lock,
                None,
                None,
                quirks_mode,
                AllowImportRules::No,
                /* sanitized_output = */ None,
            );
            return (None, contents);
        }

        let cache_id = StylesheetContentsCacheId::new(
            Self::current_lock_id(),
            stylesheet_text,
            url_data.as_str(),
            Origin::Author,
            quirks_mode,
        );
        if let Some((owner_key, contents)) = Self::lookup(&cache_id) {
            return (Some(owner_key), contents);
        }

        let window = element.owner_window();
        let error_reporter =
            active_css_error_reporter(&window).map(|reporter| reporter as &dyn ParseErrorReporter);
        let contents = {
            let _span = profile_traits::trace_span!("ParseStylesheet").entered();
            StylesheetContents::from_str(
                stylesheet_text,
                url_data,
                Origin::Author,
                shared_lock,
                Some(&ElementStylesheetLoader::new(element)),
                error_reporter,
                quirks_mode,
                AllowImportRules::Yes,
                /* sanitized_output = */ None,
            )
        };
        if Self::contents_can_be_cached(&contents, shared_lock) {
            Self::insert_or_get_existing(cache_id, contents)
        } else {
            (None, contents)
        }
    }

    /// Sanderling: checks the author cache for an inline `<style>` without parsing, returning
    /// either the cached `(key, contents)` or the precomputed `StylesheetContentsCacheId` so an
    /// asynchronous `STYLE_THREAD_POOL` parse avoids re-hashing the CSS text.
    pub(crate) fn lookup_author_prepared(
        stylesheet_text: &str,
        url_data: &UrlExtraData,
        quirks_mode: QuirksMode,
    ) -> Result<(StylesheetContentsCacheKey, ServoArc<StylesheetContents>), StylesheetContentsCacheId>
    {
        let cache_id = StylesheetContentsCacheId::new(
            Self::current_lock_id(),
            stylesheet_text,
            url_data.as_str(),
            Origin::Author,
            quirks_mode,
        );
        match Self::lookup(&cache_id) {
            Some(hit) => Ok(hit),
            None => Err(cache_id),
        }
    }

    /// Sanderling: thread-safe parse and cache insertion for `@import`-free inline `<style>` blocks
    /// running on `STYLE_THREAD_POOL`. Never calls `shared_lock.read()`, so it is safe to execute
    /// concurrently with `ScriptThread` CSSOM writes.
    pub(crate) fn parse_and_insert_inline_async(
        cache_id: StylesheetContentsCacheId,
        stylesheet_text: &str,
        shared_lock: &SharedRwLock,
        url_data: UrlExtraData,
        quirks_mode: QuirksMode,
    ) -> (
        Option<StylesheetContentsCacheKey>,
        ServoArc<StylesheetContents>,
    ) {
        if let Some((owner_key, contents)) = Self::lookup(&cache_id) {
            return (Some(owner_key), contents);
        }

        let contents = StylesheetContents::from_str(
            stylesheet_text,
            url_data,
            Origin::Author,
            shared_lock,
            None,
            None,
            quirks_mode,
            AllowImportRules::Yes,
            /* sanitized_output = */ None,
        );
        Self::insert_or_get_existing(cache_id, contents)
    }

    /// Sanderling: cache lookup/populate for immutable `Origin::User` stylesheets (ad-blocker
    /// cosmetic hiding rules and extension user styles), sharing parsed `Arc<StylesheetContents>`
    /// across main documents and iframes with zero re-parsing.
    pub(crate) fn get_or_insert_user(
        stylesheet_text: &str,
        shared_lock: &SharedRwLock,
        url_data: UrlExtraData,
        quirks_mode: QuirksMode,
    ) -> ServoArc<StylesheetContents> {
        if stylesheet_text.is_empty() {
            return StylesheetContents::from_str(
                "",
                url_data,
                Origin::User,
                shared_lock,
                None,
                None,
                quirks_mode,
                AllowImportRules::No,
                /* sanitized_output = */ None,
            );
        }

        let cache_url = if css_may_depend_on_base_url(stylesheet_text) {
            url_data.as_str()
        } else {
            ""
        };
        let cache_id = StylesheetContentsCacheId::new(
            Self::current_lock_id(),
            stylesheet_text,
            cache_url,
            Origin::User,
            quirks_mode,
        );
        if let Some((_, contents)) = Self::lookup(&cache_id) {
            return contents;
        }

        let contents = {
            let _span = profile_traits::trace_span!("ParseStylesheet").entered();
            StylesheetContents::from_str(
                stylesheet_text,
                url_data,
                Origin::User,
                shared_lock,
                None,
                None,
                quirks_mode,
                AllowImportRules::No,
                /* sanitized_output = */ None,
            )
        };
        if Self::contents_can_be_cached(&contents, shared_lock) {
            let (_, contents) = Self::insert_or_get_existing(cache_id, contents);
            contents
        } else {
            contents
        }
    }

    /// Sanderling: thread-safe cache lookup/populate for external `<link>` stylesheets parsed on
    /// either `ScriptThread` or `STYLE_THREAD_POOL`. Never calls `shared_lock.read()` so it is
    /// safe to execute concurrently with `ScriptThread` CSSOM writes.
    pub(crate) fn get_or_insert_external(
        lock_id: u64,
        stylesheet_text: &str,
        shared_lock: &SharedRwLock,
        url_data: UrlExtraData,
        quirks_mode: QuirksMode,
        loader: &dyn StyleStylesheetLoader,
        error_reporter: Option<&dyn ParseErrorReporter>,
    ) -> (
        Option<StylesheetContentsCacheKey>,
        ServoArc<StylesheetContents>,
    ) {
        if stylesheet_text.trim().is_empty() {
            let contents = StylesheetContents::from_str(
                stylesheet_text,
                url_data,
                Origin::Author,
                shared_lock,
                None,
                error_reporter,
                quirks_mode,
                AllowImportRules::Yes,
                /* sanitized_output = */ None,
            );
            return (None, contents);
        }

        let cache_id = StylesheetContentsCacheId::new(
            lock_id,
            stylesheet_text,
            url_data.as_str(),
            Origin::Author,
            quirks_mode,
        );
        if let Some((owner_key, contents)) = Self::lookup(&cache_id) {
            return (Some(owner_key), contents);
        }

        let tracking_loader = ImportTrackingLoader {
            inner: loader,
            saw_import: AtomicBool::new(false),
        };
        let contents = StylesheetContents::from_str(
            stylesheet_text,
            url_data,
            Origin::Author,
            shared_lock,
            Some(&tracking_loader),
            error_reporter,
            quirks_mode,
            AllowImportRules::Yes,
            /* sanitized_output = */ None,
        );
        if !tracking_loader.saw_import.load(Ordering::Relaxed) {
            Self::insert_or_get_existing(cache_id, contents)
        } else {
            (None, contents)
        }
    }

    /// Sanderling: cache lookup/populate for constructed stylesheets (`CSSStyleSheet::replaceSync`
    /// and `replace`), sharing `Arc<StylesheetContents>` with inline `<style>` and external
    /// `<link>` whenever no preamble `@import` could be stripped by `AllowImportRules::No`.
    pub(crate) fn get_or_insert_for_replace_sync(
        stylesheet_text: &str,
        shared_lock: &SharedRwLock,
        url_data: UrlExtraData,
        quirks_mode: QuirksMode,
        error_reporter: Option<&dyn ParseErrorReporter>,
    ) -> (
        Option<StylesheetContentsCacheKey>,
        ServoArc<StylesheetContents>,
    ) {
        if stylesheet_text.is_empty() {
            let contents = StylesheetContents::from_str(
                "",
                url_data,
                Origin::Author,
                shared_lock,
                None,
                None,
                quirks_mode,
                AllowImportRules::No,
                /* sanitized_output = */ None,
            );
            return (None, contents);
        }

        let may_have_import = preamble_may_contain_import(stylesheet_text);
        let cache_id = StylesheetContentsCacheId::new(
            Self::current_lock_id(),
            stylesheet_text,
            url_data.as_str(),
            Origin::Author,
            quirks_mode,
        );
        if !may_have_import && let Some((owner_key, contents)) = Self::lookup(&cache_id) {
            return (Some(owner_key), contents);
        }

        let contents = StylesheetContents::from_str(
            stylesheet_text,
            url_data,
            Origin::Author,
            shared_lock,
            None,
            error_reporter,
            quirks_mode,
            AllowImportRules::No,
            /* sanitized_output = */ None,
        );
        if !may_have_import && Self::contents_can_be_cached(&contents, shared_lock) {
            Self::insert_or_get_existing(cache_id, contents)
        } else {
            (None, contents)
        }
    }

    /// Sanderling: atomically checks whether `cache_key` has no other live owners under the
    /// cache write lock. If uniquely owned, removes it from the cache so no concurrent reader
    /// can observe subsequent in-place mutations and returns `true`; otherwise returns `false`
    /// so the caller performs copy-on-write deep cloning.
    pub(crate) fn take_unique_ownership(cache_key: &StylesheetContentsCacheKey) -> bool {
        let mut cache = shared_cache().write();
        let in_cache = cache
            .get(&cache_key.id)
            .is_some_and(|(stored_key, _)| StdArc::ptr_eq(&stored_key.id, &cache_key.id));
        let unique_threshold = if in_cache { 2 } else { 1 };
        if StdArc::strong_count(&cache_key.id) <= unique_threshold {
            if in_cache {
                cache.remove(&cache_key.id);
            }
            true
        } else {
            false
        }
    }
}
