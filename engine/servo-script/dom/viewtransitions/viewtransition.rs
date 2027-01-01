/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};
use std::fmt::Write;
use std::rc::Rc;
use std::time::Instant;

use dom_struct::dom_struct;
use euclid::{Point2D, Rect, Size2D};
use html5ever::{QualName, local_name, ns};
use indexmap::IndexSet;
use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::{JSVal, UndefinedValue};
use js::realm::CurrentRealm;
use js::rust::HandleValue;
use layout_api::{
    QueryMsg, TransitionCandidate, TransitionCapture, TransitionCaptures, TransitionPicture,
};
use paint_api::ImageUpdate;
use rustc_hash::{FxHashMap, FxHashSet};
use script_bindings::callback::{RootedCallback, TracedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_arc::Arc as ServoArc;
use servo_base::id::PipelineId;
use servo_url::ImmutableOrigin;
use style::Atom;
use style::context::QuirksMode;
use style::dom::OpaqueNode;
use style::media_queries::MediaList;
use style::selector_parser::{PseudoElement, TransitionPart};
use style::stylesheets::{AllowImportRules, Origin, Stylesheet};
use style_traits::CSSPixel;
use stylo_dom::ElementState;
use webrender_api::ImageKey;
use webrender_api::units::{LayoutRect, LayoutTransform};

use crate::dom::bindings::callback::ExceptionHandling;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::ShadowRootBinding::{
    ShadowRootMethods, ShadowRootMode, SlotAssignmentMode,
};
use crate::dom::bindings::codegen::Bindings::ViewTransitionBinding::{
    ViewTransitionMethods, ViewTransitionUpdateCallback,
};
use crate::dom::bindings::codegen::UnionTypes::ViewTransitionUpdateCallbackOrStartViewTransitionOptions;
use crate::dom::bindings::error::{Error, ErrorToJsval};
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::document::{Document, RenderingUpdateReason};
use crate::dom::documentorshadowroot::StylesheetSource;
use crate::dom::element::{CustomElementCreationMode, Element, ElementCreator};
use crate::dom::globalscope::GlobalScope;
use crate::dom::node::{Node, NodeDamage, NodeTraits, from_untrusted_node_address};
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::shadowroot::{IsUserAgentWidget, ShadowRoot};
use crate::dom::viewtransitiontypeset::ViewTransitionTypeSet;
use crate::realms::enter_auto_realm;
use crate::event_loop::script_thread::ScriptThread;

/// How long the page may take for its change. Nothing is painted meanwhile.
const LONGEST_UPDATE_IN_MILLISECONDS: i64 = 4000;

const LONGEST_WAIT_FOR_PICTURES_IN_MILLISECONDS: i64 = 1500;

/// Another page is there already, and waits.
const LONGEST_WAIT_BEFORE_LEAVING_IN_MILLISECONDS: i64 = 1000;

/// How much memory the old pictures may take together, and the new ones once more.
const MOST_BYTES_OF_PICTURES: f32 = 256. * 1024. * 1024.;

/// WebRender paints no larger picture, but makes it coarser.
const LARGEST_PICTURE_IN_PIXELS: f32 = 4096. * 4096.;

/// They have to be in the shadow tree with the rules that name them.
const KEYFRAMES: &str = "@keyframes -ua-view-transition-fade-out{to{opacity:0}}\
    @keyframes -ua-view-transition-fade-in{from{opacity:0}}\
    @keyframes -ua-mix-blend-mode-plus-lighter{\
    from{mix-blend-mode:plus-lighter}to{mix-blend-mode:plus-lighter}}";

/// <https://drafts.csswg.org/css-view-transitions-1/#viewtransition-phase>
#[derive(Clone, Copy, Debug, Eq, JSTraceable, MallocSizeOf, PartialEq, PartialOrd)]
enum Phase {
    PendingCapture,
    /// The old pictures are in the next frame. The page waits for its turn to change itself.
    Captured,
    UpdateCallbackCalled,
    Animating,
    Done,
}

/// One state of a part of the page.
#[derive(Clone, Debug, MallocSizeOf)]
struct State {
    #[ignore_malloc_size_of = "Has nothing on the heap"]
    key: ImageKey,
    size: Size2D<f32, CSSPixel>,
    /// From the border box to the window.
    #[ignore_malloc_size_of = "Has nothing on the heap"]
    transform: LayoutTransform,
    area: Rect<f32, CSSPixel>,
    styles: String,
}

impl State {
    fn new(candidate: &TransitionCandidate, key: ImageKey) -> Self {
        Self {
            key,
            size: candidate.size,
            transform: candidate.transform,
            area: candidate.area,
            styles: candidate.styles.clone(),
        }
    }

    fn capture(&self) -> TransitionCapture {
        TransitionCapture {
            key: self.key,
            area: self.area,
        }
    }

    fn picture(&self) -> TransitionPicture {
        TransitionPicture {
            key: self.key,
            size: self.size,
            area: self.area,
        }
    }

    /// The declarations that put a group where the part is.
    fn place(&self) -> String {
        // The transform of a group is around its center.
        let center = (self.size / 2.).to_vector().cast_unit().to_3d();
        let transform = self
            .transform
            .pre_translate(center)
            .then_translate(-center);
        let transform = if transform == LayoutTransform::identity() {
            "none".to_owned()
        } else if transform.is_2d() {
            let entries = transform.to_2d().to_array().map(|entry| entry.to_string());
            format!("matrix({})", entries.join(","))
        } else {
            let entries = transform.to_array().map(|entry| entry.to_string());
            format!("matrix3d({})", entries.join(","))
        };
        format!(
            "width:{}px;height:{}px;transform:{};",
            self.size.width, self.size.height, transform
        )
    }

    fn backdrop_filter(&self) -> &str {
        self.styles
            .split_inclusive(';')
            .find(|declaration| declaration.starts_with("backdrop-filter"))
            .unwrap_or_default()
    }
}

/// <https://drafts.csswg.org/css-view-transitions-1/#captured-element>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Part {
    #[no_trace]
    name: Atom,
    #[no_trace]
    classes: Vec<Atom>,
    #[no_trace]
    old: Option<State>,
    #[no_trace]
    new: Option<State>,
    new_element: Option<Dom<Element>>,
    /// The pseudo-elements: the group, the pair, the old and the new picture.
    elements: [Option<Dom<Element>>; 4],
}

