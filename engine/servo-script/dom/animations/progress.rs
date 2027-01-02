/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: where timelines that follow scrolling are, and the ranges on them.
//!
//! Everything here looks at the last layout and never asks for a new one, because it runs in every
//! frame of a page that has such animations.
//!
//! <https://drafts.csswg.org/scroll-animations-1/>

use app_units::Au;
use js::context::NoGC;
use layout_api::{BoxAreaType, ScrollContainerQueryFlags, ScrollContainerResponse};
use rustc_hash::FxHashMap;
use script_bindings::inheritance::Castable;
use script_bindings::root::DomRoot;
use style::dom::OpaqueNode;
use style::servo::scripted_animation::PROGRESS_LENGTH;
use style::stylesheets::keyframes_rule::KeyframeSelector;
use style::values::computed::LengthPercentage;
use style::values::computed::animation::{
    AnimationRangeEnd, AnimationRangeStart, AnimationTimeline, ScrollAxis, TimelineName,
    ViewTimelineInset,
};
use style::values::computed::length::NonNegativeLengthPercentageOrAuto;
use style::values::generics::animation::AnimationRangeValue;
use style::values::generics::length::LengthPercentageOrAuto;
use style::values::specified::animation::{Scroller, TimelineRangeName};
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::document::Document;
use crate::dom::element::Element;
use crate::dom::iterators::{PrePostIteration, ShadowIncluding};
use crate::dom::node::{Node, from_untrusted_node_address};
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::window::Window;

/// What is scrolled.
#[derive(Clone, PartialEq)]
pub(crate) enum ScrollSource {
    Viewport,
    Element(DomRoot<Element>),
}

/// What a timeline follows.
#[derive(Clone, PartialEq)]
pub(crate) enum ProgressSource {
    /// How far something is scrolled.
    Scroll { source: ScrollSource, axis: ScrollAxis },
    /// The way of an element through the box that scrolls it.
    View { subject: DomRoot<Element>, axis: ScrollAxis, inset: ViewTimelineInset },
}

/// Where a timeline is, in CSS pixels along the axis of its box.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProgressGeometry {
    /// How far the box is scrolled.
    position: f64,
    /// How far it can be.
    length: f64,
    /// For the way of an element through the box.
    view: Option<ViewGeometry>,
}

#[derive(Clone, Copy, Debug)]
struct ViewGeometry {
    /// How far the box is scrolled when the first edge of the element comes in, when its last edge
    /// does, and when they leave.
    first_enters: f64,
    last_enters: f64,
    first_leaves: f64,
    last_leaves: f64,
}

impl ProgressGeometry {
    /// Where a range begins and ends. The whole timeline if it has no such range.
    fn range(&self, name: TimelineRangeName) -> (f64, f64) {
        let Some(view) = self.view else {
            return (0., self.length);
        };
        // An element that is longer than the box fills it instead of being inside.
        let inside = (
            view.last_enters.min(view.first_leaves),
            view.last_enters.max(view.first_leaves),
        );
        match name {
            TimelineRangeName::Normal | TimelineRangeName::None | TimelineRangeName::Cover => {
                (view.first_enters, view.last_leaves)
            },
            TimelineRangeName::Contain => inside,
            TimelineRangeName::Entry => (view.first_enters, inside.0),
            TimelineRangeName::Exit => (inside.1, view.last_leaves),
            TimelineRangeName::EntryCrossing => (view.first_enters, view.last_enters),
            TimelineRangeName::ExitCrossing => (view.first_leaves, view.last_leaves),
            TimelineRangeName::Scroll => (0., self.length),
        }
    }

    /// Where the whole timeline begins and ends.
    pub(crate) fn whole(&self) -> (f64, f64) {
        self.range(TimelineRangeName::Cover)
    }

    /// The place as a time of the timeline, in the seconds of the style threads.
    fn time_at(&self, place: f64) -> f64 {
        let (start, end) = self.whole();
        (place - start) / (end - start) * PROGRESS_LENGTH
    }

