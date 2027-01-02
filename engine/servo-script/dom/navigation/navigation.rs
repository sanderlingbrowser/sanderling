/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::rc::Rc;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::{JSVal, UndefinedValue};
use js::rust::HandleValue;
use net_traits::request::Referrer;
use profile_traits::generic_channel;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;
use script_bindings::settings_stack::run_a_script;
use servo_base::id::HistoryStateId;
use servo_base::id::PipelineId;
use servo_constellation_traits::navigation_entries::{
    NavigationEntry, NavigationEntryId, NavigationKind, NavigationState,
};
use servo_constellation_traits::{NavigationHistoryBehavior, ScriptToConstellationMessage};
use servo_url::ServoUrl;
use url::Position;
use uuid::Uuid;

use crate::dom::bindings::callback::ExceptionHandling;
use crate::dom::bindings::codegen::Bindings::NavigationBinding::{
    NavigationHistoryBehavior as HistoryOption, NavigationMethods, NavigationNavigateOptions,
    NavigationOptions, NavigationReloadOptions, NavigationResult, NavigationType,
    NavigationUpdateCurrentEntryOptions,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::{
    Error, ErrorInfo, ErrorResult, ErrorToJsval, Fallible, text_of_error,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::root::{AsHandleValue, Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::trace::RootedTraceableBox;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::structuredclone;
use crate::dom::element::Element;
use crate::dom::errorevent::ErrorEvent;
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::eventtarget::EventTarget;
use crate::dom::formdata::FormData;
use crate::dom::history::{History, PushOrReplace};
use crate::dom::navigateevent::{ClassicState, Commit, InterceptionState, NavigateEvent, NavigateEventDetails};
use crate::dom::navigationactivation::NavigationActivation;
use crate::dom::navigationcurrententrychangeevent::NavigationCurrentEntryChangeEvent;
use crate::dom::navigationdestination::NavigationDestination;
use crate::dom::navigationhistoryentry::NavigationHistoryEntry;
use crate::dom::navigationprecommitcontroller::NavigationPrecommitController;
use crate::dom::navigationtransition::NavigationTransition;
use crate::dom::node::NodeTraits;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise, wait_for_all};
use crate::dom::window::Window;
use crate::navigation::navigate;
use crate::realms::enter_auto_realm;

/// How many navigations in a row can start because the one before was aborted.
const MOST_ABORTED: usize = 200;

/// Who starts a navigation.
#[derive(Clone, Copy, Default)]
pub(crate) struct NavigateSource<'a> {
    /// The user has clicked or pressed a key for it.
    pub is_user: bool,
    pub element: Option<&'a Element>,
    /// What a form sends, if that isn't in the address.
    pub form_data: Option<&'a FormData>,
}

/// What becomes of a navigation after its event.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Outcome {
    GoesOn,
    /// The page does it by itself.
    Intercepted,
    Canceled,
}

/// <https://html.spec.whatwg.org/multipage/#navigation-api-method-tracker>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Tracker {
    #[ignore_malloc_size_of = "mozjs"]
    info: Heap<JSVal>,
    state: DomRefCell<NavigationState>,
    committed_to: MutNullableDom<NavigationHistoryEntry>,
    committed: TracedPromise,
    finished: TracedPromise,
}

/// Added for Sanderling: <https://html.spec.whatwg.org/multipage/#navigation-interface>
///
/// It only exists once a script has asked for it, so other pages lose no time with it. The
/// constellation has the entries of all pages, and hears of every change.
#[dom_struct]
pub(crate) struct Navigation {
    eventtarget: EventTarget,
    window: Dom<Window>,
    /// Whether the entries have come from the constellation.
    has_entries: Cell<bool>,
    entries: DomRefCell<Vec<Dom<NavigationHistoryEntry>>>,
    current: Cell<usize>,
    transition: MutNullableDom<NavigationTransition>,
    activation: MutNullableDom<NavigationActivation>,
    ongoing_event: MutNullableDom<NavigateEvent>,
    focus_changed: Cell<bool>,
    /// The page decides about scrolling when it has gone back or forward.
    keeps_scroll_position: Cell<bool>,
    #[conditional_malloc_size_of]
    ongoing_tracker: DomRefCell<Option<Rc<Tracker>>>,
    #[conditional_malloc_size_of]
    upcoming_tracker: DomRefCell<Option<Rc<Tracker>>>,
    #[ignore_malloc_size_of = "few"]
    upcoming_traversals: DomRefCell<Vec<UpcomingTraversal>>,
    /// Whether a script of this page has asked to go back or forward.
    is_traversal_by_script: Cell<bool>,
}

#[derive(JSTraceable)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct UpcomingTraversal {
    #[no_trace]
    key: Uuid,
    tracker: Rc<Tracker>,
}

fn type_of(kind: NavigationKind) -> NavigationType {
    match kind {
        NavigationKind::Push => NavigationType::Push,
        NavigationKind::Replace => NavigationType::Replace,
        NavigationKind::Reload => NavigationType::Reload,
        NavigationKind::Traverse => NavigationType::Traverse,
    }
}

