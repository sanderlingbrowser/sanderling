//! Tabs that go from one window to another: dragged there, pulled out into a window of their own,
//! or sent by the menu. Their pages go on meanwhile.
//!
//! Which window gets the movements of the mouse during that differs between systems, and the one it
//! was pressed in may close. So once a tab has left its row, the system is asked again and again
//! where the mouse is and whether its button is still down.

use std::time::{Duration, Instant};

use servo::{AuthenticationRequest, DevicePoint, WebViewId};
use vello_cpu::kurbo::Rect;
use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, MouseButton, TouchPhase, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};

use super::windows::Shared;
use super::{App, Browser};
use crate::on_screen;
use crate::strip;
use crate::tabs::TabId;

/// How often to look where the mouse is.
const EVERY: Duration = Duration::from_millis(8);
/// How far from the row of tabs the mouse pulls one out, before scaling.
const SLACK: f64 = 16.0;

/// A tab on its way with the mouse.
#[derive(Clone, Copy)]
pub struct Travel {
    tab: TabId,
    /// The window that it is in now.
    window: u64,
    /// Whether that is a window of its own, which goes with the mouse.
    is_alone: bool,
    /// Whether an event has said that the button is up.
    is_let_go: bool,
    /// Where on the tab the mouse holds it, before scaling.
    grip: (f64, f64),
    /// The window and the place there where it was, and where that window was, for Escape.
    from: (u64, usize),
    position: Option<PhysicalPosition<i32>>,
}

impl Browser {
    /// Whether a place on the window is on the row or the list of its tabs, or that close to it.
    fn is_on_tabs(&self, cursor: DevicePoint, slack: f64) -> bool {
        if self.tabs.is_fullscreen.get() {
            return false;
        }
        let scale = self.window.scale_factor();
        let size = self.window.inner_size();
        let place = match &self.side {
            Some(_) => Rect::new(
                0.0,
                f64::from(self.tabs.strip_height()),
                f64::from(self.tabs.side_width()),
                f64::from(size.height),
            ),
            None => Rect::new(0.0, 0.0, f64::from(size.width), strip::TABS_HEIGHT * scale),
        };
        let place = place.inflate(slack * scale, slack * scale);
        place.contains((f64::from(cursor.x), f64::from(cursor.y)))
    }

    /// Where a tab is on the window.
    fn tab_area(&self, index: usize) -> Option<Rect> {
        let scale = self.window.scale_factor();
        let (area, top) = match &self.side {
            Some(side) => (side.tab_area(index), f64::from(self.tabs.strip_height())),
            None => (self.with_view(|view, _| view.tab_area(index))?, 0.0),
        };
        Some(Rect::new(
            area.x0 * scale,
            area.y0 * scale + top,
            area.x1 * scale,
            area.y1 * scale + top,
        ))
    }

    /// Whether the mouse has pulled a tab out of its row, or takes the whole window along because
    /// there is no other tab.
    pub(super) fn is_pulled_out(&self, start: DevicePoint, has_moved: bool) -> bool {
        let is_only = self.tabs.count() == 1;
        // A window that fills the screen should not leave it by accident.
        if is_only && !self.window.is_maximized() {
            return has_moved;
        }
        // Holding it at the edge of the row must not be enough.
        let is_far = (self.cursor - start).length() > (SLACK * self.window.scale_factor()) as f32;
        is_far && !self.is_on_tabs(self.cursor, SLACK)
    }

    /// Where on a tab the mouse is, before scaling.
    pub(super) fn grip(&self, index: usize) -> (f64, f64) {
        let scale = self.window.scale_factor();
        let area = self.tab_area(index).unwrap_or_default();
        let (x, y) = (f64::from(self.cursor.x), f64::from(self.cursor.y));
        ((x - area.x0) / scale, (y - area.y0) / scale)
    }

    /// Lets the tab go with the mouse from now on, which holds it at `grip`. Its place was `from`
    /// when the mouse took it. Returns false if the system does not say where windows and the mouse
    /// are.
    pub(super) fn start_travel(&mut self, tab: TabId, grip: (f64, f64), from: usize) -> bool {
        if on_screen::pointer(&self.window).is_none() {
            return false;
        }
        // Forgets an Escape from before.
        on_screen::is_escape_pressed();
        self.shared.travelling.replace(Some(Travel {
            tab,
            window: self.id,
            is_alone: false,
            is_let_go: false,
            grip,
            from: (self.id, from),
            position: self.window.outer_position().ok(),
        }));
        // The other windows get nothing of this, and this one may not hear when the button is up.
        self.pressed = None;
        self.tab_press = None;
        self.close_popup();
        self.close_lists();
        true
    }

