//! The list of tabs at the side of the window: switching it on, folding it, and the mouse on it.

use std::time::Instant;

use winit::window::CursorIcon;

use super::Browser;
use crate::side::{Side, View};
use crate::strip::Target;

impl Browser {
    /// Puts the tabs at the top or at the side, as the settings say. Call this when they change.
    pub(super) fn arrange_tabs(&mut self) {
        let settings = &self.settings;
        let is_same = match &self.side {
            Some(side) => {
                let width = settings.tabs_width.unwrap_or(side.chosen_width());
                settings.vertical_tabs
                    && settings.narrow_tabs == side.is_narrow()
                    && width == side.chosen_width()
            }
            None => !settings.vertical_tabs,
        };
        if is_same {
            return;
        }
        self.side = self.settings.vertical_tabs.then(|| {
            Side::new(
                self.context.clone(),
                self.settings.tabs_width,
                self.settings.narrow_tabs,
            )
        });
        self.tab_drag = None;
        self.hovered = None;
        // For the height of the strip, which the list starts below.
        self.tabs.side.set(self.side.as_ref().map(Side::taken));
        self.resized();
        self.window.request_redraw();
    }

    pub(super) fn toggle_vertical_tabs(&mut self) {
        self.settings.vertical_tabs = !self.settings.vertical_tabs;
        self.save_settings();
        self.arrange_tabs();
        self.point();
    }

    /// Fits the list to the window. The page has to be told afterwards.
    pub(super) fn arrange_side(&mut self) {
        let scale = self.window.scale_factor();
        let size = self.window.inner_size();
        let height = f64::from(size.height) - f64::from(self.tabs.strip_height());
        if let Some(side) = &mut self.side {
            side.arrange(f64::from(size.width) / scale, height / scale);
            self.tabs.side.set(Some(side.taken()));
        }
    }

    /// The place of the mouse on the list, before scaling. It may be outside.
    fn cursor_on_side(&self) -> (f64, f64) {
        let scale = self.window.scale_factor();
        let top = f64::from(self.tabs.strip_height());
        (
            f64::from(self.cursor.x) / scale,
            (f64::from(self.cursor.y) - top) / scale,
        )
    }

    pub(super) fn side_target(&self) -> Option<Target> {
        let side = self.side.as_ref()?;
        if self.tabs.is_fullscreen.get() {
            return None;
        }
        let (x, y) = self.cursor_on_side();
        side.at(x, y)
    }

    /// Whether the mouse is neither on the strip nor on the list.
    pub(super) fn is_on_page_area(&self) -> bool {
        self.cursor.y >= self.tabs.strip_height() as f32 && self.side_target().is_none()
    }

    /// Shows or hides the names of the tabs, if only their icons have a fixed place.
    pub(super) fn point_at_side(&mut self) {
        // A menu of the list can reach over its edge, and a tab can be dragged there.
        if !self.menus.is_empty() || self.tab_drag.is_some() {
            return;
        }
        let is_here = self.side_target().is_some();
        if let Some(side) = &mut self.side
            && side.mouse_moved(is_here)
        {
            self.window.request_redraw();
        }
    }

    /// Returns when to come again.
    pub(super) fn tick_side(&mut self) -> Option<Instant> {
        let (has_opened, next) = self.side.as_mut()?.tick();
        if has_opened {
            self.point();
            self.window.request_redraw();
        }
        next
    }

    pub(super) fn draw_side(&mut self) {
        // The strip can have another height, with or without the bookmarks.
        self.arrange_side();
        let in_sight = self.tab_in_sight();
        let Some(side) = &mut self.side else { return };
        let tabs = self.tabs.views();
        let active = self.tabs.active_index();
        side.follow(tabs.len(), self.tabs.pinned_count(), in_sight);
        side.draw(
            &mut self.fonts,
            &View {
                scale: self.window.scale_factor(),
                theme: self.theme,
                is_clear: self.window.frame.is_clear(),
                tabs: &tabs,
                active,
                hovered: self.hovered,
            },
        );
        side.show(self.tabs.strip_height());
    }

    /// Returns whether the mouse is on the list, which then gets the movement of the wheel.
    pub(super) fn scroll_side(&mut self, by: f64) -> bool {
        if self.side_target().is_none() {
            return false;
        }
        let scale = self.window.scale_factor();
        if let Some(side) = &mut self.side
            && side.scroll(by / scale)
        {
            // Another tab is under the mouse now.
            self.point();
            self.window.request_redraw();
        }
        true
    }

    pub(super) fn fold_side(&mut self) {
        if let Some(side) = &mut self.side {
            side.toggle();
        }
        self.side_changed();
        self.save_side();
    }

    pub(super) fn press_on_side_edge(&mut self) {
        if let Some(side) = &mut self.side {
            side.start_resizing();
        }
    }

    /// Returns whether the mouse has the edge of the list.
    pub(super) fn drag_side_edge(&mut self) -> bool {
        let (x, _) = self.cursor_on_side();
        let Some(side) = self.side.as_mut().filter(|side| side.is_resizing()) else {
            return false;
        };
        let has_changed = side.resize(x);
        self.window.set_cursor(CursorIcon::EwResize);
        if has_changed {
            self.side_changed();
        }
        true
    }

    pub(super) fn release_side_edge(&mut self) {
        if self.side.as_mut().is_some_and(Side::stop_resizing) {
            self.save_side();
        }
    }

    /// Gives the page the room that the list leaves.
    fn side_changed(&mut self) {
        self.resized();
        self.window.request_redraw();
    }

    fn save_side(&mut self) {
        if let Some(side) = &self.side {
            self.settings.narrow_tabs = side.is_narrow();
            self.settings.tabs_width = Some(side.chosen_width());
        }
        self.save_settings();
    }
}
