/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: elements that fade without a new display list for each step.
//!
//! Many pages have something that pulses for as long as they are open: placeholders for what is
//! still to come, or a dot next to "live". Servo builds the display list of the whole page again
//! for every step, which can keep a processor core busy. Here an element gets a name in the
//! display list once its opacity has changed. After that, new values go to the painter alone.
//!
//! Other changes of the look need a new display list, but not at once if they are far away from
//! what can be seen: a banner further down whose background drifts, for example. The next display
//! list has them, and there is one as soon as something is scrolled.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use embedder_traits::opacities;
use euclid::Rect;
use layout_api::LayoutDamage;
use paint_api::display_list::ScrollTree;
use rustc_hash::FxHashSet;
use servo_base::id::PipelineId;
use script::layout_dom::ServoLayoutNode;
use servo_geometry::au_rect_to_f32_rect;
use smallvec::SmallVec;
use style::computed_values::mix_blend_mode::T as ComputedMixBlendMode;
use style::data::ElementStyles;
use style::dom::OpaqueNode;
use style::properties::{ComputedValues, equal_except_opacity, equal_except_opacity_and_transform};
use style::selector_parser::PseudoElement;
use style::values::computed::basic_shape::ClipPath as ComputedClipPath;
use style::values::generics::transform::GenericScale;
use webrender_api::units::LayoutSize;

use crate::display_list::StackingContextTree;
use crate::dom::NodeExt;
use crate::fragment_tree::{BoxFragment, CumulativeContentRectCalculation, FragmentFlags};
use crate::query::transform_au_rectangle;
use crate::style_ext::ComputedValuesExt;

/// More elements than this seldom fade at the same time, so most of them are done.
const MOST_NAMES: usize = 4096;

/// If more fragments than this look different, it is not worth asking where each of them is.
const MOST_REPAINTED: usize = 256;

/// The name of an element, or of its `::before` and the like, in display lists.
pub(crate) fn key(node: OpaqueNode, pseudo_element: Option<&PseudoElement>) -> Option<u64> {
    let index = match pseudo_element {
        Some(pseudo_element) if pseudo_element.is_eager() => pseudo_element.eager_index() + 1,
        Some(_) => return None,
        None => 0,
    };
    // Nodes lie at multiples of eight, and there are five such pseudo-elements.
    Some(node.0 as u64 | index as u64)
}

/// The names that the next display list gives.
#[derive(Default)]
pub(crate) struct Names(FxHashSet<u64>);

impl Names {
    pub(crate) fn contains(&self, key: u64) -> bool {
        self.0.contains(&key)
    }
}

/// A box in the current display list whose opacity has a name.
pub(crate) struct FadingFragment {
    pub key: u64,
    pub fragment: Arc<BoxFragment>,
    pub has_positioned_descendants: bool,
}

impl FadingFragment {
    pub(crate) fn opacity(&self) -> f32 {
        self.fragment.style().get_effects().opacity
    }

    fn may_be_visible(&self, scroll_tree: &ScrollTree, viewport_size: LayoutSize) -> bool {
        // These can be anywhere.
        self.has_positioned_descendants || may_be_visible(&self.fragment, scroll_tree, viewport_size)
    }
}

/// Whether a fragment can be seen, or could be after scrolling a little. `scroll_tree` belongs to
/// the current display list.
fn may_be_visible(
    fragment: &Arc<BoxFragment>,
    scroll_tree: &ScrollTree,
    viewport_size: LayoutSize,
) -> bool {
    let Some(node) = fragment.spatial_tree_node() else {
        return true;
    };
    let area = fragment.offset_by_cumulative_content_offset(
        &fragment.with_style().scrollable_overflow_for_parent(),
        CumulativeContentRectCalculation::AlreadyDoneWithStackingContextTree,
    );
    let transform = scroll_tree.cumulative_node_to_root_transform(node);
    let Some(area) = transform_au_rectangle(area.to_untyped().cast_unit(), transform) else {
        return true;
    };
    // Shadows and the like reach further than the box.
    let near = Rect::from_size(viewport_size).inflate(viewport_size.width, viewport_size.height);
    near.intersects(&au_rect_to_f32_rect(area).cast_unit())
}