    /// Moves the window so that the mouse holds its tab.
    fn follow(&self, travel: &Travel, pointer: PhysicalPosition<i32>) {
        let window = &self.window;
        if window.is_maximized() {
            window.set_maximized(false);
        }
        let Some(area) = (self.tabs.index_of(travel.tab)).and_then(|index| self.tab_area(index))
        else {
            return;
        };
        let scale = window.scale_factor();
        let x = area.x0 + (travel.grip.0 * scale).clamp(0.0, area.width());
        let y = area.y0 + (travel.grip.1 * scale).clamp(0.0, area.height());
        let outer = window.outer_position().unwrap_or_default();
        let inner = window.inner_position().unwrap_or(outer);
        let position = PhysicalPosition::new(
            pointer.x - x.round() as i32 - (inner.x - outer.x),
            pointer.y - y.round() as i32 - (inner.y - outer.y),
        );
        if position != outer {
            window.set_outer_position(position);
        }
    }

    /// Closes what belongs to a page that goes to another window. Returns the questions of its
    /// servers for a password, which it still waits for there.
    fn page_leaves(&mut self, page: WebViewId) -> Vec<(WebViewId, AuthenticationRequest)> {
        self.overlays.retain(|overlay| overlay.page != Some(page));
        self.tabs.cancel_passkeys_of(page);
        self.close_find_bar();
        let mut requests = Vec::new();
        for window in std::mem::take(&mut self.password_windows) {
            match window.page == page {
                true => requests.extend(window.into_request().map(|request| (page, request))),
                false => self.password_windows.push(window),
            }
        }
        let new = self.tabs.sign_in_requests.take();
        let (its, others) = new.into_iter().partition(|(other, _)| *other == page);
        self.tabs.sign_in_requests.replace(others);
        requests.extend::<Vec<_>>(its);
        requests
    }
}

impl App {
    fn window_index(&self, id: u64) -> Option<usize> {
        self.windows.iter().position(|window| window.id == id)
    }

