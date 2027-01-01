/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what the pages that are open have asked for with `Cross-Origin-Embedder-Policy` and
//! `Cross-Origin-Opener-Policy`.
//!
//! A page in a frame has to fit the page around it, and a page that takes the place of another one
//! can ask not to have anything to do with the windows of that one. Those pages can be in other
//! processes. So the network code notes here what the server of each page has said, and compares
//! them. All of this is in the browser's process, and no page has a say in it.
//!
//! It is also noted here which pages send Global Privacy Control, the wish that the user's data is
//! neither sold nor shared: <https://w3c.github.io/gpc/>

use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use content_security_policy::sandboxing_directive::SandboxingFlagSet;
use parking_lot::Mutex;
use servo_base::id::PipelineId;
use servo_url::ImmutableOrigin;

use crate::opener_policy::{Before, OpenerPolicy, needs_new_group};
use crate::policy_container::EmbedderPolicyValue;

/// Whether pages that are isolated get shared memory, and hear that they are isolated. Off, no page
/// ever does. Only the browser's process looks at this.
pub static SHARES_MEMORY: AtomicBool = AtomicBool::new(true);

/// Whether pages that are opened from now on send Global Privacy Control. Only the browser's process
/// looks at this.
static PRIVACY_CONTROL: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug)]
pub struct PagePolicy {
    pub origin: ImmutableOrigin,
    pub embedder: EmbedderPolicyValue,
    /// Always the default for a page in a frame.
    pub opener: OpenerPolicy,
    /// Whether the page's process is only for pages that belong together and have asked for that,
    /// see [`settle`].
    pub is_isolated: bool,
}

/// A page of a whole tab that is on its way there.
#[derive(Clone, Debug, Default)]
struct Arrival {
    /// What was there before, or the last address on the way that led elsewhere. `None` if nothing
    /// was.
    before: Option<Before>,
    /// Whether the last page that was there before was isolated.
    was_isolated: bool,
    needs_new_group: bool,
    /// Whether what has opened its window has restricted what pages there may do.
    is_sandboxed: bool,
}

#[derive(Default)]
struct Pages {
    policies: HashMap<PipelineId, PagePolicy>,
    /// The page around each page in a frame.
    parents: HashMap<PipelineId, PipelineId>,
    /// Pages that take the place of others in a tab.
    arrivals: HashMap<PipelineId, Arrival>,
    /// Frames that may not lead to other apps on the computer as they want.
    app_links: HashMap<PipelineId, AppLinks>,
    /// Whether these send Global Privacy Control.
    privacy_controls: HashMap<PipelineId, bool>,
}

/// Whether a page may lead to other apps on the computer, such as with a `mailto:` address.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum AppLinks {
    #[default]
    Allowed,
    /// Only after the user has clicked or pressed a key.
    AfterPress,
    Never,
}

impl AppLinks {
    /// For a frame with these restrictions.
    ///
    /// <https://html.spec.whatwg.org/multipage/#hand-off-to-external-software>
    pub fn for_frame(flags: SandboxingFlagSet) -> Self {
        // The names are those of the crate.
        if !flags.contains(
            SandboxingFlagSet::SANBOXED_CUSTOM_PROTOCOLS_NAVIGATION_BROWSING_CONTEXT_FLAG,
        ) {
            Self::Allowed
        } else if flags.contains(
            SandboxingFlagSet::SANDBOXED_TOP_LEVEL_NAVIGATION_WITH_USER_ACTIVATION_BROWSING_CONTEXT_FLAG,
        ) {
            Self::Never
        } else {
            Self::AfterPress
        }
    }
}

impl Pages {
    fn top(&self, mut page: PipelineId) -> PipelineId {
        while let Some(parent) = self.parents.get(&page) {
            page = *parent;
        }
        page
    }
}

static PAGES: LazyLock<Mutex<Pages>> = LazyLock::new(Default::default);

/// Notes a new page. Call this before it can load. A page without a server, such as `about:blank`,
/// takes over the policies of the page that it is `from`.
pub fn open(page: PipelineId, parent: Option<PipelineId>, from: Option<PipelineId>) {
    let mut pages = PAGES.lock();
    if let Some(parent) = parent {
        pages.parents.insert(page, parent);
    }
    let Some(from) = from else {
        return;
    };
    if let Some(mut policy) = pages.policies.get(&from).cloned() {
        // The windows of a page follow what the page of the whole tab says, if it is of the same
        // origin.
        policy.opener = (pages.policies.get(&pages.top(from)))
            .filter(|top| parent.is_none() && top.origin == policy.origin)
            .map(|top| top.opener)
            .unwrap_or_default();
        policy.is_isolated &= policy.opener == OpenerPolicy::SameOriginPlusCoep;
        pages.policies.insert(page, policy);
    }
}

/// Notes that a page of a whole tab is to take the place of `before`. Call this before the page can
/// load.
pub fn replaces(
    page: PipelineId,
    before: PipelineId,
    is_initial_blank: bool,
    is_sandboxed: bool,
) {
    let mut pages = PAGES.lock();
    let mut arrival = match pages.policies.get(&before) {
        Some(policy) => Arrival {
            before: Some(Before {
                origin: policy.origin.clone(),
                opener: policy.opener,
                is_initial_blank,
            }),
            was_isolated: policy.is_isolated,
            ..Default::default()
        },
        // An error, for which nothing has changed. The page before that one counts.
        None => pages.arrivals.get(&before).cloned().unwrap_or_default(),
    };
    arrival.is_sandboxed = is_sandboxed;
    pages.arrivals.insert(page, arrival);
}

