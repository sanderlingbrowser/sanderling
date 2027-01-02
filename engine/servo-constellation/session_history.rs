/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cmp::PartialEq;
use std::fmt;

use embedder_traits::ViewportDetails;
use log::debug;
use rustc_hash::FxHashMap;
use servo_base::id::{BrowsingContextId, HistoryStateId, PipelineId, WebViewId};
use servo_constellation_traits::LoadData;
use servo_constellation_traits::navigation_entries::{
    NavigationActivationInfo, NavigationEntries, NavigationEntry, NavigationEntryId, NavigationKind,
    Uuid,
};
use servo_url::{ImmutableOrigin, ServoUrl};

use crate::browsingcontext::NewBrowsingContextInfo;

/// Represents the joint session history
/// <https://html.spec.whatwg.org/multipage/#joint-session-history>
#[derive(Debug)]
pub struct JointSessionHistory {
    /// Diffs used to traverse to past entries. Oldest entries are at the back,
    /// the most recent entries are at the front.
    pub past: Vec<SessionHistoryDiff>,

    /// Diffs used to traverse to future entries. Oldest entries are at the back,
    /// the most recent entries are at the front.
    pub future: Vec<SessionHistoryDiff>,

    /// Added for Sanderling: the entries of each browsing context by themselves, for the Navigation
    /// API. Every diff leads from one entry of its browsing context to the next.
    places: FxHashMap<BrowsingContextId, Places>,

    /// Added for Sanderling: browsing contexts that have lost entries because another one has a new
    /// one. Their pages do not know that yet.
    shortened: Vec<BrowsingContextId>,
}

/// Added for Sanderling: the entries of one browsing context.
#[derive(Debug, Default)]
struct Places {
    entries: Vec<Place>,
    activation: Option<(Option<Place>, NavigationEntryId, NavigationKind)>,
}

/// Added for Sanderling: one entry of a browsing context.
#[derive(Clone, Debug)]
pub struct Place {
    pub entry: NavigationEntry,
    /// A page only hears of entries of its own origin.
    pub origin: ImmutableOrigin,
    pub is_initial_about_blank: bool,
}

impl JointSessionHistory {
    pub fn new() -> JointSessionHistory {
        JointSessionHistory {
            past: Vec::new(),
            future: Vec::new(),
            places: Default::default(),
            shortened: Default::default(),
        }
    }

    pub fn history_length(&self) -> usize {
        self.past.len() + 1 + self.future.len()
    }

    /// Changed for Sanderling: `place` is the new entry.
    pub fn push_diff(&mut self, diff: SessionHistoryDiff, place: Place) -> Vec<SessionHistoryDiff> {
        debug!("pushing a past entry; removing future");
        let currents: Vec<_> = (self.places.keys())
            .map(|context_id| (*context_id, self.current_place(*context_id)))
            .collect();
        for (context_id, current) in currents {
            if let Some(places) = self.places.get_mut(&context_id) {
                if places.entries.len() > current + 1 && context_id != diff.browsing_context_id() {
                    self.shortened.push(context_id);
                }
                places.entries.truncate(current + 1);
            }
        }
        let places = self.places.entry(diff.browsing_context_id()).or_default();
        places.entries.push(place);
        self.past.push(diff);
        std::mem::take(&mut self.future)
    }

    /// Added for Sanderling: see [`Self::shortened`].
    pub fn take_shortened(&mut self) -> Vec<BrowsingContextId> {
        std::mem::take(&mut self.shortened)
    }

    pub fn replace_reloader(&mut self, old_reloader: NeedsToReload, new_reloader: NeedsToReload) {
        for diff in self.past.iter_mut().chain(self.future.iter_mut()) {
            diff.replace_reloader(&old_reloader, &new_reloader);
        }
    }

    pub fn replace_history_state(
        &mut self,
        pipeline_id: PipelineId,
        history_state_id: HistoryStateId,
        url: ServoUrl,
    ) {
        if let Some(SessionHistoryDiff::Pipeline {
            new_history_state_id,
            new_url,
            ..
        }) = self.past.iter_mut().rev().find(|diff| match diff {
            SessionHistoryDiff::Pipeline {
                pipeline_reloader: NeedsToReload::No(id),
                ..
            } => pipeline_id == *id,
            _ => false,
        }) {
            *new_history_state_id = history_state_id;
            *new_url = url.clone();
        }

        if let Some(SessionHistoryDiff::Pipeline {
            old_history_state_id,
            old_url,
            ..
        }) = self.future.iter_mut().rev().find(|diff| match diff {
            SessionHistoryDiff::Pipeline {
                pipeline_reloader: NeedsToReload::No(id),
                ..
            } => pipeline_id == *id,
            _ => false,
        }) {
            *old_history_state_id = Some(history_state_id);
            *old_url = url;
        }
    }

