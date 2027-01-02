/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what the mouse does with scroll bars. Pages hear nothing of it. How the bars look and
//! where they are comes with the display list, see `paint_api::scroll_bars`.

use std::time::{Duration, Instant};

use embedder_traits::{InputEvent, MouseButton, MouseButtonAction, PaintHitTestResult};
use paint_api::display_list::{ScrollTree, ScrollType};
use paint_api::scroll_bars::{BarState, ScrollBar, color_key, thumb_key};
use servo_base::id::PipelineId;
use webrender_api::units::{DevicePoint, DeviceVector2D, LayoutPoint, LayoutTransform};
use webrender_api::{ColorF, ExternalScrollId, PropertyValue};

use crate::glide::Target;
use crate::webview_renderer::{ScrollResult, WebViewRenderer};

/// How long the mouse is held beside a thumb until it scrolls on.
const FIRST_REPEAT: Duration = Duration::from_millis(400);
const NEXT_REPEAT: Duration = Duration::from_millis(80);

/// Names a bar, also in the next display list, where it can have another number.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BarId {
    scrolls: ExternalScrollId,
    is_vertical: bool,
}

#[derive(Clone)]
enum Press {
    /// On the thumb, this far from its start.
    Thumb { grip: f32 },
    /// Beside the thumb. It scrolls towards the mouse until the thumb is there.
    Track { is_forward: bool, next: Instant },
    /// With a button that does nothing here.
    Nothing,
}

#[derive(Default)]
pub(crate) struct BarMouse {
    hovered: Option<BarId>,
    /// The bar, the button, what it does, and what was hit when it went down.
    press: Option<(BarId, MouseButton, Press, PaintHitTestResult)>,
    /// Where the button went down.
    press_point: DevicePoint,
    /// Whether nothing was scrolled yet since then.
    is_first_step: bool,
    /// Where a dragged thumb is to go with the next frame.
    dragged_to: Option<DevicePoint>,
    /// How many buttons are held that a page knows of. It hears of the mouse until they are up.
    pub held_by_page: u32,
    /// Whether the bars look different from what the last frame shows.
    pub needs_frame: bool,
}

fn bars_of(id: BarId, renderer: &WebViewRenderer) -> Option<(&ScrollBar, &ScrollTree)> {
    let details = renderer.pipelines.get(&PipelineId::from(id.scrolls.1))?;
    let tree = &details.scroll_tree;
    let bar = details.scroll_bars.iter().find(|bar| {
        bar.is_vertical == id.is_vertical &&
            tree.nodes
                .get(bar.scroll_node.index)
                .and_then(|node| node.external_id()) ==
                Some(id.scrolls)
    })?;
    Some((bar, tree))
}

impl WebViewRenderer {
    /// The bar that the mouse finds at a point.
    fn bar_at(&self, hit: &PaintHitTestResult) -> Option<BarId> {
        let number = usize::from(hit.scroll_bar.checked_sub(1)?);
        let details = self.pipelines.get(&hit.pipeline_id)?;
        let bar = details.scroll_bars.get(number)?;
        let node = details.scroll_tree.nodes.get(bar.scroll_node.index)?;
        Some(BarId {
            scrolls: node.external_id()?,
            is_vertical: bar.is_vertical,
        })
    }

    /// Where along its bar a point is.
    fn place_on_bar(&self, id: BarId, hit: &PaintHitTestResult) -> Option<f32> {
        let (bar, tree) = bars_of(id, self)?;
        let point: LayoutPoint = hit.point_in_viewport.cast_unit();
        Some(bar.place_of(tree, point)? - bar.track_start)
    }

    fn set_hovered_bar(&mut self, bar: Option<BarId>) {
        let mouse = &mut self.bar_mouse;
        if mouse.hovered != bar {
            mouse.hovered = bar;
            mouse.needs_frame = true;
            self.webview.set_mouse_on_scroll_bar(bar.is_some());
        }
    }