/// Notes that the address of a page of a whole tab has led to another site, where `page` now goes on
/// in its place. Call this before the page can load.
pub fn goes_on(page: PipelineId, redirected: PipelineId) {
    let mut pages = PAGES.lock();
    if let Some(arrival) = pages.arrivals.get(&redirected).cloned() {
        pages.arrivals.insert(page, arrival);
    }
}

/// Notes what the server of a page has said, or that of an address which led elsewhere. Returns
/// false if the page must not be shown.
pub fn note(page: PipelineId, policy: PagePolicy) -> bool {
    let mut pages = PAGES.lock();
    if !pages.parents.contains_key(&page) {
        let arrival = pages.arrivals.entry(page).or_default();
        if arrival.is_sandboxed && policy.opener != OpenerPolicy::UnsafeNone {
            return false;
        }
        let is_initial_blank = (arrival.before.as_ref()).is_some_and(|it| it.is_initial_blank);
        arrival.needs_new_group |=
            needs_new_group(arrival.before.as_ref(), &policy.origin, policy.opener);
        arrival.before = Some(Before {
            origin: policy.origin.clone(),
            opener: policy.opener,
            is_initial_blank,
        });
    }
    pages.policies.insert(page, policy);
    true
}

/// Decides whether a page is isolated, once its process is known. That is so if it `has_moved` to a
/// process of its own, or if it stays with an isolated page that it fits. Call this for each page
/// whose answer has come.
///
/// <https://html.spec.whatwg.org/multipage/#cross-origin-isolation-mode>
pub fn settle(page: PipelineId, has_moved: bool) -> bool {
    let mut pages = PAGES.lock();
    let pages = &mut *pages;
    let is_in_frame = pages.parents.contains_key(&page);
    let stays_isolated = (pages.arrivals.get(&page))
        .is_some_and(|arrival| arrival.was_isolated && !arrival.needs_new_group);
    let Some(policy) = pages.policies.get_mut(&page) else {
        return false;
    };
    policy.is_isolated = SHARES_MEMORY.load(Ordering::Relaxed) &&
        !is_in_frame &&
        policy.opener == OpenerPolicy::SameOriginPlusCoep &&
        (has_moved || stays_isolated);
    policy.is_isolated
}

/// What is known about this page so far.
pub fn of(page: PipelineId) -> Option<PagePolicy> {
    PAGES.lock().policies.get(&page).cloned()
}

/// Whether this page of a whole tab must not have anything to do with the windows that knew the page
/// before it.
pub fn is_new_group_needed(page: PipelineId) -> bool {
    let pages = PAGES.lock();
    pages.arrivals.get(&page).is_some_and(|arrival| arrival.needs_new_group)
}

/// Notes what the frame around a page allows. Call this before the page can load.
pub fn limit_app_links(page: PipelineId, app_links: AppLinks) {
    if app_links != AppLinks::Allowed {
        PAGES.lock().app_links.insert(page, app_links);
    }
}

pub fn app_links(page: PipelineId) -> AppLinks {
    PAGES.lock().app_links.get(&page).copied().unwrap_or_default()
}

/// Chooses whether pages that are opened from now on send Global Privacy Control.
pub fn turn_privacy_control(is_on: bool) {
    PRIVACY_CONTROL.store(is_on, Ordering::Relaxed);
}

pub fn is_privacy_control_on() -> bool {
    PRIVACY_CONTROL.load(Ordering::Relaxed)
}

/// Notes whether a page sends Global Privacy Control, and returns that. It is as with the page that
/// it is `from`: the one around it, or the one that has opened its window for the empty page there.
/// A page of a whole tab, and a service worker, goes by what the user has chosen now, and stays with
/// it: its scripts and its requests must not say different things. Call this before the page can
/// load.
///
/// <https://w3c.github.io/gpc/>
pub fn settle_privacy_control(page: PipelineId, from: Option<PipelineId>) -> bool {
    let mut pages = PAGES.lock();
    let is_on = from
        .and_then(|from| pages.privacy_controls.get(&from).copied())
        .unwrap_or_else(is_privacy_control_on);
    pages.privacy_controls.insert(page, is_on);
    is_on
}

/// Whether requests of this page send Global Privacy Control. Those of no page, or of one that is
/// gone, go by what the user has chosen now.
pub fn sends_privacy_control(page: Option<PipelineId>) -> bool {
    page.and_then(|page| PAGES.lock().privacy_controls.get(&page).copied())
        .unwrap_or_else(is_privacy_control_on)
}

/// Whether this is a page in a frame.
pub fn is_in_frame(page: PipelineId) -> bool {
    PAGES.lock().parents.contains_key(&page)
}

/// Notes that `page` is to take over the answer that has come for `other`.
pub fn take_over(page: PipelineId, other: PipelineId) {
    let mut pages = PAGES.lock();
    if let Some(policy) = pages.policies.get(&other).cloned() {
        pages.policies.insert(page, policy);
    }
}

/// The policy of the page around this one, if this one is in a frame.
pub fn around(page: PipelineId) -> Option<PagePolicy> {
    let pages = PAGES.lock();
    pages.policies.get(pages.parents.get(&page)?).cloned()
}

/// Call this when the page is gone.
pub fn forget(page: PipelineId) {
    let mut pages = PAGES.lock();
    pages.policies.remove(&page);
    pages.parents.remove(&page);
    pages.arrivals.remove(&page);
    pages.app_links.remove(&page);
    pages.privacy_controls.remove(&page);
}
