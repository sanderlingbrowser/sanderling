/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: a timeline that follows scrolling, for scripts.

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use layout_api::{QueryMsg, ScrollContainerQueryFlags};
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::{Dom, DomRoot};
use style::values::computed::animation::ScrollAxis as ComputedAxis;
use time::Duration;

use crate::dom::animationtimeline::AnimationTimeline;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::ScrollTimelineBinding::{
    ScrollAxis, ScrollTimelineMethods, ScrollTimelineOptions,
};
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::element::Element;
use crate::dom::node::Node;
use crate::dom::progress::{ProgressGeometry, ProgressResolver, ProgressSource, ScrollSource};
use crate::dom::viewtimeline::ViewTimeline;
use crate::dom::window::Window;

/// <https://drafts.csswg.org/scroll-animations-1/#scrolltimeline>
#[dom_struct]
pub(crate) struct ScrollTimeline {
    animation_timeline: AnimationTimeline,
    window: Dom<Window>,
    /// Not used for the way of an element through the box that scrolls it.
    source: MutNullableDom<Element>,
    #[no_trace]
    #[ignore_malloc_size_of = "Small"]
    axis: ComputedAxis,
    /// Where it was the last time that somebody looked, and the time of the page then. It stays the
    /// same within a frame.
    #[no_trace]
    #[ignore_malloc_size_of = "Small"]
    sample: Cell<Option<(f64, Option<ProgressGeometry>)>>,
}

impl ScrollTimeline {
    pub(crate) fn new_inherited(
        window: &Window,
        source: Option<&Element>,
        axis: ComputedAxis,
    ) -> Self {
        Self {
            animation_timeline: AnimationTimeline::new_inherited(Duration::ZERO),
            window: Dom::from_ref(window),
            source: MutNullableDom::new(source),
            axis,
            sample: Cell::new(None),
        }
    }

    fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        source: Option<&Element>,
        axis: ComputedAxis,
    ) -> DomRoot<Self> {
        let timeline = Self::new_inherited(window, source, axis);
        reflect_dom_object_with_proto(cx, Box::new(timeline), window, proto)
    }

    /// The object for a timeline of a stylesheet.
    pub(crate) fn of_style(
        cx: &mut JSContext,
        window: &Window,
        source: &ProgressSource,
    ) -> DomRoot<Self> {
        match source {
            ProgressSource::Scroll { source, axis } => {
                let source = match source {
                    ScrollSource::Viewport => window.Document().GetScrollingElement(cx),
                    ScrollSource::Element(element) => Some(element.clone()),
                };
                Self::new(cx, window, None, source.as_deref(), *axis)
            },
            ProgressSource::View {
                subject,
                axis,
                inset,
            } => DomRoot::upcast(ViewTimeline::new(
                cx,
                window,
                None,
                subject,
                *axis,
                inset.clone(),
            )),
        }
    }

    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    /// What it follows, if anything.
    pub(crate) fn follows(&self, resolver: &ProgressResolver) -> Option<ProgressSource> {
        if let Some(view) = self.downcast::<ViewTimeline>() {
            let (subject, inset) = view.subject_and_inset();
            return Some(ProgressSource::View {
                subject,
                axis: self.axis,
                inset,
            });
        }
        Some(ProgressSource::Scroll {
            source: resolver.source_of(&*self.source.get()?),
            axis: self.axis,
        })
    }

    /// Where it is in this frame, at the last layout.
    pub(crate) fn sample(&self, resolver: &ProgressResolver, now: f64) -> Option<ProgressGeometry> {
        let geometry = self
            .follows(resolver)
            .and_then(|source| resolver.measure(&source));
        self.sample.set(Some((now, geometry)));
        geometry
    }

    /// Where it is in this frame.
    pub(crate) fn geometry(&self, cx: &mut JSContext) -> Option<ProgressGeometry> {
        let now = self.window.Document().current_animation_timeline_value();
        if let Some((time, geometry)) = self.sample.get() &&
            time == now
        {
            return geometry;
        }
        self.window
            .layout_reflow(cx, QueryMsg::ScrollingAreaOrOffsetQuery);
        let no_gc: &NoGC = cx.no_gc();
        self.sample(&ProgressResolver::new(&self.window, no_gc), now)
    }
}

impl ScrollTimelineMethods<crate::DomTypeHolder> for ScrollTimeline {
    /// <https://drafts.csswg.org/scroll-animations-1/#dom-scrolltimeline-scrolltimeline>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        options: &ScrollTimelineOptions,
    ) -> DomRoot<Self> {
        let source = match &options.source {
            Some(source) => source.as_ref().map(|source| source.as_rooted()),
            None => window.Document().GetScrollingElement(cx),
        };
        let timeline = Self::new(cx, window, proto, source.as_deref(), computed_axis(options.axis));
        timeline.geometry(cx);
        timeline
    }

    /// <https://drafts.csswg.org/scroll-animations-1/#dom-scrolltimeline-source>
    fn GetSource(&self, cx: &mut JSContext) -> Option<DomRoot<Element>> {
        let Some(view) = self.downcast::<ViewTimeline>() else {
            return self.source.get();
        };
        self.window
            .layout_reflow(cx, QueryMsg::ScrollingAreaOrOffsetQuery);
        let (subject, _) = view.subject_and_inset();
        if !subject.upcast::<Node>().is_being_rendered(None) {
            return None;
        }
        let source = ProgressResolver::new(&self.window, cx.no_gc())
            .nearest_scroller(&subject, ScrollContainerQueryFlags::empty());
        match source {
            ScrollSource::Viewport => self.window.Document().GetScrollingElement(cx),
            ScrollSource::Element(element) => Some(element),
        }
    }

    /// <https://drafts.csswg.org/scroll-animations-1/#dom-scrolltimeline-axis>
    fn Axis(&self) -> ScrollAxis {
        match self.axis {
            ComputedAxis::Block => ScrollAxis::Block,
            ComputedAxis::Inline => ScrollAxis::Inline,
            ComputedAxis::X => ScrollAxis::X,
            ComputedAxis::Y => ScrollAxis::Y,
        }
    }
}

pub(crate) fn computed_axis(axis: ScrollAxis) -> ComputedAxis {
    match axis {
        ScrollAxis::Block => ComputedAxis::Block,
        ScrollAxis::Inline => ComputedAxis::Inline,
        ScrollAxis::X => ComputedAxis::X,
        ScrollAxis::Y => ComputedAxis::Y,
    }
}
