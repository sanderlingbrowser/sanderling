//! Dragging tabs, the menu of a right click on them, and bringing back those of the last time.

use std::time::Instant;

use servo::DevicePoint;
use vello_cpu::kurbo::Rect;

use super::{Browser, DOUBLE_CLICK};
use super::bookmark_bar::Choice;
use super::windows::Wish;
use crate::menu::Row;
use crate::notice::Notice;
use crate::session::{Saved, Session};
use crate::strip::Target;
use crate::tabs::TabId;

/// The mouse has to move this far before it takes a tab along.
const DRAG_START: f32 = 6.0;

/// How many other windows the menu offers for a tab.
const MOST_WINDOWS: usize = 6;

/// What can be done with a tab.
#[derive(Clone, Copy)]
pub enum TabAction {
    New,
    Reload,
    Duplicate,
    Pin(bool),
    /// Gives it the next colour, as a double click does.
    Color,
    LeaveGroup,
    Close,
    CloseOthers,
    CloseRight,
    /// To another window, or a new one.
    MoveTo(Option<u64>),
}

/// A tab that the mouse is pressed on.
pub struct TabDrag {
    tab: TabId,
    start: DevicePoint,
    /// Where on the tab that was, before scaling.
    grip: (f64, f64),
    /// The place of the tab then, before the mouse moved it past others.
    from: usize,
    is_moving: bool,
    /// Whether letting go opens a window for it, where the tab cannot go with the mouse.
    is_out: bool,
}

impl Browser {
    pub(super) fn press_on_tab(&mut self, index: usize) {
        if index != self.tabs.active_index() {
            self.tabs.activate(index);
        }
        let tab = self.tabs.id_at(index);
        // The first click has chosen the tab at once, without waiting for a second.
        let is_second = self.tab_press.take().is_some_and(|(before, at, place)| {
            Some(before) == tab && at.elapsed() < DOUBLE_CLICK && self.is_close_to(place)
        });
        if is_second {
            self.tabs.change_color(index);
        } else {
            self.tab_press = tab.map(|tab| (tab, Instant::now(), self.cursor));
        }
        let grip = self.grip(index);
        self.tab_drag = tab.map(|tab| TabDrag {
            tab,
            start: self.cursor,
            grip,
            from: index,
            is_moving: false,
            is_out: false,
        });
    }

    /// Moves the tab along with the mouse, past the others or out of the window.
    pub(super) fn drag_tab(&mut self) {
        let cursor = self.cursor;
        let scale = self.window.scale_factor();
        let Some(drag) = &self.tab_drag else {
            return;
        };
        let (tab, start, grip, from) = (drag.tab, drag.start, drag.grip, drag.from);
        let moved = cursor - start;
        let has_moved = moved.length() > DRAG_START * scale as f32;
        let is_out = self.is_pulled_out(start, has_moved);
        if is_out && self.start_travel(tab, grip, from) {
            self.tab_drag = None;
            return;
        }
        if is_out && self.tabs.count() == 1 {
            self.tab_drag = None;
            self.pressed = None;
            // This fails only where the system cannot do it.
            let _ = self.window.drag_window();
            return;
        }
        // At the side, pinned tabs can be next to each other.
        let is_pinned = (self.tabs.index_of(tab)).is_some_and(|index| self.tabs.is_pinned(index));
        let along = match (self.side.is_some(), is_pinned) {
            (true, false) => moved.y.abs(),
            (true, true) => moved.x.abs().max(moved.y.abs()),
            (false, _) => moved.x.abs(),
        };
        let Some(drag) = &mut self.tab_drag else {
            return;
        };
        drag.is_out = is_out;
        drag.is_moving |= along > DRAG_START * scale as f32;
        if !drag.is_moving || is_out {
            return;
        }
        if self.tabs.index_of(tab).is_none() {
            self.tab_drag = None;
            return;
        }
        self.put_under_mouse(tab, cursor);
    }

    /// The place in the row or the list of tabs that is at a point on the window.
    pub(super) fn place_under(&self, cursor: DevicePoint) -> usize {
        let scale = self.window.scale_factor();
        match &self.side {
            Some(side) => {
                let top = f64::from(self.tabs.strip_height());
                let y = (f64::from(cursor.y) - top) / scale;
                side.tab_place(f64::from(cursor.x) / scale, y)
            }
            None => self.with_view(|view, _| view.tab_place(f64::from(cursor.x) / scale)),
        }
    }

    pub(super) fn put_under_mouse(&mut self, tab: TabId, cursor: DevicePoint) {
        let to = self.place_under(cursor);
        if let Some(from) = self.tabs.index_of(tab)
            && from != to
        {
            self.tabs.move_tab(from, to);
        }
    }