    /// Whether one cannot scroll any further.
    pub(crate) fn is_at_edge(&self) -> bool {
        self.position <= 0. || self.position >= self.length
    }

    /// The time of the timeline.
    pub(crate) fn time(&self) -> f64 {
        self.time_at(self.position)
    }

    fn time_of(&self, value: &AnimationRangeValue<LengthPercentage>) -> f64 {
        let (start, end) = self.range(value.name);
        let basis = Au::from_f64_px(end - start);
        // A plain percentage needs no rounding.
        let offset = match value.lp.to_percentage() {
            Some(percentage) => percentage.0 as f64 * (end - start),
            None => value.lp.to_used_value(basis).to_f64_px(),
        };
        self.time_at(start + offset)
    }

    /// The times between which an animation runs.
    pub(crate) fn times(
        &self,
        start: &AnimationRangeStart,
        end: &AnimationRangeEnd,
    ) -> (f64, f64) {
        (self.time_of(&start.0), self.time_of(&end.0))
    }

    /// Where a keyframe is in an animation that runs between two times.
    pub(crate) fn keyframe_offset(&self, keyframe: &KeyframeSelector, times: (f64, f64)) -> f64 {
        let (start, end) = self.range(keyframe.range_name);
        let time = self.time_at(start + (end - start) * keyframe.percentage.0 as f64);
        if times.1 > times.0 {
            (time - times.0) / (times.1 - times.0)
        } else {
            0.
        }
    }
}

/// Finds out what timelines follow and how far that is scrolled.
pub(crate) struct ProgressResolver<'a> {
    window: &'a Window,
    no_gc: &'a NoGC,
    /// The elements that name timelines or keep names to themselves, in the order of the tree, and
    /// the place at which each one ends. Only looked for if a name is not that of an ancestor.
    named: Option<Vec<(DomRoot<Element>, usize, usize)>>,
}

impl<'a> ProgressResolver<'a> {
    pub(crate) fn new(window: &'a Window, no_gc: &'a NoGC) -> Self {
        Self {
            window,
            no_gc,
            named: None,
        }
    }

    /// The box that scrolls an element, or the element itself if it is one and may be.
    pub(crate) fn nearest_scroller(
        &self,
        element: &Element,
        flags: ScrollContainerQueryFlags,
    ) -> ScrollSource {
        let address = element.upcast::<Node>().to_trusted_node_address();
        #[expect(unsafe_code)]
        match self.window.layout().query_scroll_container(Some(address), flags) {
            Some(ScrollContainerResponse::Element(address, ..)) => {
                let node = unsafe { from_untrusted_node_address(address) };
                match DomRoot::downcast(node) {
                    Some(element) => ScrollSource::Element(element),
                    None => ScrollSource::Viewport,
                }
            },
            // What is fixed is in the viewport.
            _ => ScrollSource::Viewport,
        }
    }

    /// An element that scripts or styles name as what is scrolled. The viewport for the element
    /// that stands for it.
    pub(crate) fn source_of(&self, element: &Element) -> ScrollSource {
        let document = self.window.Document();
        if stands_for_viewport(&document, element) {
            ScrollSource::Viewport
        } else {
            ScrollSource::Element(DomRoot::from_ref(element))
        }
    }

    /// What an animation of a stylesheet follows. `None` if there is nothing.
    pub(crate) fn resolve(
        &mut self,
        timeline: &AnimationTimeline,
        element: &Element,
        is_pseudo_element: bool,
    ) -> Option<ProgressSource> {
        match timeline {
            AnimationTimeline::Auto => None,
            AnimationTimeline::Scroll(scroll) => {
                let source = match scroll.scroller {
                    Scroller::Nearest if is_pseudo_element => {
                        self.nearest_scroller(element, ScrollContainerQueryFlags::Inclusive)
                    },
                    Scroller::Nearest => {
                        self.nearest_scroller(element, ScrollContainerQueryFlags::empty())
                    },
                    Scroller::Root => ScrollSource::Viewport,
                    Scroller::SelfElement if is_pseudo_element => return None,
                    Scroller::SelfElement => self.source_of(element),
                };
                Some(ProgressSource::Scroll {
                    source,
                    axis: scroll.axis,
                })
            },
            AnimationTimeline::View(view) => Some(ProgressSource::View {
                subject: DomRoot::from_ref(element),
                axis: view.axis,
                inset: view.inset.clone(),
            }),
            AnimationTimeline::Timeline(name) => self.resolve_name(name, element),
        }
    }