    /// The mouse has left the page, or its buttons do not matter any more.
    pub(crate) fn mouse_left(&mut self) {
        self.bar_mouse.needs_frame |= self.bar_mouse.press.take().is_some();
        self.bar_mouse.dragged_to = None;
        self.bar_mouse.held_by_page = 0;
        self.pressed_page = None;
        self.set_hovered_bar(None);
    }

    /// Whether a scroll bar takes an event, so that the page must not get it.
    pub(crate) fn takes_for_scroll_bar(
        &mut self,
        event: &InputEvent,
        point: DevicePoint,
        hit: impl FnOnce(&Self) -> Option<PaintHitTestResult>,
    ) -> bool {
        match event {
            InputEvent::MouseMove(event) if !event.is_compatibility_event_for_touch => {
                if self.bar_mouse.press.is_some() {
                    self.bar_mouse.dragged_to = Some(point);
                    return true;
                }
                if self.bar_mouse.held_by_page > 0 {
                    return false;
                }
                let bar = hit(self).and_then(|hit| self.bar_at(&hit));
                self.set_hovered_bar(bar);
                bar.is_some()
            },
            InputEvent::MouseButton(event) if !event.is_compatibility_event_for_touch => {
                match event.action {
                    MouseButtonAction::Down => {
                        if self.bar_mouse.press.is_some() {
                            return true;
                        }
                        if self.bar_mouse.held_by_page == 0 &&
                            let Some(hit) = hit(self) &&
                            let Some(bar) = self.bar_at(&hit)
                        {
                            self.press_on_bar(bar, event.button, hit, point);
                            return true;
                        }
                        self.bar_mouse.held_by_page += 1;
                        false
                    },
                    MouseButtonAction::Up => {
                        let mouse = &mut self.bar_mouse;
                        let Some((_, button, ..)) = &mouse.press else {
                            mouse.held_by_page = mouse.held_by_page.saturating_sub(1);
                            return false;
                        };
                        if *button == event.button {
                            mouse.press = None;
                            mouse.needs_frame = true;
                            let bar = hit(self).and_then(|hit| self.bar_at(&hit));
                            self.set_hovered_bar(bar);
                        }
                        true
                    },
                }
            },
            _ => false,
        }
    }

    fn press_on_bar(
        &mut self,
        id: BarId,
        button: MouseButton,
        hit: PaintHitTestResult,
        point: DevicePoint,
    ) {
        self.set_hovered_bar(Some(id));
        self.glide.stop();
        let press = self
            .place_on_bar(id, &hit)
            .zip(bars_of(id, self))
            .filter(|_| button == MouseButton::Primary)
            .map_or(Press::Nothing, |(place, (bar, tree))| {
                let thumb = bar.thumb_place(tree);
                if (thumb..=thumb + bar.thumb_length).contains(&place) {
                    Press::Thumb {
                        grip: place - thumb,
                    }
                } else {
                    Press::Track {
                        is_forward: place > thumb,
                        next: Instant::now(),
                    }
                }
            });
        self.bar_mouse.press = Some((id, button, press, hit));
        self.bar_mouse.press_point = point;
        self.bar_mouse.is_first_step = true;
        self.bar_mouse.dragged_to = None;
        self.bar_mouse.needs_frame = true;
    }

