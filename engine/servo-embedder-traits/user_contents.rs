/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use malloc_size_of::MallocSizeOfOps;
use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_base::id::WebViewId;
use url::Url;

use crate::match_pattern;
pub use crate::match_pattern::{InvalidMatchPattern, MatchPattern};

static USER_CONTENT_MANAGER_ID: AtomicU32 = AtomicU32::new(1);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct UserContentManagerId(u32);

impl UserContentManagerId {
    pub fn next() -> Self {
        Self(USER_CONTENT_MANAGER_ID.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Clone, Debug, Default, Deserialize, MallocSizeOf, Serialize)]
pub struct UserContents {
    pub scripts: Vec<UserScript>,
    pub stylesheets: Vec<UserStyleSheet>,
}

impl UserContents {
    pub fn new() -> Self {
        UserContents::default()
    }
}

static USER_STYLE_SHEET_ID: AtomicU32 = AtomicU32::new(1);

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct UserStyleSheetId(u32);

impl UserStyleSheetId {
    fn next() -> Self {
        UserStyleSheetId(USER_STYLE_SHEET_ID.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Clone, Debug, Deserialize, MallocSizeOf, Serialize)]
pub struct UserStyleSheet {
    id: UserStyleSheetId,
    /// Sanderling: shared, because each change to the list copies all of it, once for each thread.
    #[conditional_malloc_size_of]
    source: Arc<String>,
    url: Url,
    #[ignore_malloc_size_of = "small"]
    filter: Option<UserScriptFilter>,
}

impl UserStyleSheet {
    /// Create a new `UserStyleSheet` for the given source and url representing its location. The
    /// `url` can be a local file url.
    pub fn new(source: String, url: Url) -> Self {
        Self {
            id: UserStyleSheetId::next(),
            source: Arc::new(source),
            url,
            filter: None,
        }
    }

    /// Sanderling: uses this stylesheet only on the pages that the filter lets through.
    pub fn with_filter(mut self, filter: UserScriptFilter) -> Self {
        self.filter = Some(filter);
        self
    }

    /// Sanderling: the pages this stylesheet is for, or `None` if it is for all of them.
    pub fn filter(&self) -> Option<&UserScriptFilter> {
        self.filter.as_ref()
    }

    #[doc(hidden)]
    pub fn id(&self) -> UserStyleSheetId {
        self.id
    }

    /// Return a reference to the source string of this `UserStyleSheet`.
    pub fn source(&self) -> &String {
        &self.source
    }