    /// <https://drafts.csswg.org/scroll-animations-1/#timeline-scoping>
    fn resolve_name(&mut self, name: &TimelineName, element: &Element) -> Option<ProgressSource> {
        if name.value.is_none() {
            return None;
        }
        let mut ancestors = element
            .upcast::<Node>()
            .inclusive_ancestors_in_flat_tree_unrooted(self.no_gc);
        let found = ancestors.find_map(|node| {
            let element = node.downcast::<Element>()?;
            if let Some((index, is_scroll)) = self.place_of_name(element, name) {
                return Some(Some((DomRoot::from_ref(element), index, is_scroll)));
            }
            is_scope_of(element, name).then(|| self.find_below(Some(element), name))
        });
        let (owner, index, is_scroll) = found.unwrap_or_else(|| self.find_below(None, name))?;
        let style = owner.style_without_reflow()?;
        let ui = style.get_ui();
        Some(if is_scroll {
            ProgressSource::Scroll {
                axis: ui.scroll_timeline_axis_mod(index),
                source: self.source_of(&owner),
            }
        } else {
            ProgressSource::View {
                axis: ui.view_timeline_axis_mod(index),
                inset: ui.view_timeline_inset_mod(index),
                subject: owner,
            }
        })
    }

    /// Where an element gives a timeline this name, and whether it is one for its own scrolling.
    fn place_of_name(&self, element: &Element, name: &TimelineName) -> Option<(usize, bool)> {
        let style = element.style_without_reflow()?;
        let ui = style.get_ui();
        if !ui.specifies_scroll_timelines() && !ui.specifies_view_timelines() {
            return None;
        }
        (0..ui.scroll_timeline_name_count())
            .rev()
            .find(|index| ui.scroll_timeline_name_at(*index).value == name.value)
            .map(|index| (index, true))
            .or_else(|| {
                (0..ui.view_timeline_name_count())
                    .rev()
                    .find(|index| ui.view_timeline_name_at(*index).value == name.value)
                    .map(|index| (index, false))
            })
    }

    /// The last element below another one, or in the page, that gives a timeline this name and does
    /// not have it, or an ancestor in between, keep the name to itself.
    fn find_below(
        &mut self,
        scope: Option<&Element>,
        name: &TimelineName,
    ) -> Option<(DomRoot<Element>, usize, bool)> {
        if self.named.is_none() {
            self.named = Some(self.find_named());
        }
        let named = self.named.as_ref()?;
        let (start, end) = match scope {
            None => (0, usize::MAX),
            Some(scope) => {
                let (_, start, end) = named.iter().find(|(element, ..)| **element == *scope)?;
                (start + 1, *end)
            },
        };
        let mut found = None;
        let mut next = start;
        for (element, place, its_end) in named {
            if *place < next || *place >= end {
                continue;
            }
            if is_scope_of(element, name) {
                next = *its_end;
            } else if let Some((index, is_scroll)) = self.place_of_name(element, name) {
                found = Some((element.clone(), index, is_scroll));
            }
        }
        found
    }

