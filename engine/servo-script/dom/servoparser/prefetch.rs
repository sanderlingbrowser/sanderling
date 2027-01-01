/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};
use std::ops::Deref;

use html5ever::buffer_queue::BufferQueue;
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer as HtmlTokenizer,
};
use html5ever::{Attribute, LocalName, local_name};
use js::jsapi::JSTracer;
use markup5ever::TokenizerResult;
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::request::{
    CorsSettings, CredentialsMode, Destination, ParserMetadata, Referrer, RequestBuilder,
    RequestClient,
};
use net_traits::{CoreResourceMsg, FetchChannels, ReferrerPolicy, ResourceThreads};
use rustc_hash::FxHashSet;
use servo_base::generic_channel::GenericSend;
use servo_base::id::{PipelineId, WebViewId};
use servo_url::{ImmutableOrigin, ServoUrl};

use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::Dom;
use crate::dom::bindings::trace::{CustomTraceable, JSTraceable};
use crate::dom::document::Document;
use crate::dom::html::htmlscriptelement::script_fetch_request;
use crate::dom::medialist::MediaList;
use crate::dom::processingoptions::determine_cors_settings_for_token;
use crate::dom::srcset::SourceSet;
use crate::fetch::fetch::create_a_potential_cors_request;
use crate::scripting::fetching_options::ScriptFetchOptions;

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Tokenizer {
    /// Sanderling: stored so `HtmlTokenizer<PrefetchSink>` is built lazily only when a network
    /// chunk actually contains prefetchable markup (skipping fragments, `DOMParser`, `about:blank`,
    /// and pages with no prefetchable tags).
    document: Dom<Document>,
    #[ignore_malloc_size_of = "Defined in html5ever"]
    inner: RefCell<Option<TraceableTokenizer>>,
    /// Sanderling: mirrors `PrefetchSink::prefetching` so fast-scan avoids borrowing `inner`.
    prefetching: Cell<bool>,
    /// Sanderling: once a chunk splits a tag/comment/script across chunk boundaries or contains
    /// malformed/non-UTF-8 markup, delegate all remaining input directly to `html5ever`.
    fallback: Cell<bool>,
}

struct TraceableTokenizer(HtmlTokenizer<PrefetchSink>);

impl Deref for TraceableTokenizer {
    type Target = HtmlTokenizer<PrefetchSink>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[expect(unsafe_code)]
unsafe impl JSTraceable for TraceableTokenizer {
    unsafe fn trace(&self, trc: *mut JSTracer) {
        unsafe { CustomTraceable::trace(&self.0, trc) }
    }
}

#[expect(unsafe_code)]
unsafe impl CustomTraceable for PrefetchSink {
    unsafe fn trace(&self, trc: *mut JSTracer) {
        unsafe { <Self as JSTraceable>::trace(self, trc) }
    }
}

impl Tokenizer {
    pub(crate) fn new(document: &Document) -> Self {
        Tokenizer {
            document: Dom::from_ref(document),
            inner: RefCell::new(None),
            prefetching: Cell::new(false),
            fallback: Cell::new(false),
        }
    }

    #[cfg_attr(crown, allow(crown::unrooted_must_root))]
    fn create_inner(&self) -> TraceableTokenizer {
        let document = &*self.document;
        let global = document.global();
        let sink = PrefetchSink {
            pipeline_id: global.pipeline_id(),
            webview_id: document.webview_id(),
            base_url: RefCell::new(None),
            document_url: document.url(),
            referrer: global.get_referrer(),
            referrer_policy: document.get_referrer_policy(),
            resource_threads: document.loader().resource_threads().clone(),
            // Initially we set prefetching to false, and only set it
            // true after the first script tag, since that is what will
            // block the main parser.
            prefetching: Cell::new(false),
            document: Dom::from_ref(document),
            picture: RefCell::new(None),
            seen: RefCell::default(),
            preconnected: RefCell::default(),
            request_client: global.request_client(None),
        };
        let options = Default::default();
        TraceableTokenizer(HtmlTokenizer::new(sink, options))
    }

