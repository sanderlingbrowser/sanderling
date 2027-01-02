//! The panel of an extension beside the page: opening and closing it, the mouse and the keys.

use sanderling::extensions::Tabs as _;
use servo::{DevicePoint, InputEvent, MouseMoveEvent, ScreenPoint};
use winit::event::MouseButton;
use winit::window::CursorIcon;

use super::{Browser, overlay, servo_theme};
use crate::overlay::Room;
use crate::side_panel::{NARROWEST, Part, Place, Surroundings, WIDEST, WIDTH};

impl Browser {
    /// Shows the panel that extensions and the tab in front want.
    pub(super) fn update_side_panel(&mut self, is_switched: bool) {
        for closed in self.side_panel.closed() {
            self.extensions.close_page_of_panel(self.id, &closed);
        }
        let wanted = self.extensions.side_panel(self.id, self.tabs.active());
        if wanted.is_none() && self.side_panel.is_empty() {
            return;
        }
        let before = self.side_panel.shown().cloned();
        let now = wanted.as_ref().map(|wanted| wanted.id.clone());
        let was_focused = self.side_panel.is_focused();
        self.tabs
            .panel
            .set(now.as_ref().map(|_| self.panel_width()));
        let surroundings = Surroundings {
            servo: &self.servo,
            window: self.window.clone(),
            content: self.content.clone(),
            extensions: self.extensions.clone(),
            tabs: &self.tabs,
            theme: servo_theme(self.page_theme),
        };
        let place = self.panel_place();
        self.side_panel.show(wanted, &surroundings, place);
        let (id, extensions) = (self.id, &self.extensions);
        self.side_panel
            .keep(|panel| extensions.is_panel_open(id, panel));
        self.tabs.panel_page.set(self.side_panel.page_id());
        if before == now {
            return;
        }
        if before.is_some() != now.is_some() {
            self.page_area_changed();
        }
        if now.is_some() && !is_switched && self.popup.is_none() {
            self.focus_panel(true);
        } else if was_focused {
            self.focus_panel(false);
        }
        self.point();
        self.redraw_strip();
    }

    /// The width that the user has chosen, before scaling.
    fn panel_width(&self) -> f64 {
        let chosen = self.settings.panel_width.unwrap_or(WIDTH);
        chosen.clamp(NARROWEST, WIDEST)
    }

    pub(super) fn panel_place(&self) -> Place {
        let window = self.window.inner_size();
        let (width, top) = (self.tabs.panel_width(), self.tabs.strip_height());
        Place {
            left: window.width.saturating_sub(width) as i32,
            top: top as i32,
            width: width as i32,
            height: window.height.saturating_sub(top) as i32,
            scale: self.window.scale_factor(),
        }
    }

    /// Another window has changed the settings.
    pub(super) fn panel_settings_changed(&mut self) {
        if self.tabs.panel.get().is_some() {
            self.tabs.panel.set(Some(self.panel_width()));
            self.page_area_changed();
        }
    }

    /// Where lists and messages of the panel's page go.
    pub(super) fn panel_room(&self) -> Room {
        let (left, top) = self.panel_place().page_corner();
        Room {
            left: f64::from(left),
            top: f64::from(top),
            ..self.window_room()
        }
    }

    pub(super) fn panel_part(&self) -> Option<Part> {
        if self.tabs.panel_width() == 0 {
            return None;
        }
        self.panel_place().at(self.cursor)
    }

    /// The point on the panel's page for the mouse, which can be outside.
    fn panel_point(&self) -> DevicePoint {
        let (left, top) = self.panel_place().page_corner();
        DevicePoint::new(self.cursor.x - left as f32, self.cursor.y - top as f32)
    }