    /// Scrolls for a thumb that is dragged, or for a mouse that is held beside one.
    pub(crate) fn scroll_with_bar(&mut self) -> Option<ScrollResult> {
        let (id, _, press, hit) = self.bar_mouse.press.clone()?;
        // The page may be gone, or not need the bar any more.
        if bars_of(id, self).is_none() {
            self.bar_mouse.press = None;
            return None;
        }
        // The mouse can be outside of the page by now, where there is nothing to hit.
        let pointed = |renderer: &Self, point: DevicePoint| {
            let moved =
                (point - renderer.bar_mouse.press_point) / renderer.device_pixels_per_page_pixel();
            let mut hit = hit.clone();
            hit.point_in_viewport += moved;
            renderer.place_on_bar(id, &hit)
        };
        match press {
            Press::Thumb { grip } => {
                let point = self.bar_mouse.dragged_to.take()?;
                let place = pointed(self, point)? - grip;
                let (bar, tree) = bars_of(id, self)?;
                let offset = bar.offset_for_place(tree, place)?;
                let pipeline_id = PipelineId::from(id.scrolls.1);
                let offset = self
                    .pipelines
                    .get_mut(&pipeline_id)?
                    .scroll_tree
                    .set_scroll_offset_for_node_with_external_scroll_id(
                        id.scrolls,
                        offset,
                        ScrollType::InputEvents,
                    )?;
                self.send_scroll_positions_to_layout_for_pipeline(pipeline_id, id.scrolls);
                Some(ScrollResult {
                    hit_test_result: hit,
                    external_scroll_id: id.scrolls,
                    offset,
                })
            },
            Press::Track { is_forward, next } => {
                let now = Instant::now();
                if now < next || self.glide.is_moving() {
                    return None;
                }
                let point = self
                    .bar_mouse
                    .dragged_to
                    .unwrap_or(self.bar_mouse.press_point);
                let place = pointed(self, point)?;
                let (bar, tree) = bars_of(id, self)?;
                let thumb = bar.thumb_place(tree);
                let is_there = if is_forward {
                    place <= thumb + bar.thumb_length
                } else {
                    place >= thumb
                };
                if is_there {
                    return None;
                }
                let step = bar.page_step(tree)? * if is_forward { 1.0 } else { -1.0 };
                let step = step * self.device_pixels_per_page_pixel().get();
                let delta = if id.is_vertical {
                    DeviceVector2D::new(0.0, step)
                } else {
                    DeviceVector2D::new(step, 0.0)
                };
                let is_first = self.bar_mouse.is_first_step;
                self.bar_mouse.is_first_step = false;
                let wait = if is_first { FIRST_REPEAT } else { NEXT_REPEAT };
                if let Some((_, _, Press::Track { next, .. }, _)) = &mut self.bar_mouse.press {
                    *next = now + wait;
                }
                let target = Target {
                    hit_test_result: PaintHitTestResult {
                        pipeline_id: id.scrolls.1.into(),
                        ..hit
                    },
                    external_scroll_id: id.scrolls,
                };
                self.glide.add(delta, point, Some(target));
                None
            },
            Press::Nothing => None,
        }
    }

    /// When a mouse that is held beside a thumb scrolls on.
    pub(crate) fn next_bar_step(&self) -> Option<Instant> {
        match &self.bar_mouse.press {
            Some((_, _, Press::Track { next, .. }, _)) => Some(*next),
            _ => None,
        }
    }

    /// What the names in the display lists stand for now.
    pub(crate) fn scroll_bar_values(
        &self,
        transforms: &mut Vec<PropertyValue<LayoutTransform>>,
        colors: &mut Vec<PropertyValue<ColorF>>,
    ) {
        let pressed = self.bar_mouse.press.as_ref().map(|(bar, ..)| *bar);
        for (page, details) in &self.pipelines {
            for (number, bar) in details.scroll_bars.iter().enumerate() {
                let Some(key) = thumb_key(*page, number) else {
                    break;
                };
                let transform = bar.thumb_transform(&details.scroll_tree);
                transforms.push(key.with(transform));

                let is = |id: Option<BarId>| {
                    id.is_some_and(|id| {
                        bars_of(id, self).is_some_and(|(other, _)| std::ptr::eq(other, bar))
                    })
                };
                let state = if is(pressed) {
                    BarState::Pressed
                } else if is(self.bar_mouse.hovered) {
                    BarState::Hovered
                } else {
                    BarState::Resting
                };
                for (index, part) in bar.colors.iter().enumerate() {
                    if let Some(key) = bar
                        .first_color
                        .checked_add(index)
                        .and_then(|color| color_key(*page, color))
                    {
                        colors.push(key.with(part[state as usize]));
                    }
                }
            }
        }
    }
}