    pub(crate) fn feed(&self, input: &BufferQueue) {
        let mut inner = self.inner.borrow_mut();
        let tokenizer = inner.get_or_insert_with(|| self.create_inner());
        while let TokenizerResult::Script(PrefetchHandle) = tokenizer.feed(input) {}
        self.prefetching.set(tokenizer.sink.prefetching.get());
    }

    /// Sanderling: fast-scans UTF-8 HTML chunks while the prefetch tokenizer is in clean `Data`
    /// state, skipping text, doctypes, comments, and non-prefetchable tags without constructing
    /// or feeding `html5ever::Tokenizer`. Only prefetch-relevant tags are fed to `html5ever`.
    ///
    /// Returns `None` if the entire chunk was handled cleanly in `Data` state, or `Some(offset)`
    /// to switch permanently to full decoding + `html5ever` starting at `&bytes[offset..]`.
    pub(crate) fn feed_utf8_bytes_fast(
        &self,
        bytes: &[u8],
        input: &BufferQueue,
    ) -> Option<usize> {
        if self.fallback.get() {
            return Some(0);
        }
        let mut i = 0;
        while i < bytes.len() {
            let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
                return None;
            };
            let pos = i + rel;
            let rest = &bytes[pos + 1..];
            let Some(&first) = rest.first() else {
                self.fallback.set(true);
                return Some(pos);
            };
            match first {
                b'!' => {
                    if let Some(after_comment) = rest.strip_prefix(b"!--") {
                        if after_comment.starts_with(b">") || after_comment.starts_with(b"->") {
                            self.fallback.set(true);
                            return Some(pos);
                        }
                        let Some(end) = find_clean_comment_end(after_comment) else {
                            self.fallback.set(true);
                            return Some(pos);
                        };
                        i = pos + 4 + end;
                    } else if rest.len() >= 8 && rest[1..8].eq_ignore_ascii_case(b"doctype") {
                        let Some(gt) = rest[8..]
                            .iter()
                            .position(|&b| matches!(b, b'>' | b'"' | b'\'' | b'\0'))
                        else {
                            self.fallback.set(true);
                            return Some(pos);
                        };
                        if rest[8 + gt] != b'>' {
                            self.fallback.set(true);
                            return Some(pos);
                        }
                        i = pos + 1 + 8 + gt + 1;
                    } else {
                        self.fallback.set(true);
                        return Some(pos);
                    }
                },
                b'?' => {
                    self.fallback.set(true);
                    return Some(pos);
                },
                b'/' => {
                    let name_start = pos + 2;
                    let Some(&b) = bytes.get(name_start) else {
                        self.fallback.set(true);
                        return Some(pos);
                    };
                    if !b.is_ascii_alphabetic() {
                        self.fallback.set(true);
                        return Some(pos);
                    }
                    let Some(name_rel) = bytes[name_start..]
                        .iter()
                        .position(|&c| is_html_space(c) || matches!(c, b'>' | b'/' | b'\0'))
                    else {
                        self.fallback.set(true);
                        return Some(pos);
                    };
                    let after_name = name_start + name_rel;
                    if bytes[after_name] == b'\0' {
                        self.fallback.set(true);
                        return Some(pos);
                    }
                    let name = &bytes[name_start..after_name];
                    let Some(tag_end) = find_end_tag_end(bytes, after_name) else {
                        self.fallback.set(true);
                        return Some(pos);
                    };
                    if is_relevant_end_tag(name) {
                        let Ok(tag_str) = std::str::from_utf8(&bytes[pos..tag_end]) else {
                            self.fallback.set(true);
                            return Some(pos);
                        };
                        input.push_back(StrTendril::from(tag_str));
                        self.feed(input);
                    }
                    i = tag_end;
                },
                b if b.is_ascii_alphabetic() => {
                    let name_start = pos + 1;
                    let Some(name_rel) = bytes[name_start..]
                        .iter()
                        .position(|&c| is_html_space(c) || matches!(c, b'>' | b'/' | b'\0'))
                    else {
                        self.fallback.set(true);
                        return Some(pos);
                    };
                    let after_name = name_start + name_rel;
                    if bytes[after_name] == b'\0' {
                        self.fallback.set(true);
                        return Some(pos);
                    }
                    let name = &bytes[name_start..after_name];
                    let Some(tag_end) = find_tag_end(bytes, after_name) else {
                        self.fallback.set(true);
                        return Some(pos);
                    };
                    if is_relevant_start_tag(name, self.prefetching.get()) {
                        let Ok(tag_str) = std::str::from_utf8(&bytes[pos..tag_end]) else {
                            self.fallback.set(true);
                            return Some(pos);
                        };
                        if name.len() == 6 && name.eq_ignore_ascii_case(b"script") {
                            let Some(script_end) = find_script_end(bytes, tag_end) else {
                                self.fallback.set(true);
                                return Some(pos);
                            };
                            input.push_back(StrTendril::from(tag_str));
                            input.push_back(StrTendril::from("</script>"));
                            self.feed(input);
                            i = script_end;
                            continue;
                        }
                        input.push_back(StrTendril::from(tag_str));
                        self.feed(input);
                    }
                    i = tag_end;
                },
                _ => {
                    // HTML5 tag open state: `<` followed by any other byte emits `<` as text and
                    // reconsumes the next byte in Data state.
                    i = pos + 1;
                },
            }
        }
        None
    }
}

