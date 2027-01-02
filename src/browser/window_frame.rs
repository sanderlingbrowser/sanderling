//! What the mouse does on the frame of the window that Sanderling draws by itself, see `frame`.

use std::time::Instant;

use glow::HasContext;
use servo::{DevicePoint, RenderingContext};
use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, MouseButton};
use winit::window::ResizeDirection;

use super::leaving::Leaving;
use super::{Browser, DOUBLE_CLICK};
use crate::strip::{self, Target};

/// The mouse has to move this far before it takes the window along, before scaling. Also how far
/// apart the clicks of a double click can be.
const DRAG_START: f32 = 4.0;

/// The mouse on the parts of the frame.
#[derive(Default)]
pub struct FramePress {
    /// The button for the window that it is pressed on.
    button: Option<Target>,
    /// Where it was pressed on the free part of the frame, until it moves or lets go.
    start: Option<DevicePoint>,
    /// The last click there.
    last: Option<(Instant, DevicePoint)>,
}

impl FramePress {
    /// The button for the window that the mouse is pressed on.
    pub fn held(&self) -> Option<Target> {
        self.button
    }
}

impl Browser {
    /// The edge of the window that is under the mouse, if the system does not look after it.
    pub(super) fn window_edge(&self) -> Option<ResizeDirection> {
        let (x, y) = (f64::from(self.cursor.x), f64::from(self.cursor.y));
        let scale = self.window.scale_factor();
        (self.window.frame).edge(&self.window, x, y, scale)
    }

    /// Goes before everything else that a click can be for. Returns whether this one was for the
    /// frame.
    pub(super) fn click_frame(&mut self, state: ElementState, button: MouseButton) -> bool {
        if button != MouseButton::Left {
            return false;
        }
        if state == ElementState::Released {
            self.frame_press.start = None;
            let Some(pressed) = self.frame_press.button.take() else {
                return false;
            };
            // As with every button, letting go somewhere else is a way out.
            if self.target() == Some(pressed) {
                self.use_window_button(pressed);
            }
            self.point();
            return true;
        }
        if self.pressed.is_some() {
            return false;
        }
        if let Some(edge) = self.window_edge() {
            // This fails only where the system cannot do it.
            let _ = self.window.drag_resize_window(edge);
            return true;
        }
        // Not `target`, because a menu can be over it.
        match self.hovered {
            Some(target) if is_window_button(target) => {
                self.close_popup();
                self.close_lists();
                self.frame_press.button = Some(target);
                self.redraw_strip();
                true
            }
            _ => false,
        }
    }

    pub(super) fn use_window_button(&mut self, target: Target) {
        match target {
            Target::Minimize => self.window.set_minimized(true),
            Target::Maximize => self.toggle_maximized(),
            Target::CloseWindow => self.leave(Leaving::Window),
            _ => {}
        }
    }

    fn toggle_maximized(&mut self) {
        self.window.set_maximized(!self.window.is_maximized());
    }

    /// A click on the strip where nothing else is.
    pub(super) fn press_on_frame(&mut self, button: MouseButton) {
        if !self.window.frame.is_own() {
            return;
        }
        match button {
            MouseButton::Left => {
                let is_second = self.frame_press.last.take().is_some_and(|(at, place)| {
                    at.elapsed() < DOUBLE_CLICK && self.is_close_to(place)
                });
                if is_second {
                    return self.toggle_maximized();
                }
                self.frame_press.last = Some((Instant::now(), self.cursor));
                self.frame_press.start = Some(self.cursor);
            }
            MouseButton::Right => {
                let place = PhysicalPosition::new(self.cursor.x, self.cursor.y);
                self.window.show_window_menu(place);
                // The menu gets the button's way up.
                self.pressed = None;
            }
            _ => {}
        }
    }

    /// Lets the system move the window once the mouse has taken it along a little. Not before,
    /// because on Windows nothing in the window goes on while its frame is held.
    ///
    /// Returns whether the mouse has the frame.
    pub(super) fn drag_frame(&mut self) -> bool {
        let Some(start) = self.frame_press.start else {
            return false;
        };
        if self.is_close_to(start) {
            return true;
        }
        self.frame_press.start = None;
        self.frame_press.last = None;
        // The system does not always say when it is let go.
        self.pressed = None;
        let _ = self.window.drag_window();
        true
    }

    pub(super) fn is_close_to(&self, place: DevicePoint) -> bool {
        (self.cursor - place).length() <= DRAG_START * self.window.scale_factor() as f32
    }

    /// The keys go to this window now, or to another one.
    pub(super) fn focus_frame(&mut self, is_focused: bool) {
        self.frame_changed();
        if self.window.frame.set_focused(is_focused) {
            self.redraw_strip();
        }
    }

    /// The window has another state or size.
    pub(super) fn frame_changed(&mut self) {
        if self.window.frame.refresh(&self.window) {
            self.redraw_strip();
        }
    }

    /// Changes to the frame that the settings say. Call this when they change.
    #[cfg(not(target_os = "linux"))]
    pub(super) fn arrange_frame(&mut self) {}

    #[cfg(target_os = "linux")]
    pub(super) fn arrange_frame(&mut self) {
        let is_own = !self.settings.system_frame;
        if self.window.frame.is_own() != is_own {
            self.window.frame.set_own(&self.window, is_own);
            self.resized();
            self.redraw_strip();
        }
    }

    /// Finishes the picture of the window for a frame of our own.
    pub(super) fn draw_frame(&self) {
        let frame = &self.window.frame;
        if self.tabs.is_fullscreen.get() {
            return;
        }
        let size = self.window.inner_size();
        let (width, height) = (size.width as i32, size.height as i32);
        if frame.is_clear() {
            // Whatever a page has drawn, nothing shows through it.
            let left = self.tabs.side_width() as i32;
            let below = height - self.tabs.strip_height() as i32;
            let gl = self.context.glow_gl_api();
            self.context.prepare_for_rendering();
            // SAFETY: the context is current while the window is drawn.
            unsafe {
                gl.color_mask(false, false, false, true);
                gl.enable(glow::SCISSOR_TEST);
                gl.scissor(left, 0, (width - left).max(0), below.max(0));
                gl.clear_color(0.0, 0.0, 0.0, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
                gl.disable(glow::SCISSOR_TEST);
                gl.color_mask(true, true, true, true);
            }
        }
        if frame.has_line() {
            let colors = strip::colors(self.theme);
            let color = strip::mix(colors.back, colors.faint, 0.45);
            let line = self.window.scale_factor().round().max(1.0) as i32;
            for place in [
                (0, 0, width, line),
                (0, height - line, width, line),
                (0, 0, line, height),
                (width - line, 0, line, height),
            ] {
                self.strip.fill_window(place, color);
            }
        }
    }
}

pub(super) fn is_window_button(target: Target) -> bool {
    matches!(
        target,
        Target::Minimize | Target::Maximize | Target::CloseWindow
    )
}
