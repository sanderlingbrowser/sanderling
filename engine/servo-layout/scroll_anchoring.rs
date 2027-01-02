/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what is shown stays in its place when something above it changes its size.
//!
//! Servo leaves the scroll offset as it is then. A conversation that gets older messages at its top
//! once one scrolls near to it then still shows its top, so the page adds messages until there are
//! no more, and what one was reading is gone.
//!
//! Before a layout, this picks a box near the top of each thing that is scrolled. After it, the
//! offset changes by as much as that box has moved.
//! <https://drafts.csswg.org/css-scroll-anchoring/>

use std::sync::Weak;

use app_units::Au;
use servo_arc::Arc as ServoArc;
use style::Zero;
use style::properties::ComputedValues;
use style::values::computed::OverflowAnchor;
use style::values::specified::box_::{PositionProperty, ScrollSnapStrictness};
use webrender_api::ExternalScrollId;

use crate::fragment_tree::{BoxFragment, Fragment, FragmentTree, Tag};
use crate::style_ext::ComputedValuesExt;

/// So many boxes are kept in mind, as a page often takes the first one away when it adds something,
/// such as a sign that it is loading.
const MOST_PLACES: usize = 8;

/// A smaller movement is an error of rounding.
const LEAST_ADJUSTMENT: f32 = 0.05;

/// An element that scrolls, in the current layout.
pub(crate) type Scroller = (ExternalScrollId, Weak<BoxFragment>);

#[derive(Clone)]
struct Step {
    tag: Tag,
    style: ServoArc<ComputedValues>,
}

struct Place {
    /// The boxes from the one that scrolls to this one, which is the last.
    path: Vec<Step>,
    /// Where it is, from the top of what scrolls.
    top: Au,
}

struct Anchor {
    scroller: ExternalScrollId,
    scroller_style: Option<ServoArc<ComputedValues>>,
    /// The first of these that is still there counts.
    places: Vec<Place>,
}

/// The anchors for the next layout.
#[derive(Default)]
pub(crate) struct ScrollAnchors {
    anchors: Vec<Anchor>,
    /// The layout and the offsets that these are for.
    picked_for: (u64, Vec<(ExternalScrollId, f32)>),
}

impl ScrollAnchors {
    /// Picks an anchor for everything that is scrolled. `offsets` has those along y that are not
    /// zero. Call this before anything changes in the fragments of the last layout.
    pub(crate) fn pick(
        &mut self,
        fragment_tree: &FragmentTree,
        generation: u64,
        viewport: ExternalScrollId,
        scrollers: &[Scroller],
        offsets: Vec<(ExternalScrollId, f32)>,
    ) {
        let picked_for = (generation, offsets);
        if self.picked_for == picked_for {
            return;
        }
        self.anchors.clear();
        for (id, offset) in &picked_for.1 {
            let offset = Au::from_f32_px(*offset);
            let mut places = Places::new(offset);
            let scroller_style = if *id == viewport {
                places.end = offset + fragment_tree.initial_containing_block.size.height;
                places.find(&fragment_tree.root_fragments, Au::zero());
                None
            } else {
                let Some(scroller) = scrollers
                    .iter()
                    .find(|(scroller, _)| scroller == id)
                    .and_then(|(_, fragment)| fragment.upgrade())
                else {
                    continue;
                };
                let style = scroller.style().clone();
                if !may_have_anchor(&style) {
                    continue;
                }
                places.end = offset + scroller.padding_rect().size.height;
                places.find(&scroller.children, start_of_content(&scroller));
                Some(style)
            };
            self.anchors.push(Anchor {
                scroller: *id,
                scroller_style,
                places: places.found,
            });
        }
        self.picked_for = picked_for;
    }

    /// Call this once the offsets have been adjusted.
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    /// How far the anchor of an element has moved with the new layout, which `scroller` is from.
    pub(crate) fn movement_in(&self, id: ExternalScrollId, scroller: &BoxFragment) -> f32 {
        let Some(anchor) = self.anchors.iter().find(|anchor| anchor.scroller == id) else {
            return 0.;
        };
        let is_as_before = anchor
            .scroller_style
            .as_ref()
            .is_some_and(|style| has_same_place(style, &scroller.style()));
        if !is_as_before {
            return 0.;
        }
        anchor.movement(&scroller.children, start_of_content(scroller))
    }

    /// The same for the viewport.
    pub(crate) fn movement_in_viewport(
        &self,
        id: ExternalScrollId,
        fragment_tree: &FragmentTree,
    ) -> f32 {
        self.anchors
            .iter()
            .find(|anchor| anchor.scroller == id)
            .map_or(0., |anchor| {
                anchor.movement(&fragment_tree.root_fragments, Au::zero())
            })
    }

    /// How far everything that is scrolled has to be scrolled on.
    pub(crate) fn adjustments(
        &self,
        fragment_tree: &FragmentTree,
        viewport: ExternalScrollId,
        scrollers: &[Scroller],
    ) -> Vec<(ExternalScrollId, f32)> {
        self.anchors
            .iter()
            .filter_map(|anchor| {
                let id = anchor.scroller;
                let movement = if id == viewport {
                    self.movement_in_viewport(id, fragment_tree)
                } else {
                    let (_, scroller) = scrollers.iter().find(|(scroller, _)| *scroller == id)?;
                    self.movement_in(id, &*scroller.upgrade()?)
                };
                (movement != 0.).then_some((id, movement))
            })
            .collect()
    }
}