    /// Whether an event is not for the window that gets it, because a tab is under way.
    pub(super) fn travel_takes(&mut self, event: &WindowEvent) -> bool {
        let Some(shared) = self.shared.clone() else {
            return false;
        };
        if shared.travelling.borrow().is_none() {
            return false;
        }
        match event {
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed
                    && event.logical_key == Key::Named(NamedKey::Escape)
                {
                    self.cancel_travel(&shared);
                }
                true
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => {
                if let Some(travel) = shared.travelling.borrow_mut().as_mut() {
                    travel.is_let_go = true;
                }
                true
            }
            WindowEvent::Touch(touch) => {
                if matches!(touch.phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                    if let Some(travel) = shared.travelling.borrow_mut().as_mut() {
                        travel.is_let_go = true;
                    }
                    for browser in &mut self.windows {
                        browser.forget_fingers();
                    }
                }
                true
            }
            WindowEvent::CursorMoved { .. }
            | WindowEvent::CursorLeft { .. }
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. } => true,
            _ => false,
        }
    }

    /// Goes on with the tab that the mouse takes along. Returns when to come again.
    pub(super) fn travel(
        &mut self,
        event_loop: &ActiveEventLoop,
        shared: &Shared,
    ) -> Option<Instant> {
        if shared.travelling.borrow().is_none() {
            return None;
        }
        if on_screen::is_escape_pressed() {
            // Windows does not always give the keyboard to a window that has just opened.
            self.cancel_travel(shared);
            return None;
        }
        let mut travel = shared.travelling.take()?;
        let mut index = self.window_index(travel.window)?;
        let window = &self.windows[index];
        window.tabs.index_of(travel.tab)?;
        let (pointer, is_down) = on_screen::pointer(&window.window)?;
        // After a pause it can be down again already, for something else.
        let is_down = is_down && !travel.is_let_go;
        if !travel.is_alone {
            let cursor = on_screen::mouse(&window.window)?;
            if window.tabs.count() == 1 {
                // The window goes along at once, not only when the mouse has left the row.
                travel.is_alone = true;
            } else if window.is_on_tabs(cursor, SLACK) {
                self.windows[index].put_under_mouse(travel.tab, cursor);
            } else if is_down {
                index = self.pull_out(event_loop, shared, &mut travel, index, pointer)?;
            }
        }
        if travel.is_alone {
            match self.tabs_under_mouse(index) {
                Some((to, cursor)) => {
                    let place = self.windows[to].place_under(cursor);
                    travel.tab = self.hand_over(shared, index, travel.tab, to, place)?;
                    travel.window = self.windows[to].id;
                    travel.is_alone = false;
                    index = to;
                    self.windows[index].come_to_front(event_loop);
                    self.front = Some(travel.window);
                    self.windows[index].put_under_mouse(travel.tab, cursor);
                }
                None => self.windows[index].follow(&travel, pointer),
            }
        }
        if is_down {
            shared.travelling.replace(Some(travel));
            return Some(Instant::now() + EVERY);
        }
        let window = &mut self.windows[index];
        if let Some(cursor) = on_screen::mouse(&window.window) {
            window.mouse_moved(PhysicalPosition::new(cursor.x.into(), cursor.y.into()));
        }
        None
    }

    /// Opens a window for the tab. Returns its index.
    fn pull_out(
        &mut self,
        event_loop: &ActiveEventLoop,
        shared: &Shared,
        travel: &mut Travel,
        from: usize,
        pointer: PhysicalPosition<i32>,
    ) -> Option<usize> {
        let window = &self.windows[from];
        let scale = window.window.scale_factor();
        let mut start = window.start(None, None);
        if let Some(origin) = &mut start.from {
            // About there. It is known better once the window has its tab.
            origin.position = Some(PhysicalPosition::new(
                pointer.x - (travel.grip.0 * scale) as i32,
                pointer.y - (travel.grip.1 * scale) as i32,
            ));
            origin.is_maximized = false;
        }
        let to = self.open_for_tab(event_loop, start)?;
        travel.tab = self.hand_over(shared, from, travel.tab, to, 0)?;
        travel.window = self.windows[to].id;
        travel.is_alone = true;
        Some(to)
    }

    fn open_for_tab(
        &mut self,
        event_loop: &ActiveEventLoop,
        mut start: super::Start,
    ) -> Option<usize> {
        let count = self.windows.len();
        start.is_for_tab = true;
        self.open_window(event_loop, start);
        (self.windows.len() > count).then_some(count)
    }

    /// The window whose tabs are under the mouse, other than the one that goes with it, and where
    /// the mouse is on it.
    fn tabs_under_mouse(&self, held: usize) -> Option<(usize, DevicePoint)> {
        let held_window = &self.windows[held].window;
        let mut others = self.windows.iter().enumerate();
        others.find_map(|(index, window)| {
            if index == held || window.is_closing || window.window.is_minimized() == Some(true) {
                return None;
            }
            let cursor = on_screen::mouse(&window.window)?;
            let is_there = window.is_on_tabs(cursor, 0.0)
                && on_screen::is_uppermost(&window.window, held_window);
            is_there.then_some((index, cursor))
        })
    }

    /// Puts a tab into another window. Returns what it is called there. A window without tabs closes
    /// soon after.
    fn hand_over(
        &mut self,
        shared: &Shared,
        from: usize,
        tab: TabId,
        to: usize,
        place: usize,
    ) -> Option<TabId> {
        let source = &mut self.windows[from];
        let old = (source.id, source.tabs.index_of(tab)?);
        let page = source.tabs.webview_of(tab);
        let captures = page.map_or(Vec::new(), |page| source.captures_leave(page));
        let wishes = page.map_or(Vec::new(), |page| source.wishes_leave(page));
        let requests = page.map_or(Vec::new(), |page| source.page_leaves(page));
        let taken = source.tabs.take_tab(tab)?;
        let source = source.tabs.clone();
        let target = &mut self.windows[to];
        let tab = target.tabs.put_tab(place, taken)?;
        target.tabs.sign_in_requests.borrow_mut().extend(requests);
        target.tabs.capture_requests.borrow_mut().extend(captures);
        target.tabs.permission_wishes.borrow_mut().extend(wishes);
        shared.windows.set_current(target.id);
        if source.count() == 0 {
            source.hand_closed_to(&target.tabs);
        }
        if let (Some(page), Some(index)) = (page, target.tabs.index_of(tab)) {
            (shared.extensions).tab_moved(page, old, (target.id, index));
        }
        Some(tab)
    }

    /// What the menu of a tab asks for. None is a new window.
    pub(super) fn move_tab(
        &mut self,
        event_loop: &ActiveEventLoop,
        shared: &Shared,
        tab: TabId,
        from: u64,
        to: Option<u64>,
    ) {
        let Some(from) = self.window_index(from) else {
            return;
        };
        let source = &self.windows[from];
        if source.tabs.index_of(tab).is_none() {
            return;
        }
        let to = match to {
            Some(to) => self.window_index(to),
            None => self.open_for_tab(event_loop, source.start(None, None)),
        };
        let Some(to) = to.filter(|to| *to != from) else {
            return;
        };
        let place = self.windows[to].tabs.count();
        self.hand_over(shared, from, tab, to, place);
        self.windows[to].come_to_front(event_loop);
        self.front = Some(self.windows[to].id);
    }

    /// Puts everything back to where it was.
    fn cancel_travel(&mut self, shared: &Shared) {
        let Some(travel) = shared.travelling.take() else {
            return;
        };
        let (Some(now), Some(before)) = (
            self.window_index(travel.window),
            self.window_index(travel.from.0),
        ) else {
            return;
        };
        if now != before {
            self.hand_over(shared, now, travel.tab, before, travel.from.1);
            self.windows[before].window.focus_window();
            self.front = Some(travel.from.0);
        } else if travel.is_alone {
            if let Some(position) = travel.position {
                self.windows[now].window.set_outer_position(position);
            }
        } else if let Some(index) = self.windows[now].tabs.index_of(travel.tab) {
            self.windows[now].tabs.move_tab(index, travel.from.1);
        }
    }
}