    /// The button of the mouse is up.
    pub(super) fn release_tab(&mut self) {
        let Some(drag) = self.tab_drag.take() else {
            return;
        };
        if drag.is_out {
            self.shared.wish(Wish::MoveTab {
                tab: drag.tab,
                from: self.id,
                to: None,
            });
        } else if let Some(page) = self.tabs.webview_of(drag.tab) {
            self.shared.extensions.tab_dropped(page, drag.from);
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
            rows.push(if self.tabs.is_pinned(index) {
                action("Unpin", TabAction::Pin(false), true)
            } else {
                action("Pin", TabAction::Pin(true), has_url)
            });
            rows.push(action("Change color", TabAction::Color, true));
            if let Some(group) = self.tabs.group_at(index) {
                let label = match short(&group.title) {
                    title if title.is_empty() => "Remove from group".to_owned(),
                    title => format!("Remove from group “{title}”"),
                };
                rows.push(Row::new(&label, Choice::Tab(TabAction::LeaveGroup, tab)));
            }
            rows.push(Row::separator());
            rows.push(action("Move to new window", TabAction::MoveTo(None), count > 1));
            let others = self.shared.windows.list().into_iter();
            for (id, tabs) in others.filter(|(id, _)| *id != self.id).take(MOST_WINDOWS) {
                let label = format!("Move to window with “{}”", short(&tabs.title()));
                let choice = Choice::Tab(TabAction::MoveTo(Some(id)), tab);
                rows.push(Row::new(&label, choice));
            }
            rows.push(Row::separator());
            rows.push(action("Close (Ctrl+W)", TabAction::Close, true));
            // Pinned tabs stay.
            let pinned = self.tabs.pinned_count();
            let has_others = (pinned..count).any(|other| other != index);
            rows.push(action("Close others", TabAction::CloseOthers, has_others));
            let has_right = pinned.max(index + 1) < count;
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
                    let is_pinned = self.tabs.is_pinned(index);
                    self.tabs.open(Some(url), true);
                    self.tabs.set_pinned(self.tabs.count() - 1, is_pinned);
                    self.tabs.move_tab(self.tabs.active_index(), index + 1);
                }
            }
            TabAction::Pin(is_pinned) => self.tabs.set_pinned(index, is_pinned),
            TabAction::Color => self.tabs.change_color(index),
            TabAction::LeaveGroup => self.tabs.leave_group(index),
            TabAction::Close => self.tabs.close(index),
            TabAction::CloseOthers => {
                self.tabs.activate(index);
                self.close_from(index + 1);
                for other in (self.tabs.pinned_count()..index).rev() {
                    self.tabs.close(other);
                }
            }
            TabAction::MoveTo(to) => {
                if let Some(tab) = tab {
                    self.shared.wish(Wish::MoveTab {
                        tab,
                        from: self.id,
                        to,
                    });
                }
            }
            TabAction::CloseRight => self.close_from(index + 1),
        }
    }

    /// Closes a tab and all after it, except for pinned ones.
    fn close_from(&mut self, first: usize) {
        let first = first.max(self.tabs.pinned_count());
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
            self.reopen_session(false);
        }
    }

    /// Opens the tabs of the last time. If they stay `asleep`, not even the one that was in front loads.
    pub(super) fn reopen_session(&mut self, asleep: bool) {
        if self.usage_note.is_none() {
            self.notice = None;
        }
        self.has_last_session = false;
        let last = self
            .session
            .as_ref()
            .and_then(|session| session.take_last());
        if let Some(last) = last {
            self.open_saved(if asleep { last.asleep() } else { last });
        }
        self.window.request_redraw();
    }

    /// Only the tab that was in front loads now, and the others when they are looked at. If they stay
    /// asleep, the one that is in front now remains there.
    pub(super) fn open_saved(&mut self, saved: Saved) {
        // The empty one that the browser has started with.
        let index = self.tabs.active_index();
        let is_unused = self.tabs.count() == self.tabs.pinned_count() + 1
            && !self.tabs.is_pinned(index)
            && self.tabs.url().is_none();
        let unused = self.tabs.id_at(index).filter(|_| is_unused);
        let active = saved.active.min(saved.tabs.len() - 1);
        let ids: Vec<_> = (saved.tabs.into_iter())
            .map(|tab| self.tabs.open_later(tab))
            .collect();
        if !saved.stays_asleep
            && let Some(index) = self.tabs.index_of(ids[active])
        {
            self.tabs.activate(index);
        }
        if !saved.stays_asleep
            && let Some(unused) = unused.and_then(|unused| self.tabs.index_of(unused))
        {
            self.tabs.close(unused);
        }
        self.find_pinned_icons();
        for other in saved.others {
            self.open_saved_window(other);
        }
    }

    /// Opens the pinned tabs of the last time. Their pages load when they are looked at, so this is
    /// safe after a crash too, and costs no memory.
    pub(super) fn open_pinned(&mut self) {
        let pinned = self.session.as_mut().map(Session::pinned);
        for tab in pinned.unwrap_or_default() {
            self.tabs.open_later(tab);
        }
        self.find_pinned_icons();
    }

    /// After a crash the tabs do not come back by themselves, because one of them may be why.
    pub(super) fn offer_session(&mut self) {
        let room = self.room();
        self.notice = Some(Notice::new(
            self.context.clone(),
            "Sanderling was not closed properly.",
            &["Reopen tabs", "Report it…"],
            &mut self.fonts,
            room,
        ));
    }

    /// The key for the files is not to be had, which usually means that nobody has typed the password
    /// of the keyring.
    pub(super) fn say_locked(&mut self) {
        let text = if cfg!(target_os = "linux") {
            "The keyring is locked. You are signed out everywhere until you unlock it and restart."
        } else {
            "The system does not give out the key for your data. You are signed out until it does."
        };
        self.say_about_key(text);
    }

    /// The key is gone for good, such as after the keyring was deleted.
    pub(super) fn say_key_lost(&mut self) {
        self.say_about_key(
            "Your system lost the key for your data. Sign-ins, site data and history are gone.",
        );
    }

    fn say_about_key(&mut self, text: &str) {
        let room = self.room();
        let (context, fonts) = (self.context.clone(), &mut self.fonts);
        self.notice = Some(Notice::new(context, text, &["OK"], fonts, room));
        self.is_note_on_key = true;
    }

    pub(super) fn tab_target(target: Target) -> Option<usize> {
        match target {
            Target::Tab(index) | Target::CloseTab(index) => Some(index),
            _ => None,
        }
    }
}

/// The start of a title, for a menu.
fn short(title: &str) -> String {
    const LONGEST: usize = 28;
    match title.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", title[..end].trim_end()),
        None => title.to_owned(),
    }
}