    fn find_named(&self) -> Vec<(DomRoot<Element>, usize, usize)> {
        let mut found: Vec<(DomRoot<Element>, usize, usize)> = Vec::new();
        let Some(root) = self.window.Document().GetDocumentElement() else {
            return found;
        };
        // Those that have not ended yet.
        let mut open = Vec::new();
        let mut place = 0;
        for item in root
            .upcast::<Node>()
            .following_flat_tree_nodes_unrooted(self.no_gc)
        {
            match item {
                PrePostIteration::Enter(node) => {
                    place += 1;
                    let Some(element) = node.downcast::<Element>() else {
                        continue;
                    };
                    let is_named = element.style_without_reflow().is_some_and(|style| {
                        let ui = style.get_ui();
                        ui.specifies_scroll_timelines() ||
                            ui.specifies_view_timelines() ||
                            !ui.timeline_scope.value.is_none()
                    });
                    if is_named {
                        open.push(found.len());
                        found.push((DomRoot::from_ref(element), place, usize::MAX));
                    }
                },
                PrePostIteration::Leave(node) => {
                    if let Some(last) = open.last() &&
                        *found[*last].0.upcast::<Node>() == **node
                    {
                        found[*last].2 = place + 1;
                        open.pop();
                    }
                },
            }
        }
        found
    }

    /// Where the timeline is. `None` if nothing can be scrolled.
    pub(crate) fn measure(&self, source: &ProgressSource) -> Option<ProgressGeometry> {
        let (scroller, axis) = match source {
            ProgressSource::Scroll { source, axis } => (source.clone(), *axis),
            ProgressSource::View { subject, axis, .. } => {
                let subject = outermost_box(subject);
                (
                    self.nearest_scroller(&subject, ScrollContainerQueryFlags::empty()),
                    *axis,
                )
            },
        };
        let layout = self.window.layout();
        let (area, size, offset, writing_mode, style) = match &scroller {
            ScrollSource::Viewport => {
                let Some(ScrollContainerResponse::Viewport(_, writing_mode)) =
                    layout.query_scroll_container(None, ScrollContainerQueryFlags::empty())
                else {
                    return None;
                };
                let root = self.window.Document().GetDocumentElement();
                (
                    layout.query_scrolling_area(None),
                    self.window.viewport_details().size.cast_unit(),
                    self.window.scroll_offset_without_reflow(),
                    writing_mode,
                    root.and_then(|root| root.style_without_reflow()),
                )
            },
            ScrollSource::Element(element) => {
                let node = element.upcast::<Node>();
                // One that does not scroll has no timeline.
                if self.nearest_scroller(element, ScrollContainerQueryFlags::Inclusive) != scroller
                {
                    return None;
                }
                let style = element.style_without_reflow()?;
                (
                    layout.query_scrolling_area(Some(node.to_trusted_node_address())),
                    layout
                        .query_client_rect(node.to_trusted_node_address())
                        .size
                        .to_f32(),
                    self.window.scroll_offset_of_element_without_reflow(element),
                    style.writing_mode,
                    Some(style),
                )
            },
        };
        let is_horizontal = match axis {
            ScrollAxis::X => true,
            ScrollAxis::Y => false,
            ScrollAxis::Block => writing_mode.is_vertical(),
            ScrollAxis::Inline => !writing_mode.is_vertical(),
        };
        let area = area.to_f64();
        let (first, last, box_size, offset) = if is_horizontal {
            (area.min_x(), area.max_x(), size.width as f64, offset.x as f64)
        } else {
            (area.min_y(), area.max_y(), size.height as f64, offset.y as f64)
        };
        // It begins at the right, or at the bottom.
        let is_flipped = first < 0.;
        let length = if is_flipped { -first } else { last - box_size }.max(0.);
        // An element has its place in the box also if there is nothing to scroll.
        let is_view = matches!(source, ProgressSource::View { .. });
        if box_size <= 0. || length == 0. && !is_view {
            return None;
        }
        let mut position = if is_flipped { -offset } else { offset }.max(0.);
        // The sizes are whole numbers, the position is not.
        if (length - position).abs() < 1. {
            position = length;
        }

        let view = match source {
            ProgressSource::Scroll { .. } => None,
            ProgressSource::View { subject, inset, .. } => {
                let place = |element: &Element, area| {
                    layout
                        .query_box_area_at_rest(
                            element.upcast::<Node>().to_trusted_node_address(),
                            area,
                        )
                        .map(|rect| {
                            if is_horizontal {
                                (rect.min_x().to_f64_px(), rect.max_x().to_f64_px())
                            } else {
                                (rect.min_y().to_f64_px(), rect.max_y().to_f64_px())
                            }
                        })
                };
                let in_page = match &scroller {
                    ScrollSource::Viewport => (0., box_size),
                    ScrollSource::Element(element) => place(element, BoxAreaType::Padding)?,
                };
                let subject = place(&outermost_box(subject), BoxAreaType::Border)?;
                let (start, end) = if is_flipped {
                    (in_page.1 - subject.1, in_page.1 - subject.0)
                } else {
                    (subject.0 - in_page.0, subject.1 - in_page.0)
                };

                let basis = Au::from_f64_px(box_size);
                let padding = |is_start: bool| {
                    let Some(style) = &style else {
                        return 0.;
                    };
                    let padding = style.get_padding();
                    let value = match (is_horizontal, is_start != is_flipped) {
                        (true, true) => &padding.scroll_padding_left,
                        (true, false) => &padding.scroll_padding_right,
                        (false, true) => &padding.scroll_padding_top,
                        (false, false) => &padding.scroll_padding_bottom,
                    };
                    match value {
                        NonNegativeLengthPercentageOrAuto::Auto => 0.,
                        NonNegativeLengthPercentageOrAuto::LengthPercentage(value) => {
                            value.0.to_used_value(basis).to_f64_px()
                        },
                    }
                };
                let inset_of = |value: &LengthPercentageOrAuto<LengthPercentage>, is_start| {
                    match value {
                        LengthPercentageOrAuto::Auto => padding(is_start),
                        LengthPercentageOrAuto::LengthPercentage(value) => {
                            value.to_used_value(basis).to_f64_px()
                        },
                    }
                };
                let start_inset = inset_of(&inset.start, true);
                let end_edge = box_size - inset_of(&inset.end, false);
                let view = ViewGeometry {
                    first_enters: start - end_edge,
                    last_enters: end - end_edge,
                    first_leaves: start - start_inset,
                    last_leaves: end - start_inset,
                };
                if view.last_leaves <= view.first_enters {
                    return None;
                }
                Some(view)
            },
        };
        Some(ProgressGeometry {
            position,
            length,
            view,
        })
    }
}