#[inline]
fn is_html_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\x0c' | b'\r')
}

#[inline]
fn is_relevant_start_tag(name: &[u8], prefetching: bool) -> bool {
    match name.len() {
        3 => prefetching && name.eq_ignore_ascii_case(b"img"),
        4 => name.eq_ignore_ascii_case(b"link") || name.eq_ignore_ascii_case(b"base"),
        6 => {
            name.eq_ignore_ascii_case(b"script") ||
                (prefetching && name.eq_ignore_ascii_case(b"source"))
        },
        7 => name.eq_ignore_ascii_case(b"picture"),
        _ => false,
    }
}

#[inline]
fn is_relevant_end_tag(name: &[u8]) -> bool {
    match name.len() {
        6 => name.eq_ignore_ascii_case(b"script"),
        7 => name.eq_ignore_ascii_case(b"picture"),
        _ => false,
    }
}

fn find_clean_comment_end(after_comment: &[u8]) -> Option<usize> {
    let mut j = 0;
    while j + 2 < after_comment.len() {
        let rel = after_comment[j..].iter().position(|&b| b == b'-')?;
        let dash = j + rel;
        if dash + 2 >= after_comment.len() {
            return None;
        }
        if after_comment[dash + 1] == b'-' {
            return if after_comment[dash + 2] == b'>' {
                Some(dash + 3)
            } else {
                None
            };
        }
        j = dash + 1;
    }
    None
}