/// Added for Sanderling: <https://drafts.csswg.org/css-view-transitions-1/#viewtransition>
#[dom_struct]
pub(crate) struct ViewTransition {
    reflector_: Reflector,
    document: Dom<Document>,
    root: MutNullableDom<Element>,
    phase: Cell<Phase>,
    callback: DomRefCell<Option<TracedCallback<ViewTransitionUpdateCallback>>>,
    types: Dom<ViewTransitionTypeSet>,
    update_callback_done: TracedPromise,
    ready: TracedPromise,
    finished: TracedPromise,
    /// Whether `finished` gets the result of the page's function.
    finishes_with_callback: Cell<bool>,
    parts: DomRefCell<Vec<Part>>,
    /// Those that got a name from us (`auto`, `match-element`), which is made from their place here.
    named: DomRefCell<Vec<Dom<Element>>>,
    /// The element of `::view-transition`.
    overlay: MutNullableDom<Element>,
    #[no_trace]
    window_size: Cell<Size2D<f32, CSSPixel>>,
    #[no_trace]
    #[ignore_malloc_size_of = "Stylo"]
    stylesheet: RefCell<Option<(String, ServoArc<Stylesheet>)>>,
    /// Whether the page's function was asked for after the old pictures were painted.
    has_old_pictures: Cell<bool>,
    /// How many promises of `waitUntil()` have no result yet.
    waiting_for: Cell<usize>,
    /// Whether another page shows the rest of it.
    is_leaving: Cell<bool>,
    /// The page that waits for the pictures of this one.
    #[no_trace]
    leads_to: Cell<Option<PipelineId>>,
}

/// What a page leaves to the next one for a view transition.
#[derive(Debug)]
pub(crate) struct PageBefore {
    parts: Vec<(Atom, Vec<Atom>, State)>,
    pub(crate) window_size: Size2D<f32, CSSPixel>,
    pub(crate) origin: ImmutableOrigin,
    pub(crate) left_at: Instant,
}

impl PageBefore {
    pub(crate) fn pictures(&self) -> impl Iterator<Item = ImageKey> {
        self.parts.iter().map(|(_, _, state)| state.key)
    }
}

impl ViewTransition {
    /// <https://drafts.csswg.org/css-view-transitions-1/#dom-document-startviewtransition>
    pub(crate) fn start(
        cx: &mut CurrentRealm,
        document: &Document,
        options: ViewTransitionUpdateCallbackOrStartViewTransitionOptions,
    ) -> DomRoot<Self> {
        let (callback, types) = match options {
            ViewTransitionUpdateCallbackOrStartViewTransitionOptions::ViewTransitionUpdateCallback(
                callback,
            ) => (Some(callback.to_traced()), None),
            ViewTransitionUpdateCallbackOrStartViewTransitionOptions::StartViewTransitionOptions(
                options,
            ) => (options.update.clone(), options.types.clone()),
        };
        let transition = Self::new(cx, document, callback, types.unwrap_or_default());
        if !document.is_fully_active() {
            transition.skip_with(cx, Error::Abort(Some(
                "The document is not shown any more.".to_owned(),
            )));
            return transition;
        }
        if document.Hidden() {
            transition.skip_with(cx, Error::InvalidState(Some(
                "The document is not visible.".to_owned(),
            )));
            return transition;
        }
        transition.make_active(cx);
        transition
    }