    /// Added for Sanderling: which of its entries a browsing context is at.
    fn current_place(&self, context_id: BrowsingContextId) -> usize {
        (self.past.iter())
            .filter(|diff| diff.browsing_context_id() == context_id)
            .count()
    }

    fn current_place_mut(&mut self, context_id: BrowsingContextId) -> Option<&mut Place> {
        let current = self.current_place(context_id);
        self.places.get_mut(&context_id)?.entries.get_mut(current)
    }

    /// Added for Sanderling: the page in a browsing context is another one now. `replaces` says
    /// what has become of its entry, or is `None` if [`Self::push_diff`] has added a new one.
    pub fn opened_page(
        &mut self,
        context_id: BrowsingContextId,
        mut place: Place,
        from: Option<Place>,
        kind: NavigationKind,
    ) {
        let current = self.current_place(context_id);
        let place_origin = place.origin.clone();
        let places = self.places.entry(context_id).or_default();
        let mut from = from;
        // Pages of other origins must not learn how this one names and marks its entries.
        let is_from_another = |old: &Place| old.origin != place_origin;
        if from.as_ref().is_some_and(is_from_another) {
            place.entry.state = None;
        }
        match (kind, places.entries.get_mut(current)) {
            (NavigationKind::Push, _) | (_, None) => {
                if places.entries.len() <= current {
                    places.entries.push(place.clone());
                }
            },
            (_, Some(old)) if is_from_another(old) => *old = place.clone(),
            (NavigationKind::Replace, Some(old)) => {
                place.entry.id = old.entry.id.replacing();
                *old = place.clone();
            },
            // The same entry, only its page had to be loaded again.
            (NavigationKind::Reload | NavigationKind::Traverse, Some(old)) => {
                place.entry.id = old.entry.id;
                let old_document = old.entry.document;
                if place.entry.state.is_none() {
                    place.entry.state = old.entry.state.take();
                }
                *old = place.clone();
                for other in &mut places.entries {
                    if other.entry.document == old_document {
                        other.entry.document = place.entry.document;
                    }
                }
                if kind == NavigationKind::Reload {
                    from = Some(place.clone());
                }
            },
        }
        if kind == NavigationKind::Traverse {
            // `traversed` has noted where the user came from.
            return;
        }
        places.activation = Some((from, place.entry.id, kind));
    }

    /// Added for Sanderling: the entry that a browsing context is at.
    pub fn place(&self, context_id: BrowsingContextId) -> Option<Place> {
        let place = (self.places.get(&context_id)?.entries).get(self.current_place(context_id))?;
        Some(place.clone())
    }

    /// Added for Sanderling: going back or forward has led a browsing context to another page.
    pub fn traversed(&mut self, context_id: BrowsingContextId, from: Option<Place>) {
        if let Some(id) = self.current_place_mut(context_id).map(|place| place.entry.id) &&
            let Some(places) = self.places.get_mut(&context_id)
        {
            places.activation = Some((from, id, NavigationKind::Traverse));
        }
    }

    /// Added for Sanderling: the page has put another entry in the place of its current one.
    pub fn replaced_place(&mut self, context_id: BrowsingContextId, entry: NavigationEntry) {
        if let Some(place) = self.current_place_mut(context_id) {
            let key = place.entry.id.key;
            place.entry = entry;
            // Only a page that uses the Navigation API knows it.
            place.entry.id.key = key;
        }
    }

    /// Added for Sanderling: the page keeps something else with its current entry.
    pub fn set_navigation_state(
        &mut self,
        context_id: BrowsingContextId,
        id: NavigationEntryId,
        state: Option<Vec<u8>>,
    ) {
        if let Some(place) = self.current_place_mut(context_id) &&
            place.entry.id == id
        {
            place.entry.state = state;
        }
    }