fn find_end_tag_end(bytes: &[u8], after_name: usize) -> Option<usize> {
    let mut i = after_name;
    while i < bytes.len() {
        match bytes[i] {
            b'>' => return Some(i + 1),
            b if is_html_space(b) => i += 1,
            _ => return None,
        }
    }
    None
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    #[derive(Clone, Copy)]
    enum State {
        BeforeAttrName,
        AttrName,
        AfterAttrName,
        BeforeAttrValue,
        UnquotedAttrValue,
        AfterQuotedValue,
    }
    let mut state = State::BeforeAttrName;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\0' {
            return None;
        }
        match state {
            State::BeforeAttrName => match b {
                b'>' => return Some(i + 1),
                b'/' => {
                    return if bytes.get(i + 1) == Some(&b'>') {
                        Some(i + 2)
                    } else {
                        None
                    };
                },
                b if is_html_space(b) => i += 1,
                b'"' | b'\'' | b'<' | b'=' => return None,
                _ => {
                    state = State::AttrName;
                    i += 1;
                },
            },
            State::AttrName => match b {
                b'=' => {
                    state = State::BeforeAttrValue;
                    i += 1;
                },
                b'>' => return Some(i + 1),
                b'/' => {
                    return if bytes.get(i + 1) == Some(&b'>') {
                        Some(i + 2)
                    } else {
                        None
                    };
                },
                b if is_html_space(b) => {
                    state = State::AfterAttrName;
                    i += 1;
                },
                b'"' | b'\'' | b'<' => return None,
                _ => i += 1,
            },
            State::AfterAttrName => match b {
                b'=' => {
                    state = State::BeforeAttrValue;
                    i += 1;
                },
                b'>' => return Some(i + 1),
                b'/' => {
                    return if bytes.get(i + 1) == Some(&b'>') {
                        Some(i + 2)
                    } else {
                        None
                    };
                },
                b if is_html_space(b) => i += 1,
                b'"' | b'\'' | b'<' => return None,
                _ => {
                    state = State::AttrName;
                    i += 1;
                },
            },
            State::BeforeAttrValue => match b {
                b'"' | b'\'' => {
                    let quote = b;
                    let rel = bytes[i + 1..].iter().position(|&c| c == quote || c == b'\0')?;
                    if bytes[i + 1 + rel] == b'\0' {
                        return None;
                    }
                    i = i + 1 + rel + 1;
                    state = State::AfterQuotedValue;
                },
                b if is_html_space(b) => i += 1,
                b'>' | b'<' | b'=' | b'`' => return None,
                _ => {
                    state = State::UnquotedAttrValue;
                    i += 1;
                },
            },
            State::UnquotedAttrValue => match b {
                b'>' => return Some(i + 1),
                b if is_html_space(b) => {
                    state = State::BeforeAttrName;
                    i += 1;
                },
                b'"' | b'\'' | b'<' | b'=' | b'`' => return None,
                _ => i += 1,
            },
            State::AfterQuotedValue => match b {
                b'>' => return Some(i + 1),
                b'/' => {
                    return if bytes.get(i + 1) == Some(&b'>') {
                        Some(i + 2)
                    } else {
                        None
                    };
                },
                b if is_html_space(b) => {
                    state = State::BeforeAttrName;
                    i += 1;
                },
                _ => return None,
            },
        }
    }
    None
}

fn find_script_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start;
    while j < bytes.len() {
        let rel = bytes[j..].iter().position(|&b| b == b'<')?;
        let k = j + rel;
        let next = *bytes.get(k + 1)?;
        if next == b'!' {
            // `<!--` can enter ScriptDataEscaped / ScriptDataDoubleEscaped; fall back.
            return None;
        }
        if next == b'/' {
            let after_slash = k + 2;
            if after_slash + 6 <= bytes.len() &&
                bytes[after_slash..after_slash + 6].eq_ignore_ascii_case(b"script")
            {
                let after_name = after_slash + 6;
                let delim = *bytes.get(after_name)?;
                if delim == b'>' {
                    return Some(after_name + 1);
                }
                if is_html_space(delim) {
                    return find_end_tag_end(bytes, after_name);
                }
                if delim == b'/' {
                    return None;
                }
            }
            j = after_slash;
        } else {
            j = k + 1;
        }
    }
    None
}

#[derive(JSTraceable)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct PrefetchSink {
    #[no_trace]
    pipeline_id: PipelineId,
    #[no_trace]
    webview_id: WebViewId,
    #[no_trace]
    document_url: ServoUrl,
    #[no_trace]
    base_url: RefCell<Option<ServoUrl>>,
    #[no_trace]
    referrer: Referrer,
    #[no_trace]
    referrer_policy: ReferrerPolicy,
    #[no_trace]
    resource_threads: ResourceThreads,
    prefetching: Cell<bool>,
    /// Added for Sanderling, to choose the size of an image like the real element will.
    document: Dom<Document>,
    /// Added for Sanderling: in a `picture` element, what its `source` elements chose so far.
    picture: RefCell<Option<Option<String>>>,
    /// Added for Sanderling: images that need not be asked for again.
    #[no_trace]
    seen: RefCell<FxHashSet<ServoUrl>>,
    /// Sanderling: origins already preconnected during this prefetch pass so duplicate
    /// `<link rel="preconnect">` hints only fire once.
    #[no_trace]
    preconnected: RefCell<FxHashSet<ImmutableOrigin>>,
    #[no_trace]
    request_client: RequestClient,
}

/// The prefetch tokenizer produces trivial results
#[derive(Clone, Copy, JSTraceable)]
struct PrefetchHandle;

impl TokenSink for PrefetchSink {
    type Handle = PrefetchHandle;

