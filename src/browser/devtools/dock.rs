//! What holds the tools: the names at the top, which of them shows, the edge that can be dragged,
//! and picking an element on the page.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use serde_json::{Value, json};
use servo::{DevicePoint, WebView};
use vello_cpu::kurbo::{Point, Rect};
use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};
use winit::window::CursorIcon;

use super::ui::{BAR, Context, HOVER, Hits, INK, MINT, MUTED, Paint, RULE, SMALL, Tool};
use super::{Panel, debugger, elements, network, performance, storage};
use crate::browser::{Browser, DOUBLE_CLICK};
use crate::inspect::{Answer, Client};
use crate::strip;
use crate::tabs::Tabs;

/// The height of the names.
pub(super) const HEAD: f64 = 40.;
/// The height of the line at the bottom.
pub(super) const STATUS: f64 = 24.;
/// How close to the edge the mouse has to be to drag it.
const EDGE: f64 = 5.;
const NARROWEST: f64 = 320.;
/// How many frames in frames are looked into for what is under the mouse.
const MOST_FRAMES: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Front {
    Console,
    Chat,
    /// By its place in `Panel::tools`.
    Tool(usize),
}

pub(super) const ELEMENTS: usize = 0;
const NAMES: [(&str, Front); 7] = [
    ("Elements", Front::Tool(ELEMENTS)),
    ("Console", Front::Console),
    ("Network", Front::Tool(1)),
    ("Storage", Front::Tool(2)),
    ("Debugger", Front::Tool(3)),
    ("Performance", Front::Tool(4)),
    ("Local AI", Front::Chat),
];

pub(super) struct Entry {
    tool: Box<dyn Tool>,
    /// Whether it has seen the page that shows.
    is_current: bool,
}