    /// Added for Sanderling: how far to go back (less than 0) or forward, so that a browsing
    /// context is at the entry with this key. `None` if it has none, or not of this origin.
    pub fn way_to(&self, context_id: BrowsingContextId, key: Uuid) -> Option<isize> {
        let current = self.current_place(context_id);
        let entries = &self.places.get(&context_id)?.entries;
        let origin = &entries.get(current)?.origin;
        let target = entries
            .iter()
            .position(|place| place.entry.id.key == key && place.origin == *origin)?;
        // The nearest entries are at the end of both lists.
        let steps = |diffs: &[SessionHistoryDiff], places: usize| {
            let own = (diffs.iter().rev().enumerate())
                .filter(|(_, diff)| diff.browsing_context_id() == context_id)
                .nth(places - 1);
            own.map(|(steps, _)| steps as isize + 1)
        };
        match target.cmp(&current) {
            std::cmp::Ordering::Equal => Some(0),
            std::cmp::Ordering::Less => steps(&self.past, current - target).map(|steps| -steps),
            std::cmp::Ordering::Greater => steps(&self.future, target - current),
        }
    }

    /// Added for Sanderling: what the page of a browsing context may know of its entries.
    /// <https://html.spec.whatwg.org/multipage/#getting-session-history-entries-for-the-navigation-api>
    pub fn navigation_entries(&self, context_id: BrowsingContextId) -> Option<NavigationEntries> {
        let current = self.current_place(context_id);
        let places = self.places.get(&context_id)?;
        let origin = &places.entries.get(current)?.origin;
        let is_same = |place: &Place| place.origin == *origin;
        let start = (places.entries[..current].iter())
            .rposition(|place| !is_same(place))
            .map_or(0, |other| other + 1);
        let end = (places.entries[current..].iter())
            .position(|place| !is_same(place))
            .map_or(places.entries.len(), |other| current + other);
        let activation = places.activation.as_ref();
        Some(NavigationEntries {
            entries: (places.entries[start..end].iter())
                .map(|place| place.entry.clone())
                .collect(),
            current: current - start,
            activation: activation.map(|(from, entry, kind)| NavigationActivationInfo {
                from: from
                    .as_ref()
                    .filter(|from| is_same(from) && !from.is_initial_about_blank)
                    .map(|from| from.entry.clone()),
                entry: *entry,
                kind: *kind,
            }),
        })
    }

    pub fn remove_entries_for_browsing_context(&mut self, context_id: BrowsingContextId) {
        debug!("{}: Removing entries for browsing context", context_id);
        self.places.remove(&context_id);
        self.past.retain(|diff| match diff {
            SessionHistoryDiff::BrowsingContext {
                browsing_context_id,
                ..
            } => *browsing_context_id != context_id,
            _ => true,
        });
        self.future.retain(|diff| match diff {
            SessionHistoryDiff::BrowsingContext {
                browsing_context_id,
                ..
            } => *browsing_context_id != context_id,
            _ => true,
        });
    }
}

/// Represents a pending change in a session history, that will be applied
/// once the new pipeline has loaded and completed initial layout / paint.
#[derive(Clone, Debug)]
pub struct SessionHistoryChange {
    /// The browsing context to change.
    pub browsing_context_id: BrowsingContextId,

    /// The top-level browsing context ancestor.
    pub webview_id: WebViewId,

    /// The pipeline for the document being loaded.
    pub new_pipeline_id: PipelineId,

    /// The old pipeline that the new pipeline should replace.
    pub replace: Option<NeedsToReload>,

    /// Holds data for not-yet constructed browsing contexts that are not
    /// easily available when they need to be constructed.
    pub new_browsing_context_info: Option<NewBrowsingContextInfo>,

    /// The size and hidpi scale factor of the viewport for the browsing context.
    pub viewport_details: ViewportDetails,
}

/// Represents a pipeline or discarded pipeline in a history entry.
// FIXME: https://github.com/servo/servo/issues/34591
#[expect(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum NeedsToReload {
    /// Represents a pipeline that has not been discarded
    No(PipelineId),
    /// Represents a pipeline that has been discarded and must be reloaded with the given `LoadData`
    /// if ever traversed to.
    Yes(PipelineId, LoadData),
}

impl fmt::Display for NeedsToReload {
    fn fmt(&self, fmt: &mut fmt::Formatter) -> fmt::Result {
        match *self {
            NeedsToReload::No(pipeline_id) => write!(fmt, "Alive({})", pipeline_id),
            NeedsToReload::Yes(pipeline_id, ..) => write!(fmt, "Dead({})", pipeline_id),
        }
    }
}

