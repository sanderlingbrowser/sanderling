//! The companion in this window, see `companion`.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use servo::EventLoopWaker;
use vello_cpu::kurbo::Rect;
use winit::event::MouseButton;

use super::Browser;
use super::bookmark_bar::Choice;
use crate::companion::{Companion, World};
use crate::menu::Row;

/// How long it waits after the first page, which still does much of its work then.
const CALM: Duration = Duration::from_millis(1500);

impl Browser {
    /// Makes it, lets it live, and takes it away. Returns when to come again.
    pub(super) fn tick_companion(&mut self) -> Option<Instant> {
        // Private windows and those of a measurement have no folder. Agents have no such window.
        if !self.settings.companion || self.data.is_none() {
            if self.companion.take().is_some() {
                self.window.request_redraw();
            }
            return None;
        }
        let now = Instant::now();
        let is_loading = self.tabs.can_stop();
        if self.companion.is_none() {
            let loaded_at = self.tabs.loaded_at.get()?;
            if is_loading {
                return None;
            }
            if now < loaded_at + CALM {
                return Some(loaded_at + CALM);
            }
            let companion = Companion::new(self.context.clone(), self.waker.clone_box());
            self.companion = Some(companion);
        }
        let room = self.room();
        let world = World {
            now,
            is_loading,
            is_seen: self.shows_companion()
                && self.window.has_focus()
                && self.window.is_minimized() != Some(true),
            reduces_motion: servo::REDUCES_MOTION.load(Ordering::Relaxed),
            is_weak: self.companion.as_ref()?.is_weak(),
            last_input: self.tabs.last_input.get(),
            mouse: self.companion.as_ref()?.mouse_from(self.cursor, room),
            room: Companion::room_to_run(room),
        };
        let (next, has_new) = self.companion.as_mut()?.tick(&world, room.scale);
        if has_new && self.shows_companion() {
            self.window.request_redraw();
        }
        next
    }

    /// Not over films and other pages that fill the screen, and not on an empty tab, which has a
    /// picture of its own.
    fn shows_companion(&self) -> bool {
        !self.tabs.is_fullscreen.get()
            && self.tabs.page().is_some()
            && Companion::fits(self.room())
    }

    pub(super) fn draw_companion(&mut self) {
        let room = self.room();
        if self.shows_companion()
            && let Some(companion) = &mut self.companion
        {
            companion.draw(room);
        }
    }

    pub(super) fn is_on_companion(&self) -> bool {
        self.shows_companion()
            && (self.companion.as_ref())
                .is_some_and(|companion| companion.contains(self.cursor, self.room()))
    }

    pub(super) fn press_on_companion(&mut self, button: MouseButton) -> bool {
        if !self.is_on_companion() {
            return false;
        }
        match button {
            MouseButton::Left => {
                if let Some(companion) = &mut self.companion {
                    companion.cheer();
                }
            }
            MouseButton::Right => {
                let (x, y) = (f64::from(self.cursor.x), f64::from(self.cursor.y));
                let rows = vec![Row::new("Hide companion", Some(Choice::HideCompanion))];
                self.open_menu(rows, Rect::new(x, y, x, y), false);
            }
            _ => {}
        }
        true
    }

    /// Lets it run to the middle of the window to be noticed. For the focus mode.
    pub(super) fn nudge_companion(&mut self) {
        if let Some(companion) = &mut self.companion {
            companion.nudge();
        }
    }

    pub(super) fn set_companion(&mut self, is_on: bool) {
        self.settings.companion = is_on;
        self.save_settings();
    }
}