/// Whether something in this style counts for all that is inside of an element, which can be
/// positioned anywhere. There is nothing like that inside of `::before` and the others.
fn has_effect_on_contents(style: &ComputedValues) -> bool {
    let effects = style.get_effects();
    effects.opacity != 1. ||
        !effects.filter.0.is_empty() ||
        !effects.backdrop_filter.0.is_empty() ||
        effects.mix_blend_mode != ComputedMixBlendMode::Normal ||
        style.get_svg().clip_path != ComputedClipPath::None ||
        style.has_mask()
}

struct Fade {
    node: OpaqueNode,
    /// Whether the element also moves, see [`crate::moves`].
    is_moving: bool,
    values: SmallVec<[(u64, f32); 1]>,
    /// The new opacities that nobody can see if the element is flat, see [`is_flat`].
    flat: SmallVec<[u64; 1]>,
}

/// Whether the transform of an element leaves nothing of it to see, as `scale(0)` does. Some
/// elements do not take part in transforms, which this does not know.
fn is_flat(style: &ComputedValues) -> bool {
    if let GenericScale::Scale(x, y, z) = style.get_scale() &&
        (*x == 0. || *y == 0. || *z == 0.)
    {
        return true;
    }
    let transform = &style.get_box().transform;
    !transform.0.is_empty() &&
        transform
            .to_transform_3d_matrix(None)
            .is_ok_and(|(matrix, _)| !matrix.is_invertible())
}

/// What fades in one layout.
#[derive(Default)]
pub(crate) struct Fades {
    found: Mutex<Vec<Fade>>,
    /// Elements that the painter knows how to change.
    done: OnceLock<FxHashSet<OpaqueNode>>,
    /// Elements of which nothing has changed but their transform, apart from what the painter knows
    /// how to change.
    moving: OnceLock<FxHashSet<OpaqueNode>>,
    /// Whether anything else has changed.
    has_other_changes: AtomicBool,
    /// Elements that look different, but are where they were.
    repainted: Mutex<Vec<Arc<BoxFragment>>>,
    /// Whether anything has changed for which it is not known where it is.
    is_anywhere: AtomicBool,
}