/// Whether an element keeps a name of timelines to itself and what is in it.
fn is_scope_of(element: &Element, name: &TimelineName) -> bool {
    element.style_without_reflow().is_some_and(|style| {
        let scope = &style.get_ui().timeline_scope.value;
        !scope.is_none() && scope.contains(name.value.name())
    })
}

/// Whether an element is the one that scripts use to scroll the page.
fn stands_for_viewport(document: &Document, element: &Element) -> bool {
    if document
        .GetDocumentElement()
        .is_some_and(|root| *root == *element)
    {
        return true;
    }
    // In quirks mode it is the body, unless that scrolls itself.
    document.quirks_mode() == style::context::QuirksMode::Quirks &&
        document
            .GetBody()
            .is_some_and(|body| *body.upcast::<Element>() == *element) &&
        element
            .style_without_reflow()
            .is_none_or(|style| !style.get_box().overflow_y.is_scrollable())
}

/// Elements inside of an inline `<svg>` have no boxes. Its own counts for them.
fn outermost_box(element: &Element) -> DomRoot<Element> {
    if !element.is::<SVGElement>() {
        return DomRoot::from_ref(element);
    }
    element
        .upcast::<Node>()
        .inclusive_ancestors(ShadowIncluding::No)
        .take_while(|node| node.is::<SVGElement>())
        .last()
        .and_then(DomRoot::downcast)
        .unwrap_or_else(|| DomRoot::from_ref(element))
}