pub(super) fn tools() -> [Entry; 5] {
    let tools: [Box<dyn Tool>; 5] = [
        Box::new(elements::Elements::new()),
        Box::new(network::Network::new()),
        Box::new(storage::Storage::new()),
        Box::new(debugger::Debugger::default()),
        Box::new(performance::Performance::default()),
    ];
    tools.map(|tool| Entry { tool, is_current: false })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum HeadHit {
    Name(Front),
    More,
    Close,
}

/// The last press in the dock, for double clicks.
#[derive(Clone, Copy, Debug)]
pub(super) struct Press {
    at: Instant,
    point: Point,
    clicks: u32,
}

type Found = Rc<RefCell<Option<Answer>>>;

/// An element is being looked for while the dock is closed, as opening it moves the page.
pub(in crate::browser) struct Inspection {
    generation: u64,
    client: Client,
    found: Found,
}

/// Looks for what is at a place of the page, also in frames.
fn find_node(tabs: Rc<Tabs>, page: WebView, params: Value, depth: u32, done: Box<dyn FnOnce(Answer)>) {
    let next = (tabs.clone(), page.clone());
    tabs.inspector.call(page.id(), "DOM.getNodeForLocation", params, move |answer| {
        let inside = answer.as_ref().ok().map(|value| &value["inside"]).filter(|it| it.is_object());
        match inside.cloned() {
            Some(inside) if depth < MOST_FRAMES => {
                let (tabs, page) = next;
                let around = answer.clone();
                // The frame itself is an answer too, if nothing can be asked in it.
                let done = move |inner: Answer| {
                    let id = around.as_ref().ok().map(|value| value["nodeId"].clone());
                    done(match inner {
                        Ok(mut inner) => {
                            let mut frames = vec![id.unwrap_or_default()];
                            frames.extend(inner["around"].as_array().into_iter().flatten().cloned());
                            inner["around"] = frames.into();
                            Ok(inner)
                        }
                        Err(_) => around,
                    });
                };
                find_node(tabs, page, inside, depth + 1, Box::new(done));
            }
            _ => done(answer),
        }
    });
}

/// The node that was found, after the frames around it.
fn nodes_in(answer: Answer) -> Option<Vec<u64>> {
    let answer = answer.ok()?;
    let around = answer["around"].as_array().into_iter().flatten();
    around.chain([&answer["nodeId"]]).map(Value::as_u64).collect()
}

impl Panel {
    pub(super) fn front_tool(&self) -> Option<&dyn Tool> {
        match self.front {
            Front::Tool(index) => Some(&*self.tools[index].tool),
            _ => None,
        }
    }

    /// The names of the tools and the other buttons at the top, as they were last drawn, each with a
    /// number of its own from 1. True or false for a tool: whether it shows.
    pub(super) fn head_parts(&self) -> Vec<(usize, Option<bool>, &'static str, Rect)> {
        let part = |(place, hit): &(Rect, HeadHit)| match hit {
            HeadHit::Name(front) => {
                let index = NAMES.iter().position(|(_, which)| which == front)?;
                Some((index + 1, Some(*front == self.front), NAMES[index].0, *place))
            }
            HeadHit::More => Some((NAMES.len() + 1, None, "More tools", *place)),
            HeadHit::Close => Some((NAMES.len() + 2, None, "Close developer tools", *place)),
        };
        self.head_hits.all().iter().filter_map(part).collect()
    }

    /// The name of the tool that shows, and where it is. None for the console and the chat.
    pub(super) fn front_part(&self) -> Option<(&'static str, Rect)> {
        let Front::Tool(_) = self.front else { return None };
        let (name, _) = NAMES.iter().find(|(_, which)| *which == self.front)?;
        let width = f64::from(self.geometry.0) / self.geometry.2.max(0.1);
        Some((name, Rect::new(1., HEAD, width.max(1.), (self.height() - STATUS).max(HEAD))))
    }

    /// Draws the names of the tools. Those that have no room are in a list.
    pub(super) fn draw_head(g: &mut Paint, hits: &mut Hits<HeadHit>, front: Front, w: f64) -> Vec<(&'static str, Front)> {
        hits.clear();
        g.block(0., 0., w, HEAD, BAR);
        g.block(0., HEAD - 1., w, 1., RULE);
        let widths = NAMES.map(|(name, _)| g.width(name, 12.5) + 16.);
        let is_all = widths.iter().sum::<f64>() + 4. <= w - 34.;
        let room = w - 38. - if is_all { 0. } else { 30. };
        let chosen = NAMES.iter().position(|(_, which)| *which == front).unwrap_or_default();
        let (mut x, mut rest) = (4., Vec::new());
        for (index, (name, which)) in NAMES.into_iter().enumerate() {
            // The one that shows always has a place.
            let kept = if index < chosen { widths[chosen] } else { 0. };
            if !is_all && x + widths[index] + kept > room {
                rest.push((name, which));
                continue;
            }
            let is_front = which == front;
            let place = Rect::new(x, 0., x + widths[index], HEAD);
            g.label(name, x + 8., 25., 12.5, if is_front { INK } else { MUTED });
            if is_front {
                g.block(x + 6., HEAD - 2., widths[index] - 12., 2., MINT);
            }
            hits.add(place, HeadHit::Name(which));
            x = place.x1;
        }
        if !rest.is_empty() {
            let center = Point::new(x + 14., 20.);
            g.lines(center, &[&[(-5., -4.), (-1., 0.), (-5., 4.)], &[(1., -4.), (5., 0.), (1., 4.)]], INK);
            hits.add(Rect::new(x, 0., x + 28., HEAD), HeadHit::More);
        }
        g.lines(Point::new(w - 20., 20.), strip::CROSS, MUTED);
        hits.add(Rect::new(w - 38., 0., w, HEAD), HeadHit::Close);
        rest
    }

    /// The list of the tools that have no room at the top.
    pub(super) fn draw_more(g: &mut Paint, hits: &mut Hits<HeadHit>, rest: &[(&str, Front)], w: f64, hover: Option<Point>) {
        let height = 26.;
        let area = Rect::new(w - 176., HEAD + 2., w - 8., HEAD + 10. + rest.len() as f64 * height);
        g.round(area, 7., RULE);
        g.round(area.inset(-1.), 6., BAR);
        for (index, (name, which)) in rest.iter().enumerate() {
            let y = area.y0 + 4. + index as f64 * height;
            let place = Rect::new(area.x0 + 4., y, area.x1 - 4., y + height);
            if hover.is_some_and(|hover| place.contains(hover)) {
                g.round(place, 4., HOVER);
            }
            g.label(name, place.x0 + 10., y + 17., 12.5, INK);
            hits.add(place, HeadHit::Name(*which));
        }
    }

    /// Draws the tool that shows. Returns whether that is one.
    pub(super) fn draw_tool(tools: &mut [Entry], front: Front, g: &mut Paint, w: f64, h: f64, host: &str) -> bool {
        let Front::Tool(index) = front else { return false };
        let tool = &mut tools[index].tool;
        let area = Rect::new(1., HEAD, w, (h - STATUS).max(HEAD));
        g.canvas.clip(strip::scaled(area, g.scale));
        tool.draw(g, area);
        g.canvas.unclip();
        g.block(0., h - STATUS, w, STATUS, BAR);
        g.block(0., h - STATUS, w, 1., if g.is_focused { MINT } else { RULE });
        let line = Rect::new(12., h - STATUS, w - 12., h);
        match tool.status() {
            Some(status) => g.cell(&status, line, SMALL, INK),
            None => {
                let end = g.cell(host, Rect { x1: w - 50., ..line }, SMALL, MUTED);
                g.label("F12", (w - 36.).max(end), h - 8., SMALL, MUTED)
            }
        };
        true
    }
}

impl Browser {
    /// Runs something with a tool, if the dock is open.
    pub(super) fn with_tool<T>(&mut self, index: usize, run: impl FnOnce(&mut dyn Tool, &Context) -> T) -> Option<T> {
        let page = self.tabs.page();
        let panel = self.devtools.as_mut()?;
        let context = Context {
            inspector: &self.tabs.inspector,
            page: page.as_ref(),
            modifiers: self.modifiers,
            clicks: panel.last_press.map_or(1, |press| press.clicks),
            window: &self.window,
        };
        Some(run(&mut *panel.tools[index].tool, &context))
    }

    fn with_front<T>(&mut self, run: impl FnOnce(&mut dyn Tool, &Context) -> T) -> Option<T> {
        match self.devtools.as_ref()?.front {
            Front::Tool(index) => self.with_tool(index, run),
            _ => None,
        }
    }

    pub(super) fn bring_to_front(&mut self, front: Front) {
        let Some(panel) = &mut self.devtools else { return };
        panel.shows_more = false;
        panel.dirty = true;
        if panel.front == front {
            return;
        }
        let is_picking_on = front == Front::Tool(ELEMENTS);
        if !is_picking_on {
            self.stop_picking();
        }
        self.with_front(|tool, context| {
            tool.blur(context);
            tool.hidden(context);
        });
        self.devtools.as_mut().unwrap().front = front;
        self.show_front();
        self.window.request_redraw();
    }

    /// Tells the tool at the front that it shows.
    fn show_front(&mut self) {
        let Some(panel) = &mut self.devtools else { return };
        if let Front::Tool(index) = panel.front {
            let is_current = std::mem::replace(&mut panel.tools[index].is_current, true);
            self.with_tool(index, |tool, context| {
                if is_current { tool.shown(context) } else { tool.page_changed(context) }
            });
        }
    }

    /// Looks at the page that shows now.
    pub(super) fn follow_page(&mut self) {
        let page = self.tabs.page();
        let Some(panel) = &mut self.devtools else { return };
        let is_same = panel.client.as_ref().map(Client::tab) == page.as_ref().map(WebView::id);
        if is_same {
            return;
        }
        panel.dirty = true;
        panel.picking = false;
        panel.client = page.map(|page| self.tabs.inspector.watch(&page));
        for entry in &mut panel.tools {
            entry.is_current = false;
        }
        // The requests of a page are of use also to those who look at them only later.
        self.with_tool(1, |tool, context| tool.page_changed(context));
        self.show_front();
        self.tabs.inspector.tidy_up();
    }

    /// Passes on what the page has said. Called in each turn of the event loop.
    pub(super) fn update_tools(&mut self) {
        self.follow_page();
        let Some(panel) = &mut self.devtools else { return };
        let events = panel.client.as_ref().map(Client::take_events).unwrap_or_default();
        for event in &events {
            for index in 0..5 {
                let panel = self.devtools.as_mut().unwrap();
                if event.method == "DOM.documentUpdated" && panel.front != Front::Tool(index) {
                    panel.tools[index].is_current = false;
                }
                self.with_tool(index, |tool, context| tool.event(event, context));
            }
        }
        let wants_pick = self.with_front(|tool, context| {
            tool.update(context);
            tool.takes_pick()
        });
        if wants_pick == Some(true) {
            let is_picking = self.devtools.as_ref().is_some_and(|panel| panel.picking);
            if is_picking { self.stop_picking() } else { self.start_picking() }
        }
        self.take_picked();
        let panel = self.devtools.as_ref();
        if panel.and_then(|panel| panel.front_tool()).is_some_and(|tool| tool.is_dirty()) {
            self.window.request_redraw();
        }
    }

    // Picking

    pub(super) fn start_picking(&mut self) {
        self.bring_to_front(Front::Tool(ELEMENTS));
        let Some(panel) = &mut self.devtools else { return };
        panel.picking = panel.client.is_some();
        let is_picking = panel.picking;
        self.with_tool(ELEMENTS, |tool, _| tool.set_picking(is_picking));
        self.window.request_redraw();
    }

    pub(super) fn stop_picking(&mut self) {
        let Some(panel) = &mut self.devtools else { return };
        if !std::mem::take(&mut panel.picking) {
            return;
        }
        panel.dirty = true;
        self.with_tool(ELEMENTS, |tool, context| {
            tool.set_picking(false);
            tool.highlight(None, context);
        });
        self.window.request_redraw();
    }

    fn page_place(&self, point: DevicePoint) -> Value {
        let scale = self.window.page_scale() * f64::from(self.tabs.zoom.get());
        json!({ "x": f64::from(point.x) / scale, "y": f64::from(point.y) / scale })
    }

    /// Shows an element of the page in the inspector, which opens if it has to.
    pub(in crate::browser) fn inspect_at(&mut self, point: DevicePoint) {
        let Some(page) = self.tabs.page() else { return };
        let place = self.page_place(point);
        self.close_find_bar();
        if self.is_address_focused {
            self.focus_address(false);
        }
        page.set_focused(false);
        self.stop_picking();
        if self.devtools.is_some() {
            self.bring_to_front(Front::Tool(ELEMENTS));
            let panel = self.devtools.as_mut().unwrap();
            panel.focused = true;
            panel.dirty = true;
        }
        let found = Found::default();
        self.pending_inspection = Some(Inspection {
            generation: self.tabs.document_generation.get(),
            // Resolved against the page as it is. Docking first could move the target.
            client: self.tabs.inspector.watch(&page),
            found: found.clone(),
        });
        let waker = self.waker.clone();
        let done = move |answer| {
            found.replace(Some(answer));
            servo::EventLoopWaker::wake(&waker);
        };
        find_node(self.tabs.clone(), page, place, 0, Box::new(done));
        self.window.request_redraw();
    }

    pub(in crate::browser) fn finish_inspection(&mut self, is_switched: bool) {
        let Some(wanted) = &self.pending_inspection else { return };
        if is_switched || wanted.generation != self.tabs.document_generation.get() {
            self.pending_inspection = None;
            return;
        }
        let Some(answer) = wanted.found.take() else { return };
        // It goes on watching until the dock does.
        let Some(Inspection { client, .. }) = self.pending_inspection.take() else { return };
        if self.devtools.is_none() {
            self.toggle_devtools();
            self.bring_to_front(Front::Tool(ELEMENTS));
        }
        drop(client);
        if let Some(nodes) = nodes_in(answer) {
            self.with_tool(ELEMENTS, |tool, context| tool.choose_node(nodes, context));
        }
    }

    /// Shows what is under the mouse while an element is being picked.
    fn point_at_element(&mut self) {
        let Some(page) = self.tabs.page() else { return };
        let place = self.page_place(self.tabs.on_page(self.cursor));
        let Some(panel) = &mut self.devtools else { return };
        // One question at a time. The mouse can be faster than the page.
        if panel.pointed.is_some() {
            panel.point_again = true;
            return;
        }
        let found = Found::default();
        panel.pointed = Some(found.clone());
        let window = self.window.clone();
        let done = move |answer| {
            found.replace(Some(answer));
            window.request_redraw();
        };
        find_node(self.tabs.clone(), page, place, 0, Box::new(done));
    }

    fn take_picked(&mut self) {
        let Some(panel) = &mut self.devtools else { return };
        let Some(answer) = panel.pointed.as_ref().and_then(|found| found.take()) else { return };
        panel.pointed = None;
        let is_again = std::mem::take(&mut panel.point_again);
        if !panel.picking {
            return;
        }
        if let Some(node) = nodes_in(answer).and_then(|nodes| nodes.last().copied()) {
            self.with_tool(ELEMENTS, |tool, context| tool.highlight(Some(node), context));
        }
        if is_again {
            self.point_at_element();
        }
    }

    // The mouse

    /// Where the mouse is in the dock, in logical pixels.
    fn in_dock(&self) -> Point {
        let room = self.room();
        let left = room.width - f64::from(self.tabs.devtools_width());
        Point::new(
            (f64::from(self.cursor.x) - left) / room.scale,
            (f64::from(self.cursor.y) - room.top) / room.scale,
        )
    }

    pub(in crate::browser) fn is_on_dock_edge(&self) -> bool {
        self.on_devtools() && self.in_dock().x < EDGE
    }

    pub(in crate::browser) fn drag_dock_edge(&mut self) -> bool {
        if !self.devtools.as_ref().is_some_and(|panel| panel.is_resizing) {
            return false;
        }
        let right = self.window.inner_size().width.saturating_sub(self.tabs.panel_width());
        let width = (f64::from(right) - f64::from(self.cursor.x)) / self.window.scale_factor();
        let width = width.max(NARROWEST).round();
        self.settings.devtools_width = Some(width);
        self.tabs.devtools_wanted.set(Some(width));
        self.window.set_cursor(CursorIcon::EwResize);
        self.resized();
        self.window.request_redraw();
        true
    }

    /// The mouse has moved.
    pub(in crate::browser) fn point_at_dock(&mut self) {
        if self.devtools.is_none() {
            return;
        }
        let is_here = self.on_devtools();
        if self.picking_element() && !is_here && self.is_on_page_area() {
            self.point_at_element();
        }
        let place = self.in_dock();
        let panel = self.devtools.as_mut().unwrap();
        let hover = (is_here || panel.is_held).then_some(place);
        if panel.hover.is_none() && hover.is_none() {
            return;
        }
        panel.hover = hover;
        if panel.shows_more {
            panel.dirty = true;
            self.window.request_redraw();
        }
        self.with_front(|tool, context| tool.point(hover, context));
        if self.devtools.as_ref().and_then(|panel| panel.front_tool()).is_some_and(|tool| tool.is_dirty()) {
            self.window.request_redraw();
        }
    }

    pub(in crate::browser) fn release_dock(&mut self) {
        let Some(panel) = &mut self.devtools else { return };
        if std::mem::take(&mut panel.is_resizing) {
            self.save_settings();
        } else if std::mem::take(&mut panel.is_held) {
            self.with_front(|tool, context| tool.release(context));
            self.window.request_redraw();
        }
    }

    pub(in crate::browser) fn scroll_dock(&mut self, x: f64, y: f64) {
        let scale = self.window.scale_factor();
        let place = self.in_dock();
        if self.with_front(|tool, context| tool.scroll(place, (x / scale, y / scale), context)).is_none() {
            self.devtools.as_mut().unwrap().scroll(y);
        }
        self.window.request_redraw();
    }

    /// Returns whether the press was on the names, the edge or a tool.
    pub(super) fn press_dock(&mut self) -> bool {
        let point = self.in_dock();
        let panel = self.devtools.as_mut().unwrap();
        if point.x < EDGE {
            panel.is_resizing = true;
            return true;
        }
        let hit = panel.head_hits.at(point);
        let had_more = std::mem::take(&mut panel.shows_more);
        panel.dirty |= had_more;
        match hit {
            Some(HeadHit::Close) => self.toggle_devtools(),
            Some(HeadHit::Name(front)) => self.bring_to_front(front),
            Some(HeadHit::More) => {
                panel.shows_more = !had_more;
                panel.dirty = true;
            }
            None if had_more || point.y < HEAD => {}
            None => {
                let now = Instant::now();
                let clicks = panel.last_press.filter(|last| {
                    now - last.at < DOUBLE_CLICK && last.point.distance(point) < 5.
                });
                let clicks = clicks.map_or(1, |last| last.clicks + 1);
                panel.last_press = Some(Press { at: now, point, clicks });
                let is_tool = matches!(panel.front, Front::Tool(_));
                panel.is_held = is_tool;
                if is_tool && point.y < panel.height() - STATUS {
                    self.with_front(|tool, context| tool.press(point, context));
                }
                return is_tool;
            }
        }
        true
    }

    // The keyboard

    /// Returns whether a tool shows, which then has had the key.
    pub(super) fn tool_key(&mut self, event: &KeyEvent) -> bool {
        let Some(is_used) = self.with_front(|tool, context| tool.key(event, context)) else {
            return false;
        };
        match event.logical_key {
            Key::Named(NamedKey::Escape) if !is_used => self.toggle_devtools(),
            // To the names of the tools.
            Key::Named(NamedKey::Tab) if !is_used => {
                self.leave_tool(!self.modifiers.shift_key());
            }
            _ => {}
        }
        true
    }

    /// Whether a key that otherwise belongs to the browser is for the tool that shows.
    pub(super) fn is_for_tool(&self, event: &KeyEvent) -> bool {
        let tool = self.devtools.as_ref().and_then(|panel| panel.front_tool());
        tool.is_some_and(|tool| tool.wants_key(event, self.modifiers))
    }

    pub(in crate::browser) fn insert_in_dock(&mut self, text: &str) {
        if self.with_front(|tool, context| tool.insert(text, context)).is_none() {
            self.devtools.as_mut().unwrap().insert(text);
        }
        self.window.request_redraw();
    }

    /// The focus goes to the page or to something else in the window.
    pub(in crate::browser) fn blur_dock(&mut self) {
        let Some(panel) = &mut self.devtools else { return };
        if std::mem::take(&mut panel.focused) {
            panel.dirty = true;
            self.with_front(|tool, context| tool.blur(context));
        }
        self.stop_picking();
    }

    /// The dock is about to close.
    pub(super) fn close_tools(&mut self) {
        self.stop_picking();
        self.with_front(|tool, context| {
            tool.blur(context);
            tool.hidden(context);
        });
    }
}