    /// Return the source url of this `UserStyleSheet`.
    pub fn url(&self) -> Url {
        self.url.clone()
    }
}

static USER_SCRIPT_ID: AtomicU32 = AtomicU32::new(1);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct UserScriptId(u32);

impl UserScriptId {
    fn next() -> Self {
        UserScriptId(USER_SCRIPT_ID.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct UserScript {
    id: UserScriptId,
    script: Arc<String>,
    source_file: Option<PathBuf>,
    world: Option<UserScriptWorld>,
    run_at: UserScriptRunAt,
    filter: Option<UserScriptFilter>,
    now_in: Option<WebViewId>,
}

/// Sanderling: when a [`UserScript`] runs, as in the `run_at` key of an extension's manifest.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum UserScriptRunAt {
    /// Once there is a `<head>`, before the page's own scripts.
    #[default]
    DocumentStart,
    /// Once the document is parsed.
    DocumentEnd,
    /// Soon after that. The page may still be loading images.
    DocumentIdle,
}

/// Sanderling: a JavaScript global of its own, apart from the page's, for one extension's scripts.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct UserScriptWorld {
    /// Scripts with the same name share a world.
    pub name: String,
    /// Runs once in each document, when the world is made and before its first script.
    pub prelude: Arc<String>,
    /// Whether this is not a world of its own but the page's. For an extension's own pages, whose
    /// scripts can then talk to the embedder too.
    pub in_page: bool,
}

/// Sanderling: the pages that a [`UserScript`] or [`UserStyleSheet`] is for.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct UserScriptFilter {
    pub matches: Vec<MatchPattern>,
    pub exclude_matches: Vec<MatchPattern>,
    /// If there are any, the whole URL has to match one of these, where `*` is any run of
    /// characters and `?` is any one character.
    pub include_globs: Vec<String>,
    pub exclude_globs: Vec<String>,
    /// Whether to run in frames as well as at the top level.
    pub all_frames: bool,
    /// Whether a URL that matches one of `include_globs` need not match one of `matches`.
    pub globs_are_enough: bool,
    /// If this is set, the page's site also has to be one of these. For scripts that an extension
    /// adds while it runs, which must not reach further than its permissions.
    pub sites: Option<Vec<MatchPattern>>,
    /// Which documents without an address of their own this is for as well.
    pub fallback: UserScriptFallback,
}

/// Sanderling: the documents with an address such as `about:blank` that a [`UserScriptFilter`]
/// looks at another address for.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum UserScriptFallback {
    #[default]
    None,
    /// Those with `about:`, by the address of the page that they belong to.
    Creator,
    /// Also those with `blob:` and `data:`, and sandboxed ones, by the site that made them.
    Origin,
}

/// Sanderling: the addresses that count for a document that has none of its own.
#[derive(Clone, Debug, Default)]
pub struct InheritedAddresses {
    /// Of the page that this document belongs to, if both have the same origin.
    pub creator: Option<Url>,
    /// Of the site that made this document, even if the document may not reach it.
    pub origin: Option<Url>,
}

impl InheritedAddresses {
    /// Whether documents with this URL have none that says whose they are.
    pub fn are_for(url: &Url) -> bool {
        matches!(url.scheme(), "about" | "blob" | "data")
    }

    /// The address that decides what may be done in the document.
    pub fn site<'a>(&'a self, url: &'a Url) -> &'a Url {
        match &self.origin {
            Some(origin) if Self::are_for(url) => origin,
            _ => url,
        }
    }

    fn for_filter<'a>(&'a self, url: &'a Url, fallback: UserScriptFallback) -> &'a Url {
        match fallback {
            UserScriptFallback::None => url,
            UserScriptFallback::Creator if url.scheme() == "about" => {
                self.creator.as_ref().unwrap_or(url)
            },
            UserScriptFallback::Creator => url,
            UserScriptFallback::Origin => self.site(url),
        }
    }
}

impl UserScript {
    /// Runs this script in an isolated world, apart from the page's scripts.
    pub fn in_world(mut self, world: UserScriptWorld) -> Self {
        self.world = Some(world);
        self
    }

    pub fn with_run_at(mut self, run_at: UserScriptRunAt) -> Self {
        self.run_at = run_at;
        self
    }

    pub fn with_filter(mut self, filter: UserScriptFilter) -> Self {
        self.filter = Some(filter);
        self
    }

    /// Runs this script right away in the documents that this web view has now, and in no others.
    /// It does not stay in the [`UserContents`], so it need not be removed.
    pub fn now_in(mut self, webview: WebViewId) -> Self {
        self.now_in = Some(webview);
        self
    }

    pub fn wanted_now_in(&self) -> Option<WebViewId> {
        self.now_in
    }

    pub fn world(&self) -> Option<&UserScriptWorld> {
        self.world.as_ref()
    }

    pub fn run_at(&self) -> UserScriptRunAt {
        self.run_at
    }

    /// Whether this script runs on a document with this URL.
    pub fn applies_to(
        &self,
        url: &Url,
        inherited: &InheritedAddresses,
        is_top_level: bool,
    ) -> bool {
        self.filter
            .as_ref()
            .is_none_or(|filter| filter.applies_to(url, inherited, is_top_level))
    }
}

impl UserScriptFilter {
    fn is_included(&self, url: &Url) -> bool {
        let matches = self.matches.iter().any(|pattern| pattern.matches(url));
        let has_glob = self
            .include_globs
            .iter()
            .any(|glob| match_pattern::matches_glob(glob, url.as_str()));
        if self.globs_are_enough {
            matches || has_glob
        } else {
            matches && (self.include_globs.is_empty() || has_glob)
        }
    }

