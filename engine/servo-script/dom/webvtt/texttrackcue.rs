/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::cmp::Ordering;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::domstring::TracedDOMString;
use script_bindings::inheritance::Castable;

use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::TextTrackCueBinding::TextTrackCueMethods;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::eventtarget::EventTarget;
use crate::dom::node::Node;
use crate::dom::texttrack::TextTrack;
use crate::dom::webvtt::rules_for_rendering::RulesForUpdatingTheTextTrackRendering;

#[dom_struct]
pub(crate) struct TextTrackCue {
    eventtarget: EventTarget,
    /// <https://html.spec.whatwg.org/multipage/#text-track-cue-identifier>
    id: DomRefCell<TracedDOMString>,
    /// <https://html.spec.whatwg.org/multipage/#dom-texttrackcue-track>
    text_track: MutNullableDom<TextTrack>,
    /// <https://html.spec.whatwg.org/multipage/#text-track-cue-start-time>
    start_time: Cell<f64>,
    /// <https://html.spec.whatwg.org/multipage/#text-track-cue-end-time>
    end_time: Cell<f64>,
    /// <https://html.spec.whatwg.org/multipage/#text-track-cue-pause-on-exit-flag>
    pause_on_exit: Cell<bool>,
    /// <https://html.spec.whatwg.org/multipage/#text-track-cue-active-flag>
    active: Cell<bool>,
    /// <https://html.spec.whatwg.org/multipage/#text-track-cue-order>
    /// > in the order they were last added to their respective
    /// > text track list of cues, oldest first
    initial_index_in_list: Cell<usize>,
    /// <https://html.spec.whatwg.org/multipage/#rules-for-updating-the-text-track-rendering>
    rules_for_updating_the_text_track_rendering: RulesForUpdatingTheTextTrackRendering,
    /// <https://html.spec.whatwg.org/multipage/#text-track-cue-display-state>
    display_state: MutNullableDom<Node>,
}

impl TextTrackCue {
    pub(crate) fn new_inherited(
        id: DOMString,
        start_time: f64,
        end_time: f64,
        text_track: Option<&TextTrack>,
        rules_for_updating_the_text_track_rendering: RulesForUpdatingTheTextTrackRendering,
    ) -> TextTrackCue {
        TextTrackCue {
            eventtarget: EventTarget::new_inherited(),
            id: DomRefCell::new(id.traced()),
            text_track: MutNullableDom::new(text_track),
            start_time: Cell::new(start_time),
            end_time: Cell::new(end_time),
            pause_on_exit: Cell::new(false),
            active: Default::default(),
            initial_index_in_list: Default::default(),
            rules_for_updating_the_text_track_rendering,
            display_state: Default::default(),
        }
    }

    pub(crate) fn id(&self) -> DOMString {
        self.id.borrow().clone().root()
    }

    pub(crate) fn get_text_track(&self) -> Option<DomRoot<TextTrack>> {
        self.text_track.get()
    }

    pub(crate) fn set_text_track(&self, text_track: Option<&TextTrack>) {
        self.text_track.set(text_track);
    }

    pub(crate) fn start_time(&self) -> f64 {
        self.start_time.get()
    }

    pub(crate) fn end_time(&self) -> f64 {
        self.end_time.get()
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.get()
    }

    pub(crate) fn set_active(&self, active: bool) {
        self.active.set(active)
    }

    pub(crate) fn set_initial_index_in_list(&self, initial_index_in_list: usize) {
        self.initial_index_in_list.set(initial_index_in_list);
    }

    /// <https://html.spec.whatwg.org/multipage/#rules-for-updating-the-text-track-rendering>
    pub(crate) fn rules_for_updating_the_text_track_rendering(
        &self,
    ) -> RulesForUpdatingTheTextTrackRendering {
        // https://html.spec.whatwg.org/multipage/#text-track-model:rules-for-updating-the-text-track-rendering
        // > A text track cue is associated with rules for updating the text track rendering,
        // > as defined by the specification for the specific kind of text track cue.
        // > These rules are used specifically when the object representing the cue
        // > is added to a TextTrack object using the addCue() method.
        self.rules_for_updating_the_text_track_rendering
    }

    pub(crate) fn display_state(&self) -> Option<DomRoot<Node>> {
        self.display_state.get()
    }

