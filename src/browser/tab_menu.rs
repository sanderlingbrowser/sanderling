//! Dragging tabs, the menu of a right click on them, and bringing back those of the last time.

use std::time::Instant;

use servo::DevicePoint;
use vello_cpu::kurbo::Rect;

use super::Browser;
use super::bookmark_bar::Choice;
use crate::menu::Row;
use crate::notice::Notice;
use crate::session::Saved;
use crate::strip::Target;
use crate::tabs::TabId;

/// The mouse has to move this far before it takes a tab along.
const DRAG_START: f32 = 6.0;

/// What can be done with a tab.
#[derive(Clone, Copy)]
pub enum TabAction {
    New,
    Reload,
    Duplicate,
    Close,
    CloseOthers,
    CloseRight,
}

/// A tab that the mouse is pressed on.
pub struct TabDrag {
    tab: TabId,
    start: DevicePoint,
    is_moving: bool,
}

impl Browser {
    pub(super) fn press_on_tab(&mut self, index: usize) {
        if index != self.tabs.active_index() {
            self.tabs.activate(index);
        }
        self.tab_drag = self.tabs.id_at(index).map(|tab| TabDrag {
            tab,
            start: self.cursor,
            is_moving: false,
        });
    }

    /// Moves the tab along with the mouse, past the others.
    pub(super) fn drag_tab(&mut self) {
        let cursor = self.cursor;
        let scale = self.window.scale_factor();
        let Some(drag) = &mut self.tab_drag else {
            return;
        };
        let moved = cursor - drag.start;
        let moved = if self.side.is_some() {
            moved.y
        } else {
            moved.x
        };
        drag.is_moving |= moved.abs() > DRAG_START * scale as f32;
        if !drag.is_moving {
            return;
        }
        let Some(from) = self.tabs.index_of(drag.tab) else {
            self.tab_drag = None;
            return;
        };
        let to = match &self.side {
            Some(side) => {
                let top = f64::from(self.tabs.strip_height());
                side.tab_place((f64::from(cursor.y) - top) / scale)
            }
            None => self.with_view(|view, _| view.tab_place(f64::from(cursor.x) / scale)),
        };
        if to != from {
            self.tabs.move_tab(from, to);
        }
    }

    pub(super) fn open_tab_menu(&mut self, index: Option<usize>) {
        self.close_popup();
        self.close_lists();
        let count = self.tabs.count();
        let mut rows = vec![Row::with_keys("New tab (Ctrl+T)",
            Choice::Tab(TabAction::New, None),
        )];
        rows.push(Row::with_keys("New window (Ctrl+N)", Choice::NewWindow(false)));
        rows.push(Row::with_keys("New private window (Ctrl+Shift+N)",
            Choice::NewWindow(true),
        ));
        if let Some(index) = index {
            let tab = self.tabs.id_at(index);
            let action = |label: &str, action, is_possible: bool| {
                Row::with_keys(label, is_possible.then_some(Choice::Tab(action, tab)))
            };
            let has_url = self.tabs.url_at(index).is_some();
            rows.push(Row::separator());
            rows.push(action("Reload", TabAction::Reload, has_url));
            rows.push(action("Duplicate", TabAction::Duplicate, has_url));
            rows.push(Row::separator());
            rows.push(action("Close (Ctrl+W)", TabAction::Close, true));
            rows.push(action("Close others", TabAction::CloseOthers, count > 1));
            let has_right = index + 1 < count;
            rows.push(action(
                if self.side.is_some() {
                    "Close those below"
                } else {
                    "Close those to the right"
                },
                TabAction::CloseRight,
                has_right,
            ));
        }
        rows.push(Row::separator());
        let (closed_tab, closed_window) = self.last_closed();
        let can_reopen = closed_tab.max(closed_window).is_some() || self.has_last_session;
        let label = if closed_window > closed_tab {
            "Reopen closed window (Ctrl+Shift+T)"
        } else if closed_tab.is_some() || self.session.is_none() {
            "Reopen closed tab (Ctrl+Shift+T)"
        } else {
            "Reopen tabs of last time (Ctrl+Shift+T)"
        };
        rows.push(Row::with_keys(label, can_reopen.then_some(Choice::ReopenTab)));
        let label = if self.side.is_some() {
            "Show tabs at the top (Ctrl+Shift+,)"
        } else {
            "Show tabs at the side (Ctrl+Shift+,)"
        };
        rows.push(Row::with_keys(label, Choice::ToggleVerticalTabs));
        if self.session.is_some() {
            let label = if self.settings.reopen_tabs {
                "Start without the tabs of last time"
            } else {
                "Always start with the tabs of last time"
            };
            rows.push(Row::new(label, Choice::ToggleReopening));
        }
        let label = if self.settings.tabs_in_order {
            "Ctrl+Tab goes to the last used tab"
        } else {
            "Ctrl+Tab goes through tabs in order"
        };
        rows.push(Row::new(label, Choice::ToggleTabOrder));
        let (x, y) = (f64::from(self.cursor.x), f64::from(self.cursor.y));
        self.open_menu(rows, Rect::new(x, y, x, y), false);
    }