    /// Gives the keys to the panel, or to the page or the address bar again.
    pub(super) fn focus_panel(&mut self, focus: bool) {
        if focus && self.is_address_focused {
            self.focus_address(false);
        }
        if focus {
            self.focus = None;
        }
        if focus != self.side_panel.is_focused() {
            self.side_panel.set_focused(focus);
            self.page_input = None;
        }
        if let Some(page) = self.tabs.page() {
            page.set_focused(!focus && !self.is_address_focused && self.focus.is_none());
        }
        self.update_ime();
    }

    pub(super) fn prepare_side_panel(&self) {
        if self.tabs.panel_width() > 0 {
            self.side_panel.prepare(self.panel_place());
        }
    }

    pub(super) fn draw_side_panel(&mut self) {
        if self.tabs.panel_width() == 0 {
            return;
        }
        let place = self.panel_place();
        let shown = self.side_panel.shown().map(|panel| &panel.extension_id);
        let ids = self.extensions.ids();
        let index = ids.iter().position(|id| Some(id) == shown);
        let icon = index.and_then(|index| self.buttons.get(index)?.icon.clone());
        self.side_panel
            .draw(&mut self.fonts, self.theme, icon, place);
    }

    /// Tells the panel about the mouse. `is_free` says that nothing else is there or has it.
    pub(super) fn point_at_side_panel(
        &mut self,
        is_free: bool,
        is_pressed: bool,
        on_screen: Option<ScreenPoint>,
    ) {
        let part = self.panel_part().filter(|_| is_free);
        let is_close_hovered = part == Some(Part::Close);
        if self.side_panel.is_close_hovered != is_close_hovered {
            self.side_panel.is_close_hovered = is_close_hovered;
            self.window.request_redraw();
        }
        if !is_pressed && part != Some(Part::Page) {
            return self.side_panel.mouse_left();
        }
        if let Some(cursor) = self.side_panel.mouse_came() {
            self.tabs.show_cursor(cursor);
        }
        let event = MouseMoveEvent::new(self.panel_point().into()).on_screen(on_screen);
        self.side_panel
            .notify_input_event(InputEvent::MouseMove(event));
    }

    /// The mouse was pressed. Returns whether that was on the panel, but not on its page.
    pub(super) fn press_on_panel_frame(&mut self, button: MouseButton) -> bool {
        let Some(part) = self.panel_part().filter(|part| *part != Part::Page) else {
            return false;
        };
        if button == MouseButton::Left {
            match part {
                Part::Close => {
                    self.extensions
                        .close_side_panel(self.id, self.tabs.active());
                    self.update_side_panel(false);
                }
                Part::Edge => self.side_panel.is_resizing = true,
                Part::Header | Part::Page => {}
            }
        }
        true
    }

    /// A button or the wheel on the panel's page.
    pub(super) fn send_to_panel(&self, event: impl FnOnce(DevicePoint) -> InputEvent) {
        self.side_panel
            .notify_input_event(event(self.panel_point()));
    }

    /// Whether the panel gets the wheel.
    pub(super) fn is_on_panel(&mut self) -> bool {
        self.panel_part().is_some() && overlay(&mut self.overlays, &self.tabs).is_none()
    }

    /// Returns whether the mouse has the edge of the panel.
    pub(super) fn drag_panel_edge(&mut self) -> bool {
        if !self.side_panel.is_resizing {
            return false;
        }
        let window = f64::from(self.window.inner_size().width);
        let width = (window - f64::from(self.cursor.x)) / self.window.scale_factor();
        self.settings.panel_width = Some(width.clamp(NARROWEST, WIDEST).round());
        self.tabs.panel.set(Some(self.panel_width()));
        self.window.set_cursor(CursorIcon::EwResize);
        self.page_area_changed();
        self.window.request_redraw();
        true
    }

    pub(super) fn release_panel_edge(&mut self) {
        if std::mem::take(&mut self.side_panel.is_resizing) {
            self.save_settings();
        }
    }

    /// From the menu of an extension's button.
    pub(super) fn toggle_side_panel(&mut self, extension_id: &str) {
        self.extensions.toggle_side_panel(extension_id);
        self.update_side_panel(false);
    }
}