impl Navigation {
    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<Self> {
        let navigation = reflect_dom_object(
            cx,
            Box::new(Self {
                eventtarget: EventTarget::new_inherited(),
                window: Dom::from_ref(window),
                has_entries: Default::default(),
                entries: Default::default(),
                current: Default::default(),
                transition: Default::default(),
                activation: Default::default(),
                ongoing_event: Default::default(),
                focus_changed: Default::default(),
                keeps_scroll_position: Default::default(),
                ongoing_tracker: Default::default(),
                upcoming_tracker: Default::default(),
                upcoming_traversals: Default::default(),
                is_traversal_by_script: Default::default(),
            }),
            window,
        );
        navigation.load_entries(cx);
        navigation
    }

    /// <https://html.spec.whatwg.org/multipage/#has-entries-and-events-disabled>
    fn is_disabled(&self) -> bool {
        let document = self.window.Document();
        !document.is_fully_active() ||
            document.is_initial_about_blank() ||
            !document.origin().is_tuple()
    }

    /// The page is shown again, and the entries may be others than when it was left.
    pub(crate) fn note_activation(&self) {
        self.has_entries.set(false);
    }

    /// <https://html.spec.whatwg.org/multipage/#initialize-the-navigation-api-entries-for-a-new-document>
    /// <https://html.spec.whatwg.org/multipage/#update-the-navigation-api-entries-for-reactivation>
    fn load_entries(&self, cx: &mut JSContext) {
        if self.has_entries.get() || self.is_disabled() {
            return;
        }
        let global = self.window.as_global_scope();
        let Some((sender, receiver)) = generic_channel::channel(global.time_profiler_chan().clone())
        else {
            return;
        };
        self.window
            .send_to_constellation(ScriptToConstellationMessage::GetNavigationEntries(sender));
        let Ok(Some(list)) = receiver.recv() else {
            return;
        };
        self.has_entries.set(true);
        let old: Vec<_> = self.entries.borrow().iter().map(|entry| entry.as_rooted()).collect();
        let mut entries = Vec::with_capacity(list.entries.len());
        for entry in list.entries {
            let known = old.iter().find(|old| old.entry_id() == entry.id);
            entries.push(match known {
                Some(known) => known.clone(),
                None => NavigationHistoryEntry::new(cx, &self.window, entry),
            });
        }
        *self.entries.borrow_mut() = entries.iter().map(|entry| Dom::from_ref(&**entry)).collect();
        self.current.set(list.current);
        self.number_entries();
        if let Some(info) = list.activation {
            let from = info.from.map(|from| {
                let known = entries.iter().chain(&old).find(|entry| entry.entry_id() == from.id);
                match known {
                    Some(known) => known.clone(),
                    None => NavigationHistoryEntry::new(cx, &self.window, from),
                }
            });
            // A page can have gone on since it was opened.
            let entry = entries.iter().find(|entry| entry.entry_id() == info.entry);
            if let Some(entry) = entry.or(entries.get(list.current)) {
                let activation = NavigationActivation::new(
                    cx,
                    &self.window,
                    from.as_deref(),
                    entry,
                    type_of(info.kind),
                );
                self.activation.set(Some(&activation));
            }
        }
        for entry in old {
            if !entries.contains(&entry) {
                self.dispose(cx, &entry);
            }
        }
    }

    /// What `pageswap` tells about the page that comes next.
    pub(crate) fn activation_of_next_page(
        &self,
        cx: &mut JSContext,
        url: &ServoUrl,
        document: PipelineId,
        kind: NavigationKind,
    ) -> Option<DomRoot<NavigationActivation>> {
        self.load_entries(cx);
        let from = self.current_entry()?;
        let known = match kind {
            NavigationKind::Reload => Some(from.clone()),
            NavigationKind::Traverse => {
                let entries = self.entries.borrow();
                let mut entries = entries.iter().filter(|entry| ***entry != *from);
                entries.find(|entry| entry.url() == url).map(|entry| entry.as_rooted())
            },
            _ => None,
        };
        let entry = known.unwrap_or_else(|| {
            let entry = NavigationEntry {
                id: match kind {
                    NavigationKind::Replace => from.entry_id().replacing(),
                    _ => NavigationEntryId::new(),
                },
                url: url.clone(),
                document,
                state: None,
            };
            NavigationHistoryEntry::new(cx, &self.window, entry)
        });
        Some(NavigationActivation::new(cx, &self.window, Some(&from), &entry, type_of(kind)))
    }

    /// Another frame has made entries of this page unreachable.
    pub(crate) fn reload_entries(&self, cx: &mut JSContext) {
        self.has_entries.set(false);
        self.load_entries(cx);
    }

    /// What the page wants to keep with the entry that it is about to get.
    pub(crate) fn set_upcoming_state(&self, state: NavigationState) {
        if let Some(tracker) = &*self.ongoing_tracker.borrow() {
            *tracker.state.borrow_mut() = state;
        }
    }

    fn number_entries(&self) {
        for (index, entry) in self.entries.borrow().iter().enumerate() {
            entry.set_index(index as i64);
        }
    }

    fn dispose(&self, cx: &mut JSContext, entry: &NavigationHistoryEntry) {
        entry.set_index(-1);
        entry.upcast::<EventTarget>().fire_event(cx, atom!("dispose"));
    }