    pub fn applies_to(
        &self,
        url: &Url,
        inherited: &InheritedAddresses,
        is_top_level: bool,
    ) -> bool {
        // Files are not for extensions unless the user says so, as in Chrome. There is no way to yet.
        let is_file = url.scheme() == "file" || inherited.site(url).scheme() == "file";
        let url = inherited.for_filter(url, self.fallback);
        let matches_glob = |glob: &String| match_pattern::matches_glob(glob, url.as_str());
        !is_file &&
            (is_top_level || self.all_frames) &&
            self.sites
                .as_ref()
                .is_none_or(|sites| sites.iter().any(|site| site.matches_site(url))) &&
            self.is_included(url) &&
            !self
                .exclude_matches
                .iter()
                .any(|pattern| pattern.matches(url)) &&
            !self.exclude_globs.iter().any(matches_glob)
    }
}

impl UserScript {
    /// Create a new `UserStyleSheet` for the given source string and an optional `PathBuf` representing
    /// the location of the script on disk.
    pub fn new(script: String, source_file: Option<PathBuf>) -> Self {
        Self {
            id: UserScriptId::next(),
            script: Arc::new(script),
            source_file,
            world: None,
            run_at: UserScriptRunAt::default(),
            filter: None,
            now_in: None,
        }
    }

    #[doc(hidden)]
    pub fn id(&self) -> UserScriptId {
        self.id
    }

    /// Returns the optional path that represents the location of this `UserScript`.
    pub fn source_file(&self) -> Option<PathBuf> {
        self.source_file.clone()
    }

    // Returns a reference to the source string of this `UserScript`.
    pub fn script(&self) -> &String {
        &self.script
    }

    /// Sanderling: the same source, to keep.
    pub fn shared_script(&self) -> &Arc<String> {
        &self.script
    }
}

// Maybe we should implement `MallocSizeOf` for `PathBuf` in `malloc_size_of` crate?
impl malloc_size_of::MallocSizeOf for UserScript {
    fn size_of(&self, ops: &mut MallocSizeOfOps) -> usize {
        let mut sum = 0;
        sum += self.id.0.size_of(ops);
        sum += self.script.size_of(ops);
        if let Some(path) = &self.source_file {
            sum += unsafe { ops.malloc_size_of(path.as_path()) };
        }
        sum
    }
}

impl<T: Into<String>> From<T> for UserScript {
    fn from(script: T) -> Self {
        UserScript::new(script.into(), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_and_files() {
        let mut filter = UserScriptFilter {
            matches: vec!["<all_urls>".parse().unwrap()],
            ..UserScriptFilter::default()
        };
        let applies = |filter: &UserScriptFilter, url: &str| {
            filter.applies_to(
                &Url::parse(url).unwrap(),
                &InheritedAddresses::default(),
                true,
            )
        };
        assert!(applies(&filter, "https://bank.test/a"));
        assert!(!applies(&filter, "file:///home/a.html"));

        // The permissions of the extension decide, not what its script asks for.
        filter.sites = Some(vec!["https://*.example.com/*".parse().unwrap()]);
        assert!(applies(&filter, "https://www.example.com/a?b"));
        assert!(!applies(&filter, "https://bank.test/a"));
        filter.sites = Some(Vec::new());
        assert!(!applies(&filter, "https://www.example.com/"));

        // Nor do globs that are enough by themselves reach further, or documents that files made.
        filter.globs_are_enough = true;
        filter.include_globs = vec!["*".to_owned()];
        assert!(!applies(&filter, "https://www.example.com/"));
        filter.sites = None;
        assert!(applies(&filter, "https://www.example.com/"));
        assert!(!applies(&filter, "file:///home/a.html"));
        let file = InheritedAddresses {
            creator: None,
            origin: Some(Url::parse("file:///home/a.html").unwrap()),
        };
        let blank = Url::parse("about:blank").unwrap();
        for fallback in [
            UserScriptFallback::None,
            UserScriptFallback::Creator,
            UserScriptFallback::Origin,
        ] {
            filter.fallback = fallback;
            assert!(!filter.applies_to(&blank, &file, true));
        }
    }
}
