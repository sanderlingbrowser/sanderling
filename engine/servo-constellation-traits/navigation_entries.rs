/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what the Navigation API tells a page about the places it was at.
//! <https://html.spec.whatwg.org/multipage/#navigation-api>

use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_base::id::PipelineId;
use servo_url::ServoUrl;
pub use uuid::Uuid;

/// How an entry is recognized.
#[derive(Clone, Copy, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct NavigationEntryId {
    /// The place in the list. It stays when the entry is replaced.
    pub key: Uuid,
    /// The entry itself.
    pub id: Uuid,
}

impl NavigationEntryId {
    #[expect(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            key: Uuid::new_v4(),
            id: Uuid::new_v4(),
        }
    }

    /// For an entry that takes the place of this one.
    pub fn replacing(&self) -> Self {
        Self {
            key: self.key,
            id: Uuid::new_v4(),
        }
    }
}

/// What a page has kept with an entry, as `StructuredSerializeForStorage()` gives it.
pub type NavigationState = Option<Vec<u8>>;

/// <https://html.spec.whatwg.org/multipage/#session-history-entry>
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct NavigationEntry {
    pub id: NavigationEntryId,
    pub url: ServoUrl,
    /// The page that shows it, or that did when it was last there.
    pub document: PipelineId,
    pub state: NavigationState,
}

/// <https://html.spec.whatwg.org/multipage/#navigationtype>
#[derive(Clone, Copy, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub enum NavigationKind {
    Push,
    Replace,
    Reload,
    Traverse,
}

/// How a page came to be shown. <https://html.spec.whatwg.org/multipage/#navigationactivation>
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct NavigationActivationInfo {
    /// The entry before, if it is of the same origin.
    pub from: Option<NavigationEntry>,
    /// The entry that the page was opened with.
    pub entry: NavigationEntryId,
    pub kind: NavigationKind,
}

/// The entries of one origin that follow each other, for the page that is at one of them.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct NavigationEntries {
    pub entries: Vec<NavigationEntry>,
    pub current: usize,
    pub activation: Option<NavigationActivationInfo>,
}