    fn current_entry(&self) -> Option<DomRoot<NavigationHistoryEntry>> {
        if self.is_disabled() {
            return None;
        }
        self.entries.borrow().get(self.current.get()).map(|entry| entry.as_rooted())
    }

    fn entry_at(&self, distance: isize) -> Option<DomRoot<NavigationHistoryEntry>> {
        if self.is_disabled() {
            return None;
        }
        let index = self.current.get().checked_add_signed(distance)?;
        self.entries.borrow().get(index).map(|entry| entry.as_rooted())
    }

    fn entry_with_key(&self, key: Uuid) -> Option<DomRoot<NavigationHistoryEntry>> {
        let entries = self.entries.borrow();
        let entry = entries.iter().find(|entry| entry.entry_id().key == key)?;
        Some(entry.as_rooted())
    }

    /// What the page keeps with the current entry.
    pub(crate) fn current_state(&self) -> NavigationState {
        self.current_entry()?.state()
    }

    /// The name for an entry that takes the place of the current one.
    pub(crate) fn replacing_id(&self) -> NavigationEntryId {
        let entries = self.entries.borrow();
        entries.get(self.current.get()).map_or_else(NavigationEntryId::new, |entry| {
            entry.entry_id().replacing()
        })
    }

    /// The focus of the page is somewhere else.
    pub(crate) fn note_focus_change(&self, has_changed: bool) -> bool {
        self.focus_changed.replace(has_changed)
    }

    pub(crate) fn note_traversal_by_script(&self) {
        self.is_traversal_by_script.set(true);
    }

    pub(crate) fn takes_scroll_position(&self) -> bool {
        self.keeps_scroll_position.get()
    }
}