impl NeedsToReload {
    pub fn alive_pipeline_id(&self) -> Option<PipelineId> {
        match *self {
            NeedsToReload::No(pipeline_id) => Some(pipeline_id),
            NeedsToReload::Yes(..) => None,
        }
    }
}

// Custom `PartialEq` that only compares the `PipelineId`s of the same variants while ignoring `LoadData`
impl PartialEq for NeedsToReload {
    fn eq(&self, other: &NeedsToReload) -> bool {
        match *self {
            NeedsToReload::No(pipeline_id) => match *other {
                NeedsToReload::No(other_pipeline_id) => pipeline_id == other_pipeline_id,
                _ => false,
            },
            NeedsToReload::Yes(pipeline_id, _) => match *other {
                NeedsToReload::Yes(other_pipeline_id, _) => pipeline_id == other_pipeline_id,
                _ => false,
            },
        }
    }
}

/// Represents a the difference between two adjacent session history entries.
// FIXME: https://github.com/servo/servo/issues/34591
#[expect(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum SessionHistoryDiff {
    /// Represents a diff where the active pipeline of an entry changed.
    BrowsingContext {
        /// The browsing context whose pipeline changed
        browsing_context_id: BrowsingContextId,
        /// The previous pipeline (used when traversing into the past)
        old_reloader: NeedsToReload,
        /// The next pipeline (used when traversing into the future)
        new_reloader: NeedsToReload,
    },
    /// Represents a diff where the active state of a pipeline changed.
    /// Changed for Sanderling: also if it went to a fragment, for which Servo had another one
    /// without a history state.
    Pipeline {
        /// Added for Sanderling: the browsing context of that pipeline.
        browsing_context_id: BrowsingContextId,
        /// The pipeline whose history state changed.
        pipeline_reloader: NeedsToReload,
        /// The old history state id.
        old_history_state_id: Option<HistoryStateId>,
        /// The old url
        old_url: ServoUrl,
        /// The new history state id.
        new_history_state_id: HistoryStateId,
        /// The new url
        new_url: ServoUrl,
    },
}

impl SessionHistoryDiff {
    /// Added for Sanderling: the browsing context that this leads from one entry to another.
    pub fn browsing_context_id(&self) -> BrowsingContextId {
        match self {
            SessionHistoryDiff::BrowsingContext {
                browsing_context_id,
                ..
            } |
            SessionHistoryDiff::Pipeline {
                browsing_context_id,
                ..
            } => *browsing_context_id,
        }
    }

    /// Returns the old pipeline id if that pipeline is still alive, otherwise returns `None`
    pub fn alive_old_pipeline(&self) -> Option<PipelineId> {
        match *self {
            SessionHistoryDiff::BrowsingContext {
                ref old_reloader, ..
            } => match *old_reloader {
                NeedsToReload::No(pipeline_id) => Some(pipeline_id),
                NeedsToReload::Yes(..) => None,
            },
            _ => None,
        }
    }

    /// Returns the new pipeline id if that pipeline is still alive, otherwise returns `None`
    pub fn alive_new_pipeline(&self) -> Option<PipelineId> {
        match *self {
            SessionHistoryDiff::BrowsingContext {
                ref new_reloader, ..
            } => match *new_reloader {
                NeedsToReload::No(pipeline_id) => Some(pipeline_id),
                NeedsToReload::Yes(..) => None,
            },
            _ => None,
        }
    }

    /// Replaces all occurances of the replaced pipeline with a new pipeline
    pub fn replace_reloader(
        &mut self,
        replaced_reloader: &NeedsToReload,
        reloader: &NeedsToReload,
    ) {
        match *self {
            SessionHistoryDiff::BrowsingContext {
                ref mut old_reloader,
                ref mut new_reloader,
                ..
            } => {
                if *old_reloader == *replaced_reloader {
                    *old_reloader = reloader.clone();
                }
                if *new_reloader == *replaced_reloader {
                    *new_reloader = reloader.clone();
                }
            },
            SessionHistoryDiff::Pipeline {
                ref mut pipeline_reloader,
                ..
            } => {
                if *pipeline_reloader == *replaced_reloader {
                    *pipeline_reloader = reloader.clone();
                }
            },
        }
    }
}
