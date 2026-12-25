/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: pages whose address leads to another site.
//!
//! When pages have processes of their own, the process that asked for such a page must not get it,
//! as that would let it become any site. The page's script thread asks the constellation to load
//! the new address instead, which picks the right process. What the redirect allows is noted here
//! by the network code, so that the process has no say in it. All of this is in the browser's
//! process.

use std::collections::HashMap;
use std::sync::LazyLock;

use parking_lot::Mutex;
use servo_base::id::PipelineId;
use servo_config::opts;
use servo_url::ServoUrl;
use servo_url::origin::EXTENSION_SCHEME;

use crate::ReferrerPolicy;
use crate::blob_url_store::UrlWithBlobClaim;
use crate::pub_domains::registered_domain_name;

/// Where the address of a page leads, and how to go there.
#[derive(Clone, Debug)]
pub struct PageRedirect {
    pub url: ServoUrl,
    pub referrer: Option<ServoUrl>,
    pub referrer_policy: ReferrerPolicy,
    /// Whether to send the same method and body again.
    pub keeps_body: bool,
    /// The addresses until now, the first one first.
    pub url_list: Vec<UrlWithBlobClaim>,
}

#[derive(Default)]
struct Notes {
    /// Redirects that nobody has followed yet.
    redirects: HashMap<PipelineId, PageRedirect>,
    /// How pages that are loading got to their address, if redirects led there.
    earlier_urls: HashMap<PipelineId, Vec<UrlWithBlobClaim>>,
}

static NOTES: LazyLock<Mutex<Notes>> = LazyLock::new(Default::default);

/// Whether a page at `from` that is redirected to `to` has to go on in another process.
pub fn changes_process(from: &ServoUrl, to: &ServoUrl) -> bool {
    opts::get().multiprocess && is_other_site(from, to)
}

fn is_other_site(from: &ServoUrl, to: &ServoUrl) -> bool {
    let is_extension = |url: &ServoUrl| url.scheme() == EXTENSION_SCHEME;
    (matches!(to.scheme(), "http" | "https") || is_extension(to)) &&
        (is_extension(from) != is_extension(to) ||
            registered_domain_name(from) != registered_domain_name(to))
}

/// Notes where the address of a page leads.
pub fn note(page: PipelineId, redirect: PageRedirect) {
    NOTES.lock().redirects.insert(page, redirect);
}

/// The redirect of this page, if there is one.
pub fn take(page: PipelineId) -> Option<PageRedirect> {
    NOTES.lock().redirects.remove(&page)
}

/// Notes the addresses that led to the one of this page. Call this before the page can load.
pub fn note_earlier_urls(page: PipelineId, urls: Vec<UrlWithBlobClaim>) {
    NOTES.lock().earlier_urls.insert(page, urls);
}

pub fn earlier_urls(page: PipelineId) -> Vec<UrlWithBlobClaim> {
    let notes = NOTES.lock();
    notes.earlier_urls.get(&page).cloned().unwrap_or_default()
}

/// Call this when the page is gone.
pub fn forget(page: PipelineId) {
    let mut notes = NOTES.lock();
    notes.redirects.remove(&page);
    notes.earlier_urls.remove(&page);
}

#[test]
fn other_sites() {
    // Has the list of domains.
    use servo_default_resources as _;

    let is_other = |from: &str, to: &str| {
        is_other_site(
            &ServoUrl::parse(from).unwrap(),
            &ServoUrl::parse(to).unwrap(),
        )
    };
    assert!(!is_other("http://a.com/", "https://www.a.com/x"));
    assert!(!is_other("http://127.0.0.1:1/", "http://127.0.0.1:2/"));
    assert!(!is_other("http://a.com/", "data:text/html,a"));
    assert!(is_other("http://a.com/", "https://b.com/"));
    assert!(is_other("http://127.0.0.1/", "http://localhost/"));
    assert!(is_other("http://abc/", "chrome-extension://abc/a.html"));
}