/// Changes of the entries within a page.
impl Navigation {
    /// <https://html.spec.whatwg.org/multipage/#update-the-navigation-api-entries-for-a-same-document-navigation>
    pub(crate) fn update_entries(
        &self,
        cx: &mut JSContext,
        kind: NavigationType,
        entry: Option<NavigationEntry>,
        key: Option<Uuid>,
    ) {
        if self.is_disabled() {
            return;
        }
        if !self.has_entries.get() {
            // The constellation has the new ones already.
            return self.load_entries(cx);
        }
        let Some(old_entry) = self.current_entry() else {
            return;
        };
        let current = self.current.get();
        let mut disposed = vec![];
        match (kind, entry) {
            (NavigationType::Push, Some(entry)) => {
                let entry = NavigationHistoryEntry::new(cx, &self.window, entry);
                let mut entries = self.entries.borrow_mut();
                disposed = entries.drain(current + 1..).map(|entry| entry.as_rooted()).collect();
                entries.push(Dom::from_ref(&*entry));
                self.current.set(current + 1);
            },
            (NavigationType::Replace, Some(entry)) => {
                let entry = NavigationHistoryEntry::new(cx, &self.window, entry);
                self.entries.borrow_mut()[current] = Dom::from_ref(&*entry);
                disposed.push(old_entry.clone());
            },
            _ => {
                let entries = self.entries.borrow();
                if let Some(index) =
                    entries.iter().position(|entry| Some(entry.entry_id().key) == key)
                {
                    self.current.set(index);
                }
            },
        }
        self.number_entries();
        for entry in &disposed {
            entry.set_index(-1);
        }

        if let Some(entry) = self.current_entry() {
            self.notify_committed(cx, &entry);
        }
        let event = NavigationCurrentEntryChangeEvent::new(
            cx,
            &self.window,
            None,
            atom!("currententrychange"),
            (false, false),
            Some(kind),
            &old_entry,
        );
        event.upcast::<Event>().fire(cx, self.upcast());
        for entry in disposed {
            self.dispose(cx, &entry);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#notify-about-the-committed-to-entry>
    fn notify_committed(&self, cx: &mut JSContext, entry: &NavigationHistoryEntry) {
        let committed = {
            let tracker = self.ongoing_tracker.borrow();
            let Some(tracker) = tracker.as_ref() else {
                return;
            };
            tracker.committed_to.set(Some(entry));
            let state = tracker.state.borrow_mut().take();
            if state.is_some() {
                self.set_state(entry, state);
            }
            tracker.committed.root(cx)
        };
        committed.resolve_native(cx, &DomRoot::from_ref(entry));
    }

    fn set_state(&self, entry: &NavigationHistoryEntry, state: NavigationState) {
        entry.set_state(state.clone());
        self.window
            .send_to_constellation(ScriptToConstellationMessage::SetNavigationState(
                entry.entry_id(),
                state,
            ));
    }
}

/// The event `navigate` and what follows it.
impl Navigation {
    /// <https://html.spec.whatwg.org/multipage/#fire-a-push/replace/reload-navigate-event>
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn fire_for_place(
        &self,
        cx: &mut JSContext,
        navigation_type: NavigationType,
        url: &ServoUrl,
        is_same_document: bool,
        source: NavigateSource,
        state: NavigationState,
        classic_state: Option<ClassicState>,
    ) -> Outcome {
        let destination =
            NavigationDestination::new(cx, &self.window, url.clone(), None, state, is_same_document);
        let commit = Commit::Place(classic_state);
        self.fire(cx, navigation_type, &destination, source, None, commit)
    }

    /// <https://html.spec.whatwg.org/multipage/#fire-a-download-request-navigate-event>
    pub(crate) fn fire_for_download(
        &self,
        cx: &mut JSContext,
        url: &ServoUrl,
        source: NavigateSource,
        filename: String,
    ) -> Outcome {
        let destination =
            NavigationDestination::new(cx, &self.window, url.clone(), None, None, false);
        let (kind, commit) = (NavigationType::Push, Commit::Place(None));
        self.fire(cx, kind, &destination, source, Some(filename), commit)
    }

    /// <https://html.spec.whatwg.org/multipage/#fire-a-traverse-navigate-event>
    pub(crate) fn fire_for_traversal(
        &self,
        cx: &mut JSContext,
        state_id: Option<HistoryStateId>,
        url: ServoUrl,
        id: NavigationEntryId,
    ) -> Outcome {
        self.load_entries(cx);
        let Some(entry) = self.entry_with_key(id.key) else {
            return Outcome::GoesOn;
        };
        if self.current_entry().is_some_and(|current| current == entry) {
            // The page has refused to leave this entry, and is back at it.
            return Outcome::Canceled;
        }
        let destination = NavigationDestination::new(
            cx,
            &self.window,
            entry.url().clone(),
            Some(&entry),
            entry.state(),
            entry.is_same_document(),
        );
        let is_same_document = entry.is_same_document();
        let commit = Commit::Traverse { state_id, url, id };
        let source = NavigateSource::default();
        let outcome = self.fire(cx, NavigationType::Traverse, &destination, source, None, commit);
        self.is_traversal_by_script.set(false);
        if outcome == Outcome::Canceled && is_same_document {
            self.go_back_to_current_entry();
        }
        outcome
    }

    /// The history is at another entry already, but the page has refused to go there.
    fn go_back_to_current_entry(&self) {
        if let Some(entry) = self.current_entry() {
            self.send_to_entry(entry.entry_id().key);
        }
    }

    fn send_to_entry(&self, key: Uuid) -> bool {
        let global = self.window.as_global_scope();
        let Some((sender, receiver)) = generic_channel::channel(global.time_profiler_chan().clone())
        else {
            return false;
        };
        self.window
            .send_to_constellation(ScriptToConstellationMessage::TraverseToNavigationEntry(
                key, sender,
            ));
        receiver.recv().unwrap_or(false)
    }

    /// <https://html.spec.whatwg.org/multipage/#inner-navigate-event-firing-algorithm>
    fn fire(
        &self,
        cx: &mut JSContext,
        navigation_type: NavigationType,
        destination: &NavigationDestination,
        source: NavigateSource,
        download_request: Option<String>,
        commit: Commit,
    ) -> Outcome {
        if self.is_disabled() {
            return Outcome::GoesOn;
        }
        self.load_entries(cx);
        // What hears of an abort can start the next navigation, but not without end.
        for _ in 0..MOST_ABORTED {
            if self.ongoing_event.get().is_none() {
                break;
            }
            self.abort_ongoing(cx, None);
        }
        if self.is_disabled() {
            return Outcome::Canceled;
        }
        let window = &*self.window;
        let document = window.Document();
        let is_traversal = navigation_type == NavigationType::Traverse;

        // <https://html.spec.whatwg.org/multipage/#promote-the-upcoming-api-method-tracker-to-ongoing>
        let tracker = match destination.entry() {
            Some(entry) if is_traversal => {
                let key = entry.entry_id().key;
                let mut upcoming = self.upcoming_traversals.borrow_mut();
                let index = upcoming.iter().position(|traversal| traversal.key == key);
                index.map(|index| upcoming.remove(index).tracker)
            },
            _ => self.upcoming_tracker.borrow_mut().take(),
        };
        rooted!(&in(cx) let mut info = UndefinedValue());
        if let Some(tracker) = &tracker {
            info.set(tracker.info.get());
        }
        *self.ongoing_tracker.borrow_mut() = tracker;

        let (old_url, new_url) = (document.url(), destination.url());
        let is_same_document = destination.is_same_document();
        let can_intercept = History::can_have_url_rewritten(&old_url, &new_url) &&
            (is_same_document || !is_traversal);
        let cancelable = !is_traversal ||
            (is_same_document &&
                window.is_top_level() &&
                (self.is_traversal_by_script.get() || window.has_history_action_activation()));
        let hash_change = is_same_document &&
            !matches!(commit, Commit::Place(Some(_))) &&
            old_url.as_url()[..Position::AfterQuery] == new_url.as_url()[..Position::AfterQuery] &&
            old_url.fragment() != new_url.fragment();
        // Not of a page that this one must not look into.
        let source_element = source
            .element
            .filter(|element| {
                let origin = element.owner_document().origin().clone();
                origin.same_origin_domain(&document.origin())
            })
            .map(|element| {
                let element = DomRoot::from_ref(element.upcast::<EventTarget>());
                DomRoot::downcast::<Element>(element.retarget(document.upcast())).unwrap()
            });
        let event = NavigateEvent::new(
            cx,
            window,
            cancelable,
            NavigateEventDetails {
                navigation_type,
                destination,
                can_intercept,
                user_initiated: source.is_user,
                hash_change,
                form_data: source.form_data,
                download_request,
                source_element: source_element.as_deref(),
            },
            info.handle(),
            commit,
        );
        self.ongoing_event.set(Some(&event));
        self.focus_changed.set(false);
        self.keeps_scroll_position.set(false);

        if !event.upcast::<Event>().fire(cx, self.upcast()) {
            if is_traversal {
                window.consume_history_action_user_activation();
            }
            if !event.is_aborted() {
                self.abort_ongoing(cx, None);
            }
            return Outcome::Canceled;
        }
        // A handler can have removed the frame.
        if !document.is_fully_active() {
            return Outcome::Canceled;
        }

        if event.interception_state() == InterceptionState::None {
            if is_same_document {
                // After going back or forward, `finish_traversal` does it.
                if !is_traversal {
                    self.wait_for(cx, &event, vec![], Self::succeed);
                }
            } else {
                // The page of this address tells no one here how it went.
                *self.ongoing_tracker.borrow_mut() = None;
            }
            return Outcome::GoesOn;
        }

        let Some(from) = self.current_entry() else {
            return Outcome::Canceled;
        };
        let transition =
            NavigationTransition::new(cx, window, event.navigation_type(), &from, destination);
        self.transition.set(Some(&transition));

        let handlers = event.precommit_handlers(cx);
        if handlers.is_empty() {
            // Promises only tell of it once the handlers have been called.
            run_a_script::<crate::DomTypeHolder, _, _>(cx, window.as_global_scope(), |cx| {
                self.commit(cx, &event);
            });
            return Outcome::Intercepted;
        }
        let controller = NavigationPrecommitController::new(cx, window, &event);
        let mut promises = vec![];
        for handler in handlers {
            let result = handler.Call__(cx, &controller, ExceptionHandling::Rethrow);
            promises.push(self.promise_of(cx, result));
        }
        self.wait_for(cx, &event, promises, Self::commit);
        Outcome::Intercepted
    }

    /// The page has gone back or forward within its document, and did not do it by itself.
    pub(crate) fn finish_traversal(&self, cx: &mut JSContext) {
        if let Some(event) = self.ongoing_event.get() &&
            event.navigation_type() == NavigationType::Traverse &&
            event.interception_state() == InterceptionState::None &&
            !event.is_aborted()
        {
            self.wait_for(cx, &event, vec![], Self::succeed);
        }
    }

    fn promise_of(&self, cx: &mut JSContext, result: Fallible<RootedPromise>) -> RootedPromise {
        result.unwrap_or_else(|error| self.rejected(cx, error))
    }

    fn rejected(&self, cx: &mut JSContext, error: Error) -> RootedPromise {
        let promise = Promise::new(cx, self.window.as_global_scope());
        promise.reject_error(cx, error);
        promise
    }

    /// Goes on with `then` when all promises are fulfilled, or aborts the navigation.
    fn wait_for(
        &self,
        cx: &mut JSContext,
        event: &NavigateEvent,
        promises: Vec<RootedPromise>,
        then: fn(&Self, &mut JSContext, &NavigateEvent),
    ) {
        let global = self.window.as_global_scope();
        let mut realm = enter_auto_realm(cx, global);
        let cx = &mut realm.current_realm();
        let (navigation, trusted_event) = (Trusted::new(self), Trusted::new(event));
        let (failed_navigation, failed_event) = (navigation.clone(), trusted_event.clone());
        wait_for_all(
            cx,
            global,
            promises,
            Rc::new(move |cx, _| {
                let (navigation, event) = (navigation.root(), trusted_event.root());
                if navigation.is_ongoing(&event) {
                    then(&navigation, cx, &event);
                }
            }),
            Rc::new(move |cx, reason| {
                let (navigation, event) = (failed_navigation.root(), failed_event.root());
                if navigation.is_ongoing(&event) {
                    let focus_changed = navigation.focus_changed.get();
                    event.finish(cx, false, focus_changed);
                    navigation.abort_ongoing(cx, Some(reason));
                }
            }),
        );
    }

    fn is_ongoing(&self, event: &NavigateEvent) -> bool {
        self.window.Document().is_fully_active() &&
            !event.is_aborted() &&
            self.ongoing_event.get().is_some_and(|ongoing| &*ongoing == event)
    }

    /// <https://html.spec.whatwg.org/multipage/#commit-a-navigate-event>
    fn commit(&self, cx: &mut JSContext, event: &NavigateEvent) {
        event.set_interception_state(InterceptionState::Committed);
        let destination = event.destination();
        let transition = self.transition.get();
        match event.take_commit() {
            Some(Commit::Place(classic_state)) => match event.navigation_type() {
                NavigationType::Reload => {
                    let key = self.current_entry().map(|entry| entry.entry_id().key);
                    self.update_entries(cx, NavigationType::Reload, None, key);
                },
                kind => {
                    let push_or_replace = if kind == NavigationType::Push {
                        PushOrReplace::Push
                    } else {
                        PushOrReplace::Replace
                    };
                    self.window.History(cx).update_url_and_history(
                        cx,
                        destination.url(),
                        classic_state,
                        push_or_replace,
                        destination.state(),
                    );
                },
            },
            Some(Commit::Traverse { state_id, url, id }) => {
                self.keeps_scroll_position.set(true);
                self.window.History(cx).activate_state(cx, state_id, url, Some(id));
                self.keeps_scroll_position.set(false);
            },
            None => {},
        }
        // The page can have gone elsewhere when it heard of that.
        if let Some(transition) = &transition {
            transition.committed(cx).resolve_native(cx, &());
        }
        if !self.is_ongoing(event) {
            return;
        }
        let mut promises = vec![];
        for handler in event.handlers(cx) {
            let result = handler.Call__(cx, ExceptionHandling::Rethrow);
            promises.push(self.promise_of(cx, result));
        }
        if promises.is_empty() {
            let promise = Promise::new(cx, self.window.as_global_scope());
            promise.resolve_native(cx, &());
            promises.push(promise);
        }
        self.wait_for(cx, event, promises, Self::succeed);
    }

    /// All handlers of the page are done.
    fn succeed(&self, cx: &mut JSContext, event: &NavigateEvent) {
        // The page can go elsewhere when the focus moves, so all of this comes first.
        self.ongoing_event.set(None);
        let transition = self.transition.get();
        let tracker = {
            let tracker = self.ongoing_tracker.borrow_mut().take();
            tracker.map(|tracker| (tracker.finished.root(cx), tracker.committed_to.get()))
        };
        event.finish(cx, true, self.focus_changed.replace(false));
        self.upcast::<EventTarget>().fire_event(cx, atom!("navigatesuccess"));
        if let Some((finished, entry)) = tracker {
            finished.resolve_native(cx, &entry);
        }
        if let Some(transition) = transition {
            transition.finished(cx).resolve_native(cx, &());
            self.forget_transition(&transition);
        }
    }

    fn forget_transition(&self, transition: &NavigationTransition) {
        if self.transition.get().is_some_and(|current| &*current == transition) {
            self.transition.set(None);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#abort-the-ongoing-navigation>
    pub(crate) fn abort_ongoing(&self, cx: &mut JSContext, reason: Option<HandleValue>) {
        let Some(event) = self.ongoing_event.take() else {
            return;
        };
        self.focus_changed.set(false);
        self.keeps_scroll_position.set(false);
        let global = self.window.as_global_scope();
        let mut realm = enter_auto_realm(cx, global);
        let cx = &mut realm.current_realm();
        rooted!(&in(cx) let mut error = UndefinedValue());
        match reason {
            Some(reason) => error.set(reason.get()),
            None => Error::Abort(Some("The navigation was aborted.".to_owned())).to_jsval(
                cx,
                global,
                error.handle_mut(),
            ),
        }
        if event.upcast::<Event>().dispatching() {
            event.upcast::<Event>().cancel();
        }
        let transition = self.transition.get();
        let tracker = {
            let tracker = self.ongoing_tracker.borrow_mut().take();
            tracker.map(|tracker| (tracker.committed.root(cx), tracker.finished.root(cx)))
        };
        if let Some(Commit::Traverse { .. }) = event.take_commit() &&
            !event.upcast::<Event>().dispatching()
        {
            self.go_back_to_current_entry();
        }
        if let Some(controller) = event.abort_controller() {
            controller.signal_abort(cx, error.handle());
        }
        let info = if error.is_symbol() {
            ErrorInfo::default()
        } else {
            ErrorInfo::from_value(cx, error.handle())
        };
        // Errors have their name in front, as in `window.onerror`.
        let message = if error.is_object() {
            text_of_error(cx, error.handle()).unwrap_or(info.message)
        } else {
            info.message
        };
        let filename = if info.filename.is_empty() {
            self.window.Document().url().to_string()
        } else {
            info.filename
        };
        let error_event = ErrorEvent::new(
            cx,
            global,
            atom!("navigateerror"),
            EventBubbles::DoesNotBubble,
            EventCancelable::NotCancelable,
            message.into(),
            filename.into(),
            info.lineno,
            info.column,
            error.handle(),
        );
        error_event.upcast::<Event>().fire(cx, self.upcast());
        if let Some((committed, finished)) = tracker {
            // This has no effect if it was committed already.
            committed.reject(cx, error.handle());
            finished.reject(cx, error.handle());
        }
        if let Some(transition) = transition {
            transition.committed(cx).reject(cx, error.handle());
            transition.finished(cx).reject(cx, error.handle());
            self.forget_transition(&transition);
        }
    }
}

/// What `navigate()` and the others share.
impl Navigation {
    /// A new tracker, with the promises for the script.
    fn new_tracker(
        &self,
        cx: &mut JSContext,
        info: HandleValue,
        state: NavigationState,
    ) -> (Rc<Tracker>, RootedPromise, RootedPromise) {
        let committed = Promise::new(cx, self.window.as_global_scope());
        let finished = Promise::new(cx, self.window.as_global_scope());
        finished.set_promise_is_handled(cx);
        let tracker = Rc::new(Tracker {
            info: Heap::default(),
            state: DomRefCell::new(state),
            committed_to: Default::default(),
            committed: committed.to_traced(),
            finished: finished.to_traced(),
        });
        tracker.info.set(info.get());
        (tracker, committed, finished)
    }

    fn result(&self, committed: RootedPromise, finished: RootedPromise) -> RootedTraceableBox<NavigationResult> {
        let mut result = NavigationResult::empty();
        result.committed = Some(committed.to_traced());
        result.finished = Some(finished.to_traced());
        result
    }

    /// <https://html.spec.whatwg.org/multipage/#navigation-api-early-error-result>
    fn early_error(&self, cx: &mut JSContext, error: Error) -> RootedTraceableBox<NavigationResult> {
        let global = self.window.as_global_scope();
        rooted!(&in(cx) let mut reason = UndefinedValue());
        error.to_jsval(cx, global, reason.handle_mut());
        let committed = Promise::new_rejected(cx, global, reason.handle());
        let finished = Promise::new_rejected(cx, global, reason.handle());
        self.result(committed, finished)
    }

    /// Why a script can't go anywhere now.
    fn refusal(&self) -> Option<Error> {
        let document = self.window.Document();
        let problem = if !document.is_fully_active() {
            "The document is not active."
        } else if document.is_prompting_or_unloading() {
            "The document is being left."
        } else {
            return None;
        };
        Some(Error::InvalidState(Some(problem.to_owned())))
    }

    fn write_state(cx: &mut JSContext, state: HandleValue) -> Fallible<NavigationState> {
        Ok(Some(structuredclone::write(cx, state, None)?.serialized))
    }

    /// Navigates with a tracker for the promises.
    fn navigate_with_tracker(
        &self,
        cx: &mut JSContext,
        info: HandleValue,
        state: NavigationState,
        start: impl FnOnce(&mut JSContext),
    ) -> RootedTraceableBox<NavigationResult> {
        let (tracker, committed, finished) = self.new_tracker(cx, info, state);
        if !self.is_disabled() {
            *self.upcoming_tracker.borrow_mut() = Some(tracker.clone());
        }
        start(cx);
        let was_refused = {
            let mut upcoming = self.upcoming_tracker.borrow_mut();
            let is_left = upcoming.as_ref().is_some_and(|left| Rc::ptr_eq(left, &tracker));
            if is_left {
                *upcoming = None;
            }
            is_left
        };
        if was_refused {
            return self.early_error(
                cx,
                Error::Abort(Some("The navigation was aborted.".to_owned())),
            );
        }
        self.result(committed, finished)
    }

    /// <https://html.spec.whatwg.org/multipage/#performing-a-navigation-api-traversal>
    fn traverse_to(
        &self,
        cx: &mut JSContext,
        target: Option<DomRoot<NavigationHistoryEntry>>,
        options: &NavigationOptions,
    ) -> RootedTraceableBox<NavigationResult> {
        if let Some(error) = self.refusal() {
            return self.early_error(cx, error);
        }
        let (Some(target), Some(current)) = (target, self.current_entry()) else {
            return self.early_error(
                cx,
                Error::InvalidState(Some("There is no such entry.".to_owned())),
            );
        };
        if target == current {
            let global = self.window.as_global_scope();
            let committed = Promise::new(cx, global);
            committed.resolve_native(cx, &current);
            let finished = Promise::new(cx, global);
            finished.resolve_native(cx, &current);
            return self.result(committed, finished);
        }
        let key = target.entry_id().key;
        let known = {
            let upcoming = self.upcoming_traversals.borrow();
            let known = upcoming.iter().find(|traversal| traversal.key == key);
            known.map(|known| (known.tracker.committed.root(cx), known.tracker.finished.root(cx)))
        };
        if let Some((committed, finished)) = known {
            return self.result(committed, finished);
        }
        let (tracker, committed, finished) =
            self.new_tracker(cx, options.info.as_handle_value(), None);
        self.upcoming_traversals.borrow_mut().push(UpcomingTraversal { key, tracker });
        self.note_traversal_by_script();
        if !self.send_to_entry(key) {
            self.upcoming_traversals.borrow_mut().retain(|traversal| traversal.key != key);
            let error = || Error::InvalidState(Some("The entry is gone.".to_owned()));
            committed.reject_error(cx, error());
            finished.reject_error(cx, error());
        }
        self.result(committed, finished)
    }
}

impl NavigationMethods<crate::DomTypeHolder> for Navigation {
    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-entries>
    fn Entries(&self, cx: &mut JSContext) -> Vec<DomRoot<NavigationHistoryEntry>> {
        self.load_entries(cx);
        if self.is_disabled() {
            return vec![];
        }
        self.entries.borrow().iter().map(|entry| entry.as_rooted()).collect()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-currententry>
    fn GetCurrentEntry(&self, cx: &mut JSContext) -> Option<DomRoot<NavigationHistoryEntry>> {
        self.load_entries(cx);
        self.current_entry()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-updatecurrententry>
    fn UpdateCurrentEntry(
        &self,
        cx: &mut JSContext,
        options: &NavigationUpdateCurrentEntryOptions,
    ) -> ErrorResult {
        self.load_entries(cx);
        let Some(current) = self.current_entry() else {
            return Err(Error::InvalidState(Some(
                "There is no current entry.".to_owned(),
            )));
        };
        let state = Self::write_state(cx, options.state.as_handle_value())?;
        self.set_state(&current, state);
        let event = NavigationCurrentEntryChangeEvent::new(
            cx,
            &self.window,
            None,
            atom!("currententrychange"),
            (false, false),
            None,
            &current,
        );
        event.upcast::<Event>().fire(cx, self.upcast());
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-transition>
    fn GetTransition(&self) -> Option<DomRoot<NavigationTransition>> {
        self.transition.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-activation>
    fn GetActivation(&self, cx: &mut JSContext) -> Option<DomRoot<NavigationActivation>> {
        self.load_entries(cx);
        self.activation.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-cangoback>
    fn CanGoBack(&self, cx: &mut JSContext) -> bool {
        self.load_entries(cx);
        self.entry_at(-1).is_some()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-cangoforward>
    fn CanGoForward(&self, cx: &mut JSContext) -> bool {
        self.load_entries(cx);
        self.entry_at(1).is_some()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-navigate>
    fn Navigate(
        &self,
        cx: &mut JSContext,
        url: USVString,
        options: &NavigationNavigateOptions,
    ) -> RootedTraceableBox<NavigationResult> {
        let document = self.window.Document();
        let Ok(url) = document.encoding_parse_a_url(&url.0) else {
            return self.early_error(
                cx,
                Error::Syntax(Some("The address is not valid.".to_owned())),
            );
        };
        let not_supported = |problem: &str| Error::NotSupported(Some(problem.to_owned()));
        if url.scheme() == "javascript" {
            return self.early_error(cx, not_supported("Scripts are not places to go to."));
        }
        if options.history == HistoryOption::Push && document.is_initial_about_blank() {
            return self.early_error(
                cx,
                not_supported("The entry of the initial page can only be replaced."),
            );
        }
        let state = match Self::write_state(cx, options.state.as_handle_value()) {
            Ok(state) => state,
            Err(error) => return self.early_error(cx, error),
        };
        if let Some(error) = self.refusal() {
            return self.early_error(cx, error);
        }
        let handling = match options.history {
            HistoryOption::Auto => NavigationHistoryBehavior::Auto,
            HistoryOption::Push => NavigationHistoryBehavior::Push,
            HistoryOption::Replace => NavigationHistoryBehavior::Replace,
        };
        let mut load_data = self.window.load_data_for_document(url, self.window.pipeline_id());
        load_data.referrer = Referrer::ReferrerUrl(document.url());
        load_data.navigation_state = state.clone();
        let info = options.parent.info.as_handle_value();
        self.navigate_with_tracker(cx, info, state, |cx| {
            let source = NavigateSource::default();
            navigate(cx, &self.window, handling, false, load_data, source);
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-reload>
    fn Reload(&self, cx: &mut JSContext, options: &NavigationReloadOptions) -> RootedTraceableBox<NavigationResult> {
        self.load_entries(cx);
        let given = options.state.as_handle_value();
        let state = if given.is_undefined() {
            Ok(self.current_entry().and_then(|entry| entry.state()))
        } else {
            Self::write_state(cx, given)
        };
        let state = match state {
            Ok(state) => state,
            Err(error) => return self.early_error(cx, error),
        };
        if let Some(error) = self.refusal() {
            return self.early_error(cx, error);
        }
        let info = options.parent.info.as_handle_value();
        self.navigate_with_tracker(cx, info, state.clone(), |cx| {
            let location = self.window.Location(cx);
            location.reload_with_navigation_state(cx, &self.window, state);
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-traverseto>
    fn TraverseTo(
        &self,
        cx: &mut JSContext,
        key: DOMString,
        options: &NavigationOptions,
    ) -> RootedTraceableBox<NavigationResult> {
        self.load_entries(cx);
        let key = Uuid::parse_str(&key.str()).ok();
        let target = key.and_then(|key| self.entry_with_key(key));
        self.traverse_to(cx, target, options)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-back>
    fn Back(&self, cx: &mut JSContext, options: &NavigationOptions) -> RootedTraceableBox<NavigationResult> {
        self.load_entries(cx);
        self.traverse_to(cx, self.entry_at(-1), options)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-navigation-forward>
    fn Forward(&self, cx: &mut JSContext, options: &NavigationOptions) -> RootedTraceableBox<NavigationResult> {
        self.load_entries(cx);
        self.traverse_to(cx, self.entry_at(1), options)
    }

    // <https://html.spec.whatwg.org/multipage/#handler-navigation-onnavigate>
    event_handler!(navigate, GetOnnavigate, SetOnnavigate);
    // <https://html.spec.whatwg.org/multipage/#handler-navigation-onnavigatesuccess>
    event_handler!(navigatesuccess, GetOnnavigatesuccess, SetOnnavigatesuccess);
    // <https://html.spec.whatwg.org/multipage/#handler-navigation-onnavigateerror>
    event_handler!(navigateerror, GetOnnavigateerror, SetOnnavigateerror);
    // <https://html.spec.whatwg.org/multipage/#handler-navigation-oncurrententrychange>
    event_handler!(currententrychange, GetOncurrententrychange, SetOncurrententrychange);
}