impl Fades {
    /// Call this for an element that only has to be painted again, or that may only have moved.
    pub(crate) fn add_if_fading(
        &self,
        node: OpaqueNode,
        old: &ElementStyles,
        new: &ElementStyles,
        is_moving: bool,
    ) {
        let mut values = SmallVec::new();
        let mut flat = SmallVec::new();
        let mut add = |old: Option<&ComputedValues>,
                       new: Option<&ComputedValues>,
                       pseudo: Option<PseudoElement>| {
            let (old, new) = match (old, new) {
                (None, None) => return true,
                (Some(old), Some(new)) => (old, new),
                _ => return false,
            };
            if std::ptr::eq(old, new) {
                return true;
            }
            let is_equal = if is_moving {
                equal_except_opacity_and_transform(old, new)
            } else {
                equal_except_opacity(old, new)
            };
            if !is_equal {
                return false;
            }
            let opacity = new.get_effects().opacity;
            let old_opacity = old.get_effects().opacity;
            if old_opacity == opacity {
                return true;
            }
            let Some(key) = key(node, pseudo.as_ref()) else {
                return false;
            };
            // What is not see-through at all has no name in the display list, whether it is flat
            // or not.
            if old_opacity != 1. && is_flat(new) {
                flat.push(key);
            }
            values.push((key, opacity));
            true
        };
        let only_fades = add(old.primary.as_deref(), new.primary.as_deref(), None) &&
            old.pseudos
                .as_array()
                .iter()
                .zip(new.pseudos.as_array())
                .enumerate()
                .all(|(index, (old, new))| {
                    let pseudo = PseudoElement::from_eager_index(index);
                    add(old.as_deref(), new.as_deref(), Some(pseudo))
                });
        if only_fades && (is_moving || !values.is_empty()) {
            self.found
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Fade {
                    node,
                    is_moving,
                    values,
                    flat,
                });
        }
    }

    /// Passes on the opacity of all elements that have a name, and gives names to the others. Call
    /// this after all styles are computed. Returns whether a change can be seen.
    pub(crate) fn pass_on(
        &self,
        page: PipelineId,
        names: &mut Names,
        fragments: &[FadingFragment],
        tree: Option<&StackingContextTree>,
    ) -> bool {
        let found = std::mem::take(&mut *self.found.lock().unwrap_or_else(PoisonError::into_inner));
        if names.0.len() > MOST_NAMES {
            names.0.clear();
        }
        let mut done = FxHashSet::default();
        let mut moving = FxHashSet::default();
        for mut fade in found {
            // If the display list should have a name for a flat element and does not, then the
            // element is not in it. Before it can be seen again, there is a new display list.
            fade.values.retain(|(key, _)| {
                !fade.flat.contains(key) || !names.contains(*key) || opacities::is_named(page, *key)
            });
            if fade.values.is_empty() || opacities::update(page, &fade.values) {
                if fade.is_moving {
                    moving.insert(fade.node);
                } else {
                    done.insert(fade.node);
                }
            } else {
                names.0.extend(fade.values.iter().map(|(key, _)| *key));
            }
        }
        let _ = self.moving.set(moving);
        let is_any_visible = tree.is_none_or(|tree| {
            let viewport_size = tree.paint_info.viewport_details.layout_size();
            fragments.iter().any(|fragment| {
                fragment
                    .fragment
                    .base
                    .tag
                    .is_some_and(|tag| done.contains(&tag.node)) &&
                    fragment.may_be_visible(&tree.paint_info.scroll_tree, viewport_size)
            })
        });
        let is_any_visible = is_any_visible && !done.is_empty();
        let _ = self.done.set(done);
        is_any_visible
    }

    pub(crate) fn is_done(&self, node: OpaqueNode) -> bool {
        self.done.get().is_some_and(|done| done.contains(&node))
    }

    /// Call this for each element that has damage and is not done.
    pub(crate) fn note_damage(&self, node: OpaqueNode) {
        if !self
            .moving
            .get()
            .is_some_and(|moving| moving.contains(&node))
        {
            self.has_other_changes.store(true, Ordering::Relaxed);
        }
    }

    /// Call this for each element that has damage and is not done, or that is not displayed.
    pub(crate) fn note_place(
        &self,
        node: ServoLayoutNode<'_>,
        new_styles: &ElementStyles,
        damage: LayoutDamage,
    ) {
        if self.is_anywhere.load(Ordering::Relaxed) {
            return;
        }
        let has_new_effect =
            (new_styles.primary.as_ref()).is_some_and(|style| has_effect_on_contents(style));
        if damage == LayoutDamage::Repaint && !has_new_effect {
            let mut repainted = self
                .repainted
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let before = repainted.len();
            let pseudos = [
                None,
                Some(PseudoElement::Before),
                Some(PseudoElement::After),
                Some(PseudoElement::Marker),
                Some(PseudoElement::Backdrop),
                Some(PseudoElement::DetailsContent),
            ];
            let fragments = pseudos.into_iter().flat_map(|pseudo| {
                let fragments = node.fragments_for_pseudo(pseudo);
                fragments
                    .into_iter()
                    .map(move |fragment| (pseudo.is_none(), fragment))
            });
            let mut are_boxes = true;
            for (is_element, fragment) in fragments {
                // The background of these can cover the whole page. The style can be the old one.
                let can_change_others = |fragment: &BoxFragment| {
                    fragment.base.flags.intersects(
                        FragmentFlags::IS_ROOT_ELEMENT |
                            FragmentFlags::IS_BODY_ELEMENT_OF_HTML_ELEMENT_ROOT,
                    ) || is_element && has_effect_on_contents(&fragment.style())
                };
                match fragment.retrieve_box_fragment() {
                    Some(fragment) if !can_change_others(&fragment) => {
                        repainted.push(fragment.clone())
                    },
                    _ => are_boxes = false,
                }
            }
            if are_boxes && (before + 1..=MOST_REPAINTED).contains(&repainted.len()) {
                return;
            }
        }
        self.is_anywhere.store(true, Ordering::Relaxed);
    }

    /// Whether all changes are far away from what can be seen, so that the display list can wait.
    /// Only meaningful once the damage of all elements is known. `tree` belongs to the current
    /// display list.
    pub(crate) fn are_out_of_sight(&self, tree: &StackingContextTree) -> bool {
        let viewport_size = tree.paint_info.viewport_details.layout_size();
        !self.is_anywhere.load(Ordering::Relaxed) &&
            self.repainted
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .all(|fragment| {
                    !may_be_visible(fragment, &tree.paint_info.scroll_tree, viewport_size)
                })
    }

    /// Whether elements have moved and nothing else needs a new display list. Only meaningful once
    /// the damage of all elements is known.
    pub(crate) fn only_moves(&self) -> bool {
        !self.has_other_changes.load(Ordering::Relaxed) &&
            self.moving.get().is_some_and(|moving| !moving.is_empty())
    }
}