    fn new(
        cx: &mut CurrentRealm,
        document: &Document,
        callback: Option<TracedCallback<ViewTransitionUpdateCallback>>,
        types: Vec<DOMString>,
    ) -> DomRoot<Self> {
        let window = document.window();
        let types: IndexSet<DOMString> = types.into_iter().collect();
        let types = ViewTransitionTypeSet::new(cx, window, document, types);
        let promises = [(); 3].map(|_| Promise::new_in_realm(cx));
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                document: Dom::from_ref(document),
                root: Default::default(),
                phase: Cell::new(Phase::PendingCapture),
                callback: DomRefCell::new(callback),
                types: Dom::from_ref(&types),
                update_callback_done: promises[0].to_traced(),
                ready: promises[1].to_traced(),
                finished: promises[2].to_traced(),
                finishes_with_callback: Default::default(),
                parts: Default::default(),
                named: Default::default(),
                overlay: Default::default(),
                window_size: Default::default(),
                stylesheet: Default::default(),
                has_old_pictures: Default::default(),
                waiting_for: Default::default(),
                is_leaving: Default::default(),
                leads_to: Default::default(),
            }),
            window,
        )
    }

    fn make_active(&self, cx: &mut JSContext) {
        let document = &*self.document;
        if let Some(active) = document.active_view_transition() {
            active.skip_with(cx, Error::Abort(Some(
                "Another view transition has started.".to_owned(),
            )));
            // One that has just ended leaves its pictures until its last task.
            active.clear(cx);
        }
        document.set_active_view_transition(Some(self));
        if let Some(root) = document.GetDocumentElement() {
            self.root.set(Some(&root));
            self.types.tell(&root, cx.no_gc());
            root.set_state(cx.no_gc(), ElementState::ACTIVE_VIEW_TRANSITION, true);
        }
    }

    /// <https://drafts.csswg.org/css-view-transitions-2/#setup-cross-document-view-transition>
    ///
    /// The transition of a page that another one of its site takes the place of.
    pub(crate) fn leave(
        cx: &mut JSContext,
        document: &Document,
        types: Vec<DOMString>,
        new_page: PipelineId,
    ) -> DomRoot<Self> {
        let global = document.global();
        let mut realm = enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        let transition = Self::new(cx, document, None, types);
        transition.is_leaving.set(true);
        transition.leads_to.set(Some(new_page));
        transition.make_active(cx);
        let this = Trusted::new(&*transition);
        global.run_steps_after_a_timeout(
            DOMString::from("view transition to another page"),
            LONGEST_WAIT_BEFORE_LEAVING_IN_MILLISECONDS,
            move |cx, global| {
                let this = this.root();
                if this.leads_to.get().is_some() {
                    let mut realm = enter_auto_realm(cx, global);
                    let cx = &mut realm.current_realm();
                    this.skip_with(cx, Error::Timeout(Some(
                        "The page took too long to be painted.".to_owned(),
                    )));
                }
            },
        );
        transition
    }

    /// The page stays after all, or has to go without a transition.
    pub(crate) fn skip_leaving(&self, cx: &mut JSContext) {
        if !self.is_leaving.get() {
            return;
        }
        let global = self.global();
        let mut realm = enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        self.skip_with(cx, Error::Abort(Some(
            "The new page has not been shown.".to_owned(),
        )));
    }

    /// <https://drafts.csswg.org/css-view-transitions-2/#resolve-inbound-cross-document-view-transition>
    ///
    /// The transition of a page that takes the place of another one of its site.
    pub(crate) fn arrive(
        cx: &mut JSContext,
        document: &Document,
        types: Vec<DOMString>,
        before: PageBefore,
    ) -> DomRoot<Self> {
        let global = document.global();
        let mut realm = enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        let transition = Self::new(cx, document, None, types);
        transition.phase.set(Phase::UpdateCallbackCalled);
        transition.has_old_pictures.set(true);
        transition.window_size.set(before.window_size);
        *transition.parts.safe_borrow_mut(cx.no_gc()) = before
            .parts
            .into_iter()
            .map(|(name, classes, state)| Part {
                name,
                classes,
                old: Some(state),
                new: None,
                new_element: None,
                elements: Default::default(),
            })
            .collect();
        transition.make_active(cx);
        transition.update_callback_done.root(cx).resolve_native(cx, &());
        transition
    }

    /// The page has heard of it.
    pub(crate) fn show_arrival(&self, cx: &mut JSContext) {
        let global = self.global();
        let mut realm = enter_auto_realm(cx, &*global);
        self.activate(&mut realm.current_realm());
    }

    pub(crate) fn has_types(&self, types: &ViewTransitionTypeSet) -> bool {
        &*self.types == types
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#document-rendering-suppression-for-view-transitions>
    pub(crate) fn suppresses_rendering(&self) -> bool {
        matches!(
            self.phase.get(),
            Phase::Captured | Phase::UpdateCallbackCalled
        )
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#view-transition-page-visibility-change-steps>
    pub(crate) fn page_is_hidden(&self, cx: &mut JSContext) {
        let global = self.global();
        let mut realm = enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        self.skip_with(cx, Error::InvalidState(Some(
            "The document is not visible any more.".to_owned(),
        )));
    }

    fn skip_with(&self, cx: &mut JSContext, error: Error) {
        let global = self.global();
        rooted!(&in(cx) let mut reason = UndefinedValue());
        error.to_jsval(cx, &global, reason.handle_mut());
        self.skip(cx, reason.handle());
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#skip-the-view-transition>
    fn skip(&self, cx: &mut JSContext, reason: HandleValue) {
        let phase = self.phase.get();
        if phase == Phase::Done {
            return;
        }
        self.phase.set(Phase::Done);
        if let Some(page) = self.leads_to.take() {
            ScriptThread::let_navigation_go_on(page, None);
        }
        if phase < Phase::UpdateCallbackCalled && !self.has_old_pictures.replace(true) {
            self.queue_update_callback();
        }
        self.clear(cx);
        let ready = self.ready.root(cx);
        if ready.is_pending() {
            ready.reject(cx, reason);
        }
        self.finishes_with_callback.set(true);
        self.finish_with_callback(cx);
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#schedule-the-update-callback>
    fn queue_update_callback(&self) {
        self.document.add_transition_callback(self);
        let document = Trusted::new(&*self.document);
        self.global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(call_view_transition_update_callbacks: move |cx| {
                document.root().call_transition_callbacks(cx);
            }));
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#call-the-update-callback>
    pub(crate) fn call_update_callback(&self, cx: &mut JSContext) {
        let global = self.global();
        let mut realm = enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        if self.phase.get() != Phase::Done {
            self.phase.set(Phase::UpdateCallbackCalled);
            let this = Trusted::new(self);
            global.run_steps_after_a_timeout(
                DOMString::from("view transition"),
                LONGEST_UPDATE_IN_MILLISECONDS,
                move |cx, global| {
                    let this = this.root();
                    if this.phase.get() == Phase::UpdateCallbackCalled {
                        let mut realm = enter_auto_realm(cx, global);
                        let cx = &mut realm.current_realm();
                        this.skip_with(cx, Error::Timeout(Some(
                            "The page took too long to change itself.".to_owned(),
                        )));
                    }
                },
            );
        }
        let callback = self.callback.borrow_mut().take();
        let result = match callback {
            Some(callback) => {
                let callback: RootedCallback<_> = callback.root(cx);
                match callback.Call__(cx, ExceptionHandling::Rethrow) {
                    Ok(result) => result,
                    Err(error) => {
                        rooted!(&in(cx) let mut reason = UndefinedValue());
                        error.to_jsval(cx, &global, reason.handle_mut());
                        Promise::new_rejected(cx, &global, reason.handle())
                    },
                }
            },
            None => Promise::new_resolved(cx, &global, HandleValue::undefined()),
        };
        let has_changed = |is_fulfilled| {
            Box::new(PageHasChanged {
                transition: Dom::from_ref(self),
                is_fulfilled,
            }) as Box<dyn Callback>
        };
        let handler = PromiseNativeHandler::new(
            cx,
            &global,
            Some(has_changed(true)),
            Some(has_changed(false)),
        );
        result.append_native_handler(cx, &handler);
    }

    /// A transition that was skipped ends with the change of the page.
    fn finish_with_callback(&self, cx: &mut JSContext) {
        if !self.finishes_with_callback.get() {
            return;
        }
        let (result, finished) = (
            self.update_callback_done.root(cx),
            self.finished.root(cx),
        );
        if result.is_fulfilled() && !result.is_rejected() && finished.is_pending() {
            finished.resolve_native(cx, &());
        }
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#perform-pending-transition-operations>
    pub(crate) fn perform_pending_operations(&self, cx: &mut JSContext) {
        match self.phase.get() {
            Phase::PendingCapture => self.set_up(cx),
            Phase::Animating => self.handle_frame(cx),
            _ => {},
        }
    }

    /// The frame with the old pictures is on its way. The page may not change before it is painted,
    /// or WebRender could leave it out.
    pub(crate) fn page_was_painted(&self) {
        if self.phase.get() != Phase::PendingCapture {
            return;
        }
        self.phase.set(Phase::Captured);
        let this = Trusted::new(self);
        // Nothing is painted while the window can't be seen.
        self.global().run_steps_after_a_timeout(
            DOMString::from("old pictures of a view transition"),
            LONGEST_WAIT_FOR_PICTURES_IN_MILLISECONDS,
            move |_, _| this.root().old_pictures_are_painted(),
        );
    }

    pub(crate) fn old_pictures_are_painted(&self) {
        if self.is_leaving.get() {
            if self.phase.get() == Phase::Captured &&
                let Some(page) = self.leads_to.take()
            {
                let before = PageBefore {
                    parts: self
                        .parts
                        .take()
                        .into_iter()
                        .filter_map(|part| Some((part.name, part.classes, part.old?)))
                        .collect(),
                    window_size: self.window_size.get(),
                    origin: self.document.origin().immutable().clone(),
                    left_at: Instant::now(),
                };
                ScriptThread::let_navigation_go_on(page, Some(before));
            }
            return;
        }
        if self.phase.get() == Phase::Captured && !self.has_old_pictures.replace(true) {
            self.queue_update_callback();
        }
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#setup-view-transition>
    fn set_up(&self, cx: &mut JSContext) {
        // Transitions that were skipped change the page first.
        self.document.call_transition_callbacks(cx);
        if self.phase.get() != Phase::PendingCapture {
            return;
        }
        let Some(states) = self.current_states(cx) else {
            self.skip_with(cx, Error::InvalidState(Some(
                "Two elements have the same view-transition-name.".to_owned(),
            )));
            return;
        };
        self.window_size.set(self.current_window_size());
        let keys = self.new_keys(states.len());
        let mut captures = TransitionCaptures {
            shows_pictures: true,
            is_page_of_tab: self.document.window().is_top_level(),
            ..Default::default()
        };
        *self.parts.safe_borrow_mut(cx.no_gc()) = states
            .into_iter()
            .zip(keys)
            .map(|((name, _, candidate), key)| {
                let state = State::new(&candidate, key);
                add_capture(&mut captures, &candidate, &state);
                Part {
                    name,
                    classes: candidate.classes,
                    old: Some(state),
                    new: None,
                    new_element: None,
                    elements: Default::default(),
                }
            })
            .collect();
        self.document
            .window()
            .layout()
            .set_transition_captures(Some(captures));
    }

    fn current_window_size(&self) -> Size2D<f32, CSSPixel> {
        self.document.window().viewport_details().size
    }

    fn new_keys(&self, count: usize) -> Vec<ImageKey> {
        if count == 0 {
            return vec![];
        }
        let window = self.document.window();
        let keys = window
            .paint_api()
            .generate_image_keys_blocking(window.webview_id(), count);
        let updates: Vec<_> = keys.iter().copied().map(ImageUpdate::AddSnapshot).collect();
        window
            .paint_api()
            .update_images(window.webview_id().into(), updates.into());
        keys
    }

    /// The elements that take part now, in the order in which they are painted. Nothing if two have
    /// the same name.
    #[expect(unsafe_code)]
    fn current_states(
        &self,
        cx: &mut JSContext,
    ) -> Option<Vec<(Atom, DomRoot<Element>, TransitionCandidate)>> {
        let window = self.document.window();
        window.layout_reflow(cx, QueryMsg::FlushForUpdateTheRenderingQuery);
        let mut candidates = window.layout().query_transition_candidates();
        limit_pictures(
            &mut candidates,
            window.viewport_details().size,
            window.device_pixel_ratio().get(),
        );
        let mut names = FxHashSet::default();
        let mut nodes = FxHashSet::default();
        let mut states = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            if !nodes.insert(candidate.node) {
                continue;
            }
            let node = unsafe { from_untrusted_node_address(candidate.node.into()) };
            let Some(element) = DomRoot::downcast::<Element>(node) else {
                continue;
            };
            let mut trees_around = 0;
            let mut tree = element.containing_shadow_root();
            while let Some(shadow_root) = tree {
                trees_around += 1;
                tree = shadow_root.Host().containing_shadow_root();
            }
            // Only names that the document itself gives count.
            if i32::from(candidate.scope) != trees_around {
                continue;
            }
            // It has lost its name during the transition.
            if candidate.name == atom!("none") {
                states.push((candidate.name.clone(), element, candidate));
                continue;
            }
            let name = self.name_of(&element, &candidate.name);
            if !names.insert(name.clone()) {
                return None;
            }
            states.push((name, element, candidate));
        }
        Some(states)
    }

    /// <https://drafts.csswg.org/css-view-transitions-2/#auto-vt-name>
    fn name_of(&self, element: &Element, name: &Atom) -> Atom {
        if *name != Atom::from("auto") && *name != Atom::from("match-element") {
            return name.clone();
        }
        if *name == Atom::from("auto") &&
            let Some(id) = element.get_id()
        {
            return Atom::from(format!("-ua-id-{id}"));
        }
        let mut named = self.named.borrow_mut();
        let place = named
            .iter()
            .position(|other| &**other == element)
            .unwrap_or_else(|| {
                named.push(Dom::from_ref(element));
                named.len() - 1
            });
        Atom::from(format!("-ua-auto-{place}"))
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#activate-view-transition>
    fn activate(&self, cx: &mut JSContext) {
        if self.phase.get() == Phase::Done {
            return;
        }
        let invalid = |message: &str| Error::InvalidState(Some(message.to_owned()));
        if self.document.Hidden() {
            return self.skip_with(cx, invalid("The document is not visible."));
        }
        if self.window_size.get() != self.current_window_size() {
            return self.skip_with(cx, invalid("The window has got another size."));
        }
        let root = self.document.GetDocumentElement();
        let Some(root) = root.filter(|root| self.root.get().as_ref() == Some(root)) else {
            return self.skip_with(cx, invalid("The root element has changed."));
        };
        // From now on the page is shown without the old pictures in it.
        self.document.window().layout().set_transition_captures(None);
        let Some(states) = self.current_states(cx) else {
            return self.skip_with(
                cx,
                invalid("Two elements have the same view-transition-name."),
            );
        };
        let keys = self.new_keys(states.len());
        {
            let mut parts = self.parts.safe_borrow_mut(cx.no_gc());
            for ((name, element, candidate), key) in states.into_iter().zip(keys) {
                let state = State::new(&candidate, key);
                match parts.iter_mut().find(|part| part.name == name) {
                    Some(part) => {
                        part.classes = candidate.classes;
                        part.new = Some(state);
                        part.new_element = Some(Dom::from_ref(&*element));
                    },
                    None => parts.push(Part {
                        name,
                        classes: candidate.classes,
                        old: None,
                        new: Some(state),
                        new_element: Some(Dom::from_ref(&*element)),
                        elements: Default::default(),
                    }),
                }
            }
        }
        self.phase.set(Phase::Animating);
        self.make_pseudo_elements(cx, &root);
        self.update_styles(cx);
        self.update_captures();
        self.document
            .add_rendering_update_reason(RenderingUpdateReason::ViewTransition);
        let ready = self.ready.root(cx);
        ready.resolve_native(cx, &());
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#setup-transition-pseudo-elements>
    fn make_pseudo_elements(&self, cx: &mut JSContext, root: &Element) {
        let shadow_root = root.shadow_root().unwrap_or_else(|| {
            let shadow_root = root
                .attach_shadow(
                    cx,
                    IsUserAgentWidget::BesideChildren,
                    ShadowRootMode::Closed,
                    false,
                    false,
                    false,
                    SlotAssignmentMode::Manual,
                )
                .expect("Attaching UA shadow root failed");
            shadow_root.upcast::<Node>().mark_in_ua_widget();
            shadow_root
        });
        let new_element = |cx: &mut JSContext, pseudo_element, id: Option<String>| {
            let element = Element::create(
                cx,
                QualName::new(None, ns!(html), local_name!("div")),
                None,
                &self.document,
                ElementCreator::ScriptCreated,
                CustomElementCreationMode::Asynchronous,
                None,
            );
            element.upcast::<Node>().mark_in_ua_widget();
            element
                .upcast::<Node>()
                .set_implemented_pseudo_element(pseudo_element);
            if let Some(id) = id {
                element.set_string_attribute(cx, &local_name!("id"), id.into());
            }
            element
        };
        let append = |cx: &mut JSContext, parent: &Node, child: &Element| {
            let _ = parent.AppendChild(cx, child.upcast());
        };

        let overlay = new_element(cx, PseudoElement::ViewTransition, None);
        let parts: Vec<_> = self
            .parts
            .borrow()
            .iter()
            .map(|part| {
                (
                    TransitionPart::new(Some(&part.name), &part.classes),
                    part.old.as_ref().map(State::picture),
                    part.new.as_ref().map(State::picture),
                )
            })
            .collect();
        for (index, (part, old, new)) in parts.into_iter().enumerate() {
            let id = |kind: &str| Some(format!("{kind}{index}"));
            let group = new_element(cx, PseudoElement::ViewTransitionGroup(part), id("g"));
            let pair = new_element(cx, PseudoElement::ViewTransitionImagePair(part), id("p"));
            let mut picture = |pseudo_element, kind, picture: Option<TransitionPicture>| {
                let element = new_element(cx, pseudo_element, id(kind));
                element.upcast::<Node>().set_transition_picture(Some(picture?));
                append(cx, pair.upcast(), &element);
                Some(Dom::from_ref(&*element))
            };
            let old = picture(PseudoElement::ViewTransitionOld(part), "o", old);
            let new = picture(PseudoElement::ViewTransitionNew(part), "n", new);
            append(cx, group.upcast(), &pair);
            append(cx, overlay.upcast(), &group);
            self.parts.safe_borrow_mut(cx.no_gc())[index].elements = [
                Some(Dom::from_ref(&*group)),
                Some(Dom::from_ref(&*pair)),
                old,
                new,
            ];
        }
        append(cx, shadow_root.upcast(), &overlay);
        self.document
            .overlay_handler()
            .add_an_element_to_the_top_layer(&overlay, cx.no_gc());
        self.overlay.set(Some(&overlay));
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#update-pseudo-element-styles>
    fn update_styles(&self, cx: &mut JSContext) {
        let Some(overlay) = self.overlay.get() else {
            return;
        };
        let mut css = KEYFRAMES.to_owned();
        for (index, part) in self.parts.borrow().iter().enumerate() {
            let Some(now) = part.new.as_ref().or(part.old.as_ref()) else {
                continue;
            };
            let _ = write!(css, "#g{index}{{{}{}", now.place(), now.styles);
            if let (Some(old), Some(_)) = (&part.old, &part.new) {
                let mut name = String::new();
                let _ = cssparser::serialize_identifier(
                    &format!("-ua-view-transition-group-anim-{}", part.name),
                    &mut name,
                );
                let _ = write!(
                    css,
                    "animation-name:{name}}}\
                     @keyframes {name}{{from{{{}{}}}}}\
                     #p{index}{{isolation:isolate}}\
                     #o{index}{{animation-name:-ua-view-transition-fade-out,\
                     -ua-mix-blend-mode-plus-lighter}}\
                     #n{index}{{animation-name:-ua-view-transition-fade-in,\
                     -ua-mix-blend-mode-plus-lighter}}",
                    old.place(),
                    old.backdrop_filter(),
                );
            } else {
                let _ = write!(
                    css,
                    "}}#o{index}{{animation-name:-ua-view-transition-fade-out}}\
                     #n{index}{{animation-name:-ua-view-transition-fade-in}}"
                );
            }
        }
        if self
            .stylesheet
            .borrow()
            .as_ref()
            .is_some_and(|(current, _)| *current == css)
        {
            return;
        }
        let Some(shadow_root) = overlay.containing_shadow_root() else {
            return;
        };
        self.remove_stylesheet(&shadow_root, &overlay);
        let lock = self.document.style_shared_author_lock();
        let stylesheet = ServoArc::new(Stylesheet::from_str(
            &css,
            self.document.url().into_url().into(),
            Origin::Author,
            ServoArc::new(lock.wrap(MediaList::empty())),
            lock.clone(),
            None,
            None,
            QuirksMode::NoQuirks,
            AllowImportRules::No,
        ));
        shadow_root.add_owned_stylesheet(cx.no_gc(), &overlay, stylesheet.clone());
        *self.stylesheet.borrow_mut() = Some((css, stylesheet));
    }

    fn remove_stylesheet(&self, shadow_root: &ShadowRoot, overlay: &Element) {
        if let Some((_, stylesheet)) = self.stylesheet.take() {
            shadow_root.remove_stylesheet(
                StylesheetSource::Element(Dom::from_ref(overlay)),
                &stylesheet,
            );
        }
    }

    /// Tells layout which parts of the page go into pictures.
    fn update_captures(&self) {
        let mut captures = TransitionCaptures {
            overlay: self
                .overlay
                .get()
                .map(|overlay| overlay.upcast::<Node>().to_opaque()),
            is_page_of_tab: self.document.window().is_top_level(),
            ..Default::default()
        };
        for part in self.parts.borrow().iter() {
            let (Some(element), Some(state)) = (&part.new_element, &part.new) else {
                continue;
            };
            if element.is_document_element() {
                captures.root = Some(state.capture());
            } else {
                captures
                    .elements
                    .insert(element.upcast::<Node>().to_opaque(), state.capture());
            }
        }
        self.document
            .window()
            .layout()
            .set_transition_captures(Some(captures));
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#handle-transition-frame>
    fn handle_frame(&self, cx: &mut JSContext) {
        let states = self.current_states(cx);
        if self.waiting_for.get() == 0 && !self.has_active_animations() {
            self.phase.set(Phase::Done);
            let this = Trusted::new(self);
            self.global()
                .task_manager()
                .dom_manipulation_task_source()
                .queue(task!(finish_view_transition: move |cx| {
                    let this = this.root();
                    this.clear(cx);
                    this.finished.root(cx).resolve_native(cx, &());
                }));
            return;
        }
        if self.window_size.get() != self.current_window_size() {
            self.skip_with(cx, Error::InvalidState(Some(
                "The window has got another size.".to_owned(),
            )));
            return;
        }
        // <https://drafts.csswg.org/css-view-transitions-1/#update-pseudo-element-styles>
        let Some(states) = states else {
            self.skip_with(cx, Error::InvalidState(Some(
                "Two elements have the same view-transition-name.".to_owned(),
            )));
            return;
        };
        let states: FxHashMap<OpaqueNode, TransitionCandidate> = states
            .into_iter()
            .map(|(_, _, candidate)| (candidate.node, candidate))
            .collect();
        let mut has_lost_one = false;
        let mut has_changed = false;
        for part in self.parts.safe_borrow_mut(cx.no_gc()).iter_mut() {
            let (Some(element), Some(state)) = (&part.new_element, &mut part.new) else {
                continue;
            };
            let Some(candidate) = states.get(&element.upcast::<Node>().to_opaque()) else {
                has_lost_one = true;
                continue;
            };
            let now = State::new(candidate, state.key);
            if now.size == state.size &&
                now.transform == state.transform &&
                now.area == state.area &&
                now.styles == state.styles
            {
                continue;
            }
            has_changed = true;
            let has_other_picture = now.picture() != state.picture();
            *state = now;
            if has_other_picture && let Some(element) = &part.elements[3] {
                let node = element.upcast::<Node>();
                node.set_transition_picture(Some(state.picture()));
                node.dirty(cx.no_gc(), NodeDamage::Other);
            }
        }
        if has_lost_one {
            self.skip_with(cx, Error::InvalidState(Some(
                "An element of the view transition is not shown any more.".to_owned(),
            )));
            return;
        }
        if has_changed {
            self.update_styles(cx);
            self.update_captures();
        }
    }

    fn has_active_animations(&self) -> bool {
        let Some(overlay) = self.overlay.get() else {
            return false;
        };
        let mut nodes = vec![overlay.upcast::<Node>().to_opaque()];
        for part in self.parts.borrow().iter() {
            nodes.extend(
                part.elements
                    .iter()
                    .flatten()
                    .map(|element| element.upcast::<Node>().to_opaque()),
            );
        }
        self.document
            .animation_manager()
            .has_active_animations_of(&nodes)
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#clear-view-transition>
    fn clear(&self, cx: &mut JSContext) {
        let is_active = self
            .document
            .active_view_transition()
            .is_some_and(|active| &*active == self);
        if !is_active {
            return;
        }
        if let Some(overlay) = self.overlay.take() {
            if let Some(shadow_root) = overlay.containing_shadow_root() {
                self.remove_stylesheet(&shadow_root, &overlay);
            }
            self.document
                .overlay_handler()
                .remove_an_element_from_the_top_layer_immediately(&overlay, cx.no_gc());
            overlay.upcast::<Node>().remove_self(cx);
        }
        if let Some(root) = self.root.get() {
            root.set_transition_types(cx.no_gc(), vec![]);
            root.set_state(cx.no_gc(), ElementState::ACTIVE_VIEW_TRANSITION, false);
        }
        self.document.window().layout().set_transition_captures(None);
        let parts = std::mem::take(&mut *self.parts.safe_borrow_mut(cx.no_gc()));
        self.document.delete_transition_pictures_later(
            parts
                .iter()
                .flat_map(|part| [&part.old, &part.new])
                .flatten()
                .map(|state| state.key),
        );
        self.named.safe_borrow_mut(cx.no_gc()).clear();
        self.document.set_active_view_transition(None);
    }

    /// The element of a pseudo-element such as `::view-transition-group(name)`.
    fn element_of(&self, pseudo_element: PseudoElement) -> Option<DomRoot<Element>> {
        let (part, index) = match pseudo_element {
            PseudoElement::ViewTransition => return self.overlay.get(),
            PseudoElement::ViewTransitionGroup(part) => (part, 0),
            PseudoElement::ViewTransitionImagePair(part) => (part, 1),
            PseudoElement::ViewTransitionOld(part) => (part, 2),
            PseudoElement::ViewTransitionNew(part) => (part, 3),
            _ => return None,
        };
        let name = part.name()?;
        self.parts
            .borrow()
            .iter()
            .find(|part| part.name == name)?
            .elements[index]
            .as_ref()
            .map(|element| element.as_rooted())
    }

    /// Where in the tree a pseudo-element is.
    fn place_of(&self, pseudo_element: PseudoElement) -> Option<usize> {
        let element = self.element_of(pseudo_element)?;
        let place = self
            .parts
            .borrow()
            .iter()
            .flat_map(|part| &part.elements)
            .position(|other| other.as_deref() == Some(&*element));
        Some(place.map_or(0, |place| place + 1))
    }
}

fn add_capture(
    captures: &mut TransitionCaptures,
    candidate: &TransitionCandidate,
    state: &State,
) {
    if candidate.is_root {
        captures.root = Some(state.capture());
    } else {
        captures.elements.insert(candidate.node, state.capture());
    }
}

impl Element {
    /// Sanderling: the element that stands for a part of the running view transition, if this is
    /// the root element.
    pub(crate) fn transition_part(&self, part: PseudoElement) -> Option<DomRoot<Element>> {
        let transition = self.owner_document().active_view_transition()?;
        (transition.root.get().as_deref() == Some(self))
            .then(|| transition.element_of(part))
            .flatten()
    }
}

impl Document {
    /// Sanderling: for sorting animations.
    pub(crate) fn place_of_transition_part(&self, part: PseudoElement) -> Option<usize> {
        self.active_view_transition()?.place_of(part)
    }
}

/// What scripts see in place of an element of a view transition's tree: the root, and the
/// pseudo-element.
pub(crate) fn transition_part_of(element: &Element) -> Option<(DomRoot<Element>, PseudoElement)> {
    let pseudo_element = element
        .upcast::<Node>()
        .implemented_pseudo_element()
        .filter(PseudoElement::is_transition_part)?;
    Some((
        element.containing_shadow_root()?.Host(),
        pseudo_element.without_classes(),
    ))
}

impl js::gc::Rootable for PageHasChanged {}

/// The promise of the page's function has a result.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct PageHasChanged {
    transition: Dom<ViewTransition>,
    is_fulfilled: bool,
}

impl Callback for PageHasChanged {
    fn callback(&self, cx: &mut CurrentRealm, value: HandleValue) {
        let transition = self.transition.as_rooted();
        let result = transition.update_callback_done.root(cx);
        if self.is_fulfilled {
            result.resolve_native(cx, &());
            transition.finish_with_callback(cx);
            transition.activate(cx);
            return;
        }
        result.reject(cx, value);
        transition.skip(cx, value);
        let finished = transition.finished.root(cx);
        if finished.is_pending() {
            finished.reject(cx, value);
        }
    }
}

impl js::gc::Rootable for HasWaited {}

/// A promise of `waitUntil()` has a result.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct HasWaited {
    transition: Dom<ViewTransition>,
}

impl Callback for HasWaited {
    fn callback(&self, _: &mut CurrentRealm, _: HandleValue) {
        let transition = &self.transition;
        transition
            .waiting_for
            .set(transition.waiting_for.get().saturating_sub(1));
        transition
            .document
            .add_rendering_update_reason(RenderingUpdateReason::ViewTransition);
    }
}

impl ViewTransitionMethods<crate::DomTypeHolder> for ViewTransition {
    /// <https://drafts.csswg.org/css-view-transitions-1/#dom-viewtransition-updatecallbackdone>
    fn UpdateCallbackDone(&self, cx: &mut JSContext) -> RootedPromise {
        self.update_callback_done.root(cx)
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#dom-viewtransition-ready>
    fn Ready(&self, cx: &mut JSContext) -> RootedPromise {
        self.ready.root(cx)
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#dom-viewtransition-finished>
    fn Finished(&self, cx: &mut JSContext) -> RootedPromise {
        self.finished.root(cx)
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#dom-viewtransition-skiptransition>
    fn SkipTransition(&self, cx: &mut JSContext) {
        self.skip_with(cx, Error::Abort(Some(
            "The view transition was skipped.".to_owned(),
        )));
    }

    /// <https://drafts.csswg.org/css-view-transitions-2/#dom-viewtransition-types>
    fn Types(&self) -> DomRoot<ViewTransitionTypeSet> {
        self.types.as_rooted()
    }

    /// <https://drafts.csswg.org/css-view-transitions-2/#dom-viewtransition-transitionroot>
    fn GetTransitionRoot(&self) -> Option<DomRoot<Element>> {
        self.root.get()
    }

    /// <https://drafts.csswg.org/css-view-transitions-2/#dom-viewtransition-waituntil>
    fn WaitUntil(&self, cx: &mut CurrentRealm, promise: &Promise) {
        self.waiting_for.set(self.waiting_for.get() + 1);
        let settled = || {
            Box::new(HasWaited {
                transition: Dom::from_ref(self),
            }) as Box<dyn Callback>
        };
        let global = self.global();
        let handler = PromiseNativeHandler::new(cx, &global, Some(settled()), Some(settled()));
        promise.append_native_handler(cx, &handler);
    }
}

/// A page can give a name to each row of a very long list. When all pictures together would take too
/// much memory, those out of the window go without one first. Their groups still move.
fn limit_pictures(
    candidates: &mut [TransitionCandidate],
    window_size: Size2D<f32, CSSPixel>,
    device_pixels_per_pixel: f32,
) {
    let bytes_of = |candidate: &TransitionCandidate| {
        let pixels = candidate.area.size.area() * device_pixels_per_pixel * device_pixels_per_pixel;
        pixels.min(LARGEST_PICTURE_IN_PIXELS) * 4.
    };
    if candidates.iter().map(bytes_of).sum::<f32>() <= MOST_BYTES_OF_PICTURES {
        return;
    }
    let window = LayoutRect::from_size(window_size.cast_unit());
    let mut left = MOST_BYTES_OF_PICTURES;
    for is_in_window in [true, false] {
        for candidate in candidates.iter_mut() {
            let area = candidate.area.to_box2d().cast_unit();
            let is_seen = candidate
                .transform
                .outer_transformed_box2d(&area)
                .is_some_and(|area| area.intersects(&window));
            if is_seen != is_in_window {
                continue;
            }
            let bytes = bytes_of(candidate);
            if bytes <= left {
                left -= bytes;
            } else {
                candidate.area = Rect::zero();
            }
        }
    }
}