impl Anchor {
    fn movement(&self, children: &[Fragment], start: Au) -> f32 {
        let movement = self
            .places
            .iter()
            .find_map(|place| {
                Some(match find_again(children, start, &place.path)? {
                    Found::At(top) => (top - place.top).to_f32_px(),
                    Found::MovedByPage => 0.,
                })
            })
            .unwrap_or_default();
        if movement.abs() < LEAST_ADJUSTMENT {
            return 0.;
        }
        movement
    }
}

/// From the top of what an element scrolls to where its children count from.
fn start_of_content(scroller: &BoxFragment) -> Au {
    scroller.base.rect().origin.y - scroller.padding_rect().origin.y
}

/// Whether the page lets this box, or something in it, be an anchor. Snapping decides by itself
/// where something comes to rest.
fn may_have_anchor(style: &ComputedValues) -> bool {
    let style_box = style.get_box();
    style_box.overflow_anchor != OverflowAnchor::None &&
        style_box.scroll_snap_type.strictness == ScrollSnapStrictness::None
}

/// Whether nothing has changed in the styles that say where a box is and how large. If a page moves
/// things by itself, adjusting the offset would work against it.
/// <https://drafts.csswg.org/css-scroll-anchoring/#suppression-triggers>
fn has_same_place(before: &ServoArc<ComputedValues>, now: &ServoArc<ComputedValues>) -> bool {
    if ServoArc::ptr_eq(before, now) {
        return true;
    }
    let (box_before, box_now) = (before.get_box(), now.get_box());
    before.get_margin() == now.get_margin() &&
        before.get_padding() == now.get_padding() &&
        before.get_position() == now.get_position() &&
        box_before.position == box_now.position &&
        box_before.transform == box_now.transform
}

/// Finds the first boxes that are shown.
struct Places {
    /// The part that is shown, from the top of what scrolls.
    start: Au,
    end: Au,
    path: Vec<Step>,
    found: Vec<Place>,
}

impl Places {
    fn new(start: Au) -> Self {
        Self {
            start,
            end: start,
            path: Vec::new(),
            found: Vec::new(),
        }
    }

    fn are_shown(&self, top: Au, bottom: Au) -> bool {
        top < bottom && bottom > self.start && top < self.end
    }

    /// `start` is where the children count from.
    fn find(&mut self, children: &[Fragment], start: Au) {
        let found_before = self.found.len();
        for child in children {
            if self.found.len() >= MOST_PLACES {
                return;
            }
            if let Fragment::Positioning(fragment) = child {
                if !fragment.is_line_box() {
                    self.find(&fragment.children, start + fragment.base.rect().origin.y);
                }
                continue;
            }
            let Some(fragment) = child.retrieve_box_fragment() else {
                continue;
            };
            let overflow = fragment.scrollable_overflow_for_parent();
            if !self.are_shown(start + overflow.min_y(), start + overflow.max_y()) {
                // The rest of a long list needs no look.
                if self.found.len() > found_before {
                    return;
                }
                continue;
            }
            self.look_at(&fragment, start);
        }
    }

    fn look_at(&mut self, fragment: &BoxFragment, start: Au) {
        let style = fragment.style().clone();
        let flags = fragment.base.flags;
        // What is sticky counts while its own place in the page shows. Chromium leaves it out always.
        // A bar at the top that gets lower once one scrolls then takes the page back to its start,
        // where it gets higher again, and so on with each turn of the wheel.
        if !may_have_anchor(&style) ||
            matches!(
                style.get_box().position,
                PositionProperty::Absolute | PositionProperty::Fixed
            ) ||
            style.has_effective_transform(flags)
        {
            return;
        }

        let found_before = self.found.len();
        let border_box = fragment.border_rect();
        let (top, bottom) = (start + border_box.min_y(), start + border_box.max_y());
        let is_whole = top >= self.start && bottom <= self.end;
        let may_look_inside = !style.establishes_scroll_container(flags);
        let start_inside = start + fragment.base.rect().origin.y;
        let Some(tag) = fragment.base.tag else {
            if may_look_inside {
                self.find(&fragment.children, start_inside);
            }
            return;
        };
        self.path.push(Step { tag, style });
        if !is_whole && may_look_inside {
            self.find(&fragment.children, start_inside);
        }
        if self.found.len() == found_before && self.are_shown(top, bottom) {
            self.found.push(Place {
                path: self.path.clone(),
                top,
            });
        }
        self.path.pop();
    }
}

enum Found {
    /// The top of the box.
    At(Au),
    MovedByPage,
}

/// Finds the last box of a path in another layout.
fn find_again(children: &[Fragment], start: Au, path: &[Step]) -> Option<Found> {
    let (step, rest) = path.split_first()?;
    for child in children {
        let found = if let Fragment::Positioning(fragment) = child {
            if fragment.is_line_box() {
                continue;
            }
            find_again(
                &fragment.children,
                start + fragment.base.rect().origin.y,
                path,
            )
        } else {
            let Some(fragment) = child.retrieve_box_fragment() else {
                continue;
            };
            let start_inside = start + fragment.base.rect().origin.y;
            match fragment.base.tag {
                None => find_again(&fragment.children, start_inside, path),
                Some(tag) if tag == step.tag => {
                    if !has_same_place(&step.style, &fragment.style()) {
                        return Some(Found::MovedByPage);
                    }
                    return match rest {
                        [] => Some(Found::At(start + fragment.border_rect().min_y())),
                        _ => find_again(&fragment.children, start_inside, rest),
                    };
                },
                Some(_) => None,
            }
        };
        if found.is_some() {
            return found;
        }
    }
    None
}