    pub(crate) fn set_display_state(&self, display_state: Option<&Node>) {
        self.display_state.set(display_state)
    }

    /// Sanderling: takes its boxes off the video, and its region if nothing else is in there.
    pub(crate) fn hide(&self, cx: &mut JSContext) {
        let Some(shown) = self.display_state.take() else {
            return;
        };
        let parent = shown.GetParentNode();
        shown.remove_self(cx);
        if let Some(parent) = parent &&
            parent.GetFirstChild().is_none() &&
            parent
                .downcast::<Element>()
                .is_some_and(|parent| *parent.ClassName().str() == *"cue-region")
        {
            parent.remove_self(cx);
        }
    }

    /// Sanderling: shows it anew if it is on the video, once the script that changed it is done.
    pub(crate) fn changed(&self) {
        if self.display_state.get().is_none() {
            return;
        }
        let this = Trusted::new(self);
        self.global()
            .task_manager()
            .media_element_task_source()
            .queue(task!(cue_changed: move |cx| {
                let this = this.root();
                let list = this.get_text_track().and_then(|track| track.track_list());
                if this.display_state.get().is_some() && let Some(list) = list {
                    this.hide(cx);
                    list.update_rendering(cx);
                }
            }));
    }

    /// Sanderling: its times have changed, so it may have to come or go.
    fn times_changed(&self) {
        let Some(text_track) = self.text_track.get() else {
            return;
        };
        text_track.sort_cue_list();
        let this = Trusted::new(self);
        self.global()
            .task_manager()
            .media_element_task_source()
            .queue(task!(cue_times_changed: move |cx| {
                let track = this.root().get_text_track();
                if let Some(list) = track.and_then(|track| track.track_list()) {
                    list.cue_times_changed(cx);
                }
            }));
    }
}

impl TextTrackCueMethods<crate::DomTypeHolder> for TextTrackCue {
    /// <https://html.spec.whatwg.org/multipage/#dom-texttrackcue-id>
    fn Id(&self) -> DOMString {
        self.id()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-texttrackcue-id>
    fn SetId(&self, value: DOMString) {
        *self.id.borrow_mut() = value.traced();
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-texttrackcue-track>
    fn GetTrack(&self) -> Option<DomRoot<TextTrack>> {
        self.get_text_track()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-texttrackcue-starttime>
    fn StartTime(&self) -> Finite<f64> {
        Finite::wrap(self.start_time.get())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-texttrackcue-starttime>
    fn SetStartTime(&self, value: Finite<f64>) {
        self.start_time.set(*value);
        self.times_changed();
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-texttrackcue-endtime>
    fn EndTime(&self) -> Finite<f64> {
        Finite::wrap(self.end_time.get())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-texttrackcue-endtime>
    fn SetEndTime(&self, value: Finite<f64>) {
        self.end_time.set(*value);
        self.times_changed();
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-texttrackcue-pauseonexit>
    fn PauseOnExit(&self) -> bool {
        self.pause_on_exit.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-texttrackcue-pauseonexit>
    fn SetPauseOnExit(&self, value: bool) {
        self.pause_on_exit.set(value);
    }

    // https://html.spec.whatwg.org/multipage/#handler-texttrackcue-onenter
    event_handler!(enter, GetOnenter, SetOnenter);

    // https://html.spec.whatwg.org/multipage/#handler-texttrackcue-onexit
    event_handler!(exit, GetOnexit, SetOnexit);
}

impl PartialOrd for TextTrackCue {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TextTrackCue {
    /// <https://html.spec.whatwg.org/multipage/#text-track-cue-order>
    fn cmp(&self, other: &TextTrackCue) -> Ordering {
        // > cues must be sorted by their start time, earliest first;
        self.start_time
            .get()
            .total_cmp(&other.start_time.get())
            .then_with(|| {
                // > then, any cues with the same start time must be sorted by their end time, latest first;
                self.end_time
                    .get()
                    .total_cmp(&other.end_time.get())
                    .reverse()
                    .then_with(|| {
                        // > and finally, any cues with identical end times must be sorted in the order
                        // > they were last added to their respective text track list of cues,
                        // > oldest first (so e.g. for cues from a WebVTT file,
                        // > that would initially be the order in which the cues were listed in the file).
                        self.initial_index_in_list
                            .get()
                            .cmp(&other.initial_index_in_list.get())
                    })
            })
    }
}