    fn process_token(&self, token: Token, _line_number: u64) -> TokenSinkResult<PrefetchHandle> {
        let tag = match token {
            Token::TagToken(ref tag) => tag,
            _ => return TokenSinkResult::Continue,
        };
        match (tag.kind, &tag.name) {
            (TagKind::StartTag, &local_name!("picture")) => {
                *self.picture.borrow_mut() = Some(None);
                TokenSinkResult::Continue
            },
            (TagKind::EndTag, &local_name!("picture")) => {
                *self.picture.borrow_mut() = None;
                TokenSinkResult::Continue
            },
            (TagKind::StartTag, &local_name!("source")) if self.prefetching.get() => {
                if let Some(chosen) = &mut *self.picture.borrow_mut() &&
                    chosen.is_none()
                {
                    *chosen = self.choose_source(tag);
                }
                TokenSinkResult::Continue
            },
            (TagKind::StartTag, &local_name!("script")) if self.prefetching.get() => {
                // Changed for Sanderling: `nomodule` is for browsers without modules.
                if self.get_attr(tag, local_name!("nomodule")).is_none() &&
                    let Some(url) = self.get_url(tag, local_name!("src"))
                {
                    debug!("Prefetch script {}", url);
                    let cors_setting = self.get_cors_settings(tag, local_name!("crossorigin"));
                    // Added for Sanderling: modules are always asked for with CORS. Without this, a
                    // server that allows other sites only when it sees `Origin` gave an answer
                    // without permission, and the module got that one from the cache.
                    let is_module = self
                        .get_value(tag, local_name!("type"))
                        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("module"));
                    let cors_setting = if is_module {
                        cors_setting.or(Some(CorsSettings::Anonymous))
                    } else {
                        cors_setting
                    };
                    let integrity_metadata = self
                        .get_attr(tag, local_name!("integrity"))
                        .map(|attr| String::from(&attr.value))
                        .unwrap_or_default();
                    let cryptographic_nonce = self
                        .get_attr(tag, local_name!("nonce"))
                        .map(|attr| String::from(&attr.value))
                        .unwrap_or_default();
                    let request = script_fetch_request(
                        self.webview_id,
                        UrlWithBlobClaim::from_url_without_having_claimed_blob(url),
                        cors_setting,
                        ScriptFetchOptions {
                            referrer_policy: self.referrer_policy,
                            integrity_metadata,
                            cryptographic_nonce,
                            fetch_priority: Default::default(),
                            credentials_mode: CredentialsMode::CredentialsSameOrigin,
                            parser_metadata: ParserMetadata::ParserInserted,
                            render_blocking: false,
                        },
                        self.referrer.clone(),
                    )
                    .client(self.request_client.clone())
                    .pipeline_id(Some(self.pipeline_id));
                    let _ = self
                        .resource_threads
                        .send(CoreResourceMsg::Fetch(request, FetchChannels::Prefetch));
                }
                TokenSinkResult::RawData(RawKind::ScriptData)
            },
            (TagKind::StartTag, &local_name!("img")) if self.prefetching.get() => {
                // Changed for Sanderling: Servo gets the `src` of every image, also if it is not
                // needed yet, or never, because another source is chosen.
                if let Some(url) = self.choose_image(tag) &&
                    self.seen.borrow_mut().insert(url.clone())
                {
                    debug!("Prefetch {} {}", tag.name, url);
                    let request = create_a_potential_cors_request(
                        Some(self.webview_id),
                        url,
                        Destination::Image,
                        self.get_cors_settings(tag, local_name!("crossorigin")),
                        None,
                        self.referrer.clone(),
                    )
                    .client(self.request_client.clone())
                    .pipeline_id(Some(self.pipeline_id))
                    .referrer_policy(self.get_referrer_policy(tag, local_name!("referrerpolicy")));

                    let _ = self
                        .resource_threads
                        .send(CoreResourceMsg::Fetch(request, FetchChannels::Prefetch));
                }
                TokenSinkResult::Continue
            },
            (TagKind::StartTag, &local_name!("link")) => {
                // Changed for Sanderling: stylesheets above the first script count too. Without
                // this, images below that script would be asked for before them.
                if let Some(rel) = self.get_attr(tag, local_name!("rel")) {
                    if rel.value.eq_ignore_ascii_case("stylesheet") &&
                        let Some(url) = self.get_url(tag, local_name!("href"))
                    {
                        debug!("Prefetch {} {}", tag.name, url);
                        let cors_setting = self.get_cors_settings(tag, local_name!("crossorigin"));
                        let referrer_policy =
                            self.get_referrer_policy(tag, local_name!("referrerpolicy"));
                        let integrity_metadata = self
                            .get_attr(tag, local_name!("integrity"))
                            .map(|attr| String::from(&attr.value))
                            .unwrap_or_default();

                        // https://html.spec.whatwg.org/multipage/#default-fetch-and-process-the-linked-resource
                        let request = create_a_potential_cors_request(
                            Some(self.webview_id),
                            url,
                            Destination::Style,
                            cors_setting,
                            None,
                            self.referrer.clone(),
                        )
                        .client(self.request_client.clone())
                        .pipeline_id(Some(self.pipeline_id))
                        .referrer_policy(referrer_policy)
                        .integrity_metadata(integrity_metadata);

                        let _ = self
                            .resource_threads
                            .send(CoreResourceMsg::Fetch(request, FetchChannels::Prefetch));
                    } else if rel
                        .value
                        .split_ascii_whitespace()
                        .any(|token| token.eq_ignore_ascii_case("preload")) &&
                        let Some(destination) =
                            self.get_value(tag, local_name!("as")).and_then(|as_attr| {
                                let trimmed = as_attr.trim();
                                if trimmed.eq_ignore_ascii_case("script") {
                                    Some(Destination::Script)
                                } else if trimmed.eq_ignore_ascii_case("style") {
                                    Some(Destination::Style)
                                } else if trimmed.eq_ignore_ascii_case("font") {
                                    Some(Destination::Font)
                                } else {
                                    None
                                }
                            }) &&
                        self.get_value(tag, local_name!("media")).is_none_or(|media| {
                            media.trim().is_empty() ||
                                MediaList::matches_environment(&self.document, media)
                        }) &&
                        let Some(href) = self.get_value(tag, local_name!("href")) &&
                        !href.is_empty() &&
                        let Some(url) = self.parse_url(href) &&
                        self.seen.borrow_mut().insert(url.clone())
                    {
                        // Sanderling: speculatively prefetch `<link rel="preload" as="script"|"style"|"font">`
                        // during early HTML chunk scanning so `HttpCache` warms immediately.
                        debug!("Prefetch preload ({:?}) {}", destination, url);
                        let cors_setting = self.get_cors_settings(tag, local_name!("crossorigin"));
                        let referrer_policy =
                            self.get_referrer_policy(tag, local_name!("referrerpolicy"));
                        let integrity_metadata = self
                            .get_attr(tag, local_name!("integrity"))
                            .map(|attr| String::from(&attr.value))
                            .unwrap_or_default();
                        let cryptographic_nonce = self
                            .get_attr(tag, local_name!("nonce"))
                            .map(|attr| String::from(&attr.value))
                            .unwrap_or_default();

                        let request = create_a_potential_cors_request(
                            Some(self.webview_id),
                            url,
                            destination,
                            cors_setting,
                            None,
                            self.referrer.clone(),
                        )
                        .client(self.request_client.clone())
                        .pipeline_id(Some(self.pipeline_id))
                        .origin(self.document.origin().immutable().clone())
                        .referrer_policy(referrer_policy)
                        .integrity_metadata(integrity_metadata)
                        .cryptographic_nonce_metadata(cryptographic_nonce);

                        let _ = self
                            .resource_threads
                            .send(CoreResourceMsg::Fetch(request, FetchChannels::Prefetch));
                    } else if rel
                        .value
                        .split_ascii_whitespace()
                        .any(|token| token.eq_ignore_ascii_case("preconnect")) &&
                        let Some(href) = self.get_value(tag, local_name!("href")) &&
                        !href.is_empty() &&
                        let Some(url) = self.parse_url(href) &&
                        matches!(url.scheme(), "http" | "https") &&
                        self.preconnected.borrow_mut().insert(url.origin())
                    {
                        // Sanderling: speculatively fire `<link rel="preconnect">` during HTML
                        // prefetch scanning (matching `HTMLLinkElement::handle_preconnect_url`).
                        debug!("Prefetch preconnect {}", url);
                        let request = RequestBuilder::new(
                            Some(self.webview_id),
                            UrlWithBlobClaim::from_url_without_having_claimed_blob(url),
                            Referrer::NoReferrer,
                        )
                        .origin(self.document.origin().immutable().clone())
                        .pipeline_id(Some(self.pipeline_id));

                        let _ = self
                            .resource_threads
                            .send(CoreResourceMsg::Fetch(request, FetchChannels::Preconnect));
                    }
                }
                TokenSinkResult::Continue
            },
            (TagKind::StartTag, &local_name!("script")) => {
                TokenSinkResult::RawData(RawKind::ScriptData)
            },
            (TagKind::EndTag, &local_name!("script")) => {
                // After the first script tag, the main parser is blocked, so it's worth prefetching.
                self.prefetching.set(true);
                TokenSinkResult::Script(PrefetchHandle)
            },
            (TagKind::StartTag, &local_name!("base")) => {
                if let Some(url) = self.get_url(tag, local_name!("href")) &&
                    self.base_url.borrow().is_none()
                {
                    debug!("Setting base {}", url);
                    *self.base_url.borrow_mut() = Some(url);
                }
                TokenSinkResult::Continue
            },
            _ => TokenSinkResult::Continue,
        }
    }
}