    pub(super) fn use_tab_menu(&mut self, action: TabAction, tab: Option<TabId>) {
        if let TabAction::New = action {
            self.tabs.open(None, true);
            return;
        }
        // It can have closed by itself since the menu has opened.
        let Some(index) = tab.and_then(|tab| self.tabs.index_of(tab)) else {
            return;
        };
        match action {
            TabAction::New => {}
            TabAction::Reload => {
                self.tabs.activate(index);
                self.reload();
            }
            TabAction::Duplicate => {
                if let Some(url) = self.tabs.url_at(index) {
                    self.tabs.open(Some(url), true);
                    self.tabs.move_tab(self.tabs.count() - 1, index + 1);
                }
            }
            TabAction::Close => self.tabs.close(index),
            TabAction::CloseOthers => {
                self.tabs.activate(index);
                self.close_from(index + 1);
                for _ in 0..index {
                    self.tabs.close(0);
                }
            }
            TabAction::CloseRight => self.close_from(index + 1),
        }
    }

    fn close_from(&mut self, first: usize) {
        for index in (first..self.tabs.count()).rev() {
            self.tabs.close(index);
        }
    }

    pub(super) fn toggle_reopening(&mut self) {
        self.settings.reopen_tabs = !self.settings.reopen_tabs;
        self.save_settings();
    }

    pub(super) fn toggle_tab_order(&mut self) {
        self.settings.tabs_in_order = !self.settings.tabs_in_order;
        self.save_settings();
    }

    /// For Ctrl+Tab.
    pub(super) fn next_tab(&mut self, forward: bool) {
        if self.settings.tabs_in_order {
            self.tabs.step(forward);
        } else {
            self.tabs.cycle(forward);
        }
    }

    // The tabs of the last time

    /// When the last tab of this window and the last window were closed.
    fn last_closed(&self) -> (Option<Instant>, Option<Instant>) {
        let window = self.shared.closed.borrow().last().map(|(_, at)| *at);
        (self.tabs.last_closed(), window)
    }

    /// Opens the tab or the window that was closed last, or the tabs of the last time if none was
    /// closed yet.
    pub(super) fn reopen_tab(&mut self) {
        let (tab, window) = self.last_closed();
        if window > tab {
            let closed = self.shared.closed.borrow_mut().pop();
            if let Some((saved, _)) = closed {
                self.open_saved_window(saved);
            }
        } else if tab.is_some() {
            self.tabs.reopen();
        } else {
            self.reopen_session();
        }
    }

    pub(super) fn reopen_session(&mut self) {
        self.notice = None;
        self.has_last_session = false;
        let last = self
            .session
            .as_ref()
            .and_then(|session| session.take_last());
        if let Some(last) = last {
            self.open_saved(last);
        }
        self.window.request_redraw();
    }

    /// Only the tab that was in front loads now, and the others when they are looked at.
    pub(super) fn open_saved(&mut self, saved: Saved) {
        // The empty one that the browser has started with.
        let is_unused = self.tabs.count() == 1 && self.tabs.url().is_none();
        let first = self.tabs.count();
        let count = saved.tabs.len();
        for tab in saved.tabs {
            self.tabs.open_later(tab.url, tab.title);
        }
        self.tabs.activate(first + saved.active.min(count - 1));
        if is_unused {
            self.tabs.close(0);
        }
        for other in saved.others {
            self.open_saved_window(other);
        }
    }

    /// After a crash the tabs do not come back by themselves, because one of them may be why.
    pub(super) fn offer_session(&mut self) {
        let room = self.room();
        self.notice = Some(Notice::new(
            self.context.clone(),
            "Sanderling was not closed properly.",
            &["Reopen tabs"],
            &mut self.fonts,
            room,
        ));
    }

    pub(super) fn tab_target(target: Target) -> Option<usize> {
        match target {
            Target::Tab(index) | Target::CloseTab(index) => Some(index),
            _ => None,
        }
    }
}