impl PrefetchSink {
    fn get_value<'a>(&'a self, tag: &'a Tag, name: LocalName) -> Option<&'a str> {
        self.get_attr(tag, name).map(|attr| &*attr.value)
    }

    fn choose_source(&self, tag: &Tag) -> Option<String> {
        SourceSet::from_source_attributes(
            &self.document,
            self.get_value(tag, local_name!("srcset"))?,
            self.get_value(tag, local_name!("sizes"))
                .unwrap_or_default(),
            self.get_value(tag, local_name!("media")),
            self.get_value(tag, local_name!("type")),
        )?
        .select_image_source_from_source_set(&self.document)
        .map(|(url, _)| url.0)
    }

    fn choose_image(&self, tag: &Tag) -> Option<ServoUrl> {
        if self
            .get_value(tag, local_name!("loading"))
            .is_some_and(|loading| loading.eq_ignore_ascii_case("lazy"))
        {
            return None;
        }
        if let Some(Some(chosen)) = &*self.picture.borrow() {
            return self.parse_url(chosen);
        }
        let Some(srcset) = self.get_value(tag, local_name!("srcset")) else {
            return self.get_url(tag, local_name!("src"));
        };
        let source_set = SourceSet::create_source_set(
            self.get_value(tag, local_name!("src")).unwrap_or_default(),
            srcset,
            self.get_value(tag, local_name!("sizes"))
                .unwrap_or_default(),
            &self.document,
        );
        if source_set.image_sources.is_empty() {
            return None;
        }
        let (url, _) = source_set.select_image_source_from_source_set(&self.document)?;
        self.parse_url(&url.0)
    }

    fn get_attr<'a>(&'a self, tag: &'a Tag, name: LocalName) -> Option<&'a Attribute> {
        tag.attrs.iter().find(|attr| attr.name.local == name)
    }

    fn get_url(&self, tag: &Tag, name: LocalName) -> Option<ServoUrl> {
        self.parse_url(self.get_value(tag, name)?)
    }

    fn parse_url(&self, url: &str) -> Option<ServoUrl> {
        let base_url = self.base_url.borrow();
        let base = base_url.as_ref().unwrap_or(&self.document_url);
        ServoUrl::parse_with_base(Some(base), url).ok()
    }

    fn get_referrer_policy(&self, tag: &Tag, name: LocalName) -> ReferrerPolicy {
        self.get_attr(tag, name)
            .map(|attr| ReferrerPolicy::from(&*attr.value))
            .unwrap_or(self.referrer_policy)
    }

    fn get_cors_settings(&self, tag: &Tag, name: LocalName) -> Option<CorsSettings> {
        let attr = self.get_attr(tag, name)?;
        determine_cors_settings_for_token(&attr.value)
    }
}
