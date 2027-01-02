//! What the developer tools are drawn with. Each tool draws itself into its part of the dock, and
//! says while it does so what can be pressed where. All places are in logical pixels of the dock.

use std::rc::Rc;

use servo::WebView;
use vello_cpu::kurbo::{Point, Rect};
use winit::event::KeyEvent;
use winit::keyboard::{Key, ModifiersState, NamedKey};

use crate::canvas::{Canvas, Color};
use crate::inspect::Inspector;
use crate::strip::{self, Colors, draw_field, draw_lines, field_position, scaled};
use crate::text::Fonts;
use crate::text_field::TextField;
use crate::window::Window;

pub(super) const BG: Color = Color::from_rgb8(15, 18, 23);
pub(super) const BAR: Color = Color::from_rgb8(23, 27, 34);
pub(super) const RULE: Color = Color::from_rgb8(43, 50, 60);
pub(super) const HOVER: Color = Color::from_rgb8(29, 35, 44);
pub(super) const CHOSEN: Color = Color::from_rgb8(33, 62, 70);
pub(super) const INK: Color = Color::from_rgb8(228, 234, 241);
pub(super) const MUTED: Color = Color::from_rgb8(152, 165, 181);
pub(super) const MINT: Color = Color::from_rgb8(97, 235, 196);
pub(super) const BLUE: Color = Color::from_rgb8(144, 193, 255);
pub(super) const RED: Color = Color::from_rgb8(255, 126, 116);
pub(super) const GOLD: Color = Color::from_rgb8(247, 199, 119);
pub(super) const VIOLET: Color = Color::from_rgb8(203, 166, 247);

/// The height of a line in lists and trees.
pub(super) const ROW: f64 = 19.;
/// The size of most text.
pub(super) const TEXT: f64 = 13.;
pub(super) const SMALL: f64 = 11.;
/// The height of a bar with buttons at the top of a tool.
pub(super) const TOOLBAR: f64 = 30.;

/// What a tool may use of the browser.
pub(super) struct Context<'a> {
    pub inspector: &'a Inspector,
    pub page: Option<&'a WebView>,
    pub modifiers: ModifiersState,
    /// How often this place was pressed in quick succession: 2 for a double click.
    pub clicks: u32,
    pub window: &'a Rc<Window>,
}

impl Context<'_> {
    /// Asks the page, and draws again once the answer is there.
    pub fn ask(
        &self,
        method: &str,
        params: serde_json::Value,
        done: impl FnOnce(crate::inspect::Answer) + 'static,
    ) {
        let Some(page) = self.page else { return };
        let window = self.window.clone();
        self.inspector.call(page.id(), method, params, move |answer| {
            done(answer);
            window.request_redraw();
        });
    }

    pub fn copy(&self, text: &str) {
        super::super::copy(text);
    }
}

/// One of the tools in the dock. All of its methods but `draw` and `is_dirty` do nothing unless a
/// tool says otherwise.
pub(super) trait Tool {
    /// Draws everything. Remembers what is where for `press`.
    fn draw(&mut self, g: &mut Paint, area: Rect);
    /// Whether something has changed since `draw`. This is asked often.
    fn is_dirty(&self) -> bool;
    /// The tool has come to the front, or there is another page. Everything about the last page is
    /// out of date.
    fn page_changed(&mut self, _: &Context) {}
    /// The tool has come to the front with the page it has seen before.
    fn shown(&mut self, _: &Context) {}
    /// Another tool has come to the front, or the dock closes.
    fn hidden(&mut self, _: &Context) {}
    /// Something has happened in the tab. All tools hear of it, also those that do not show.
    fn event(&mut self, _: &crate::inspect::Event, _: &Context) {}
    fn press(&mut self, _: Point, _: &Context) {}
    /// The mouse has moved, or left with None. Also called while a button is held.
    fn point(&mut self, _: Option<Point>, _: &Context) {}
    fn release(&mut self, _: &Context) {}
    /// `by` is in logical pixels, and positive towards the start.
    fn scroll(&mut self, _: Point, _by: (f64, f64), _: &Context) {}
    /// Returns whether the key was for the tool. Escape closes the dock otherwise.
    fn key(&mut self, _: &KeyEvent, _: &Context) -> bool {
        false
    }
    /// Whether a key that does something in the browser is for the tool, such as Ctrl+F.
    fn wants_key(&self, _: &KeyEvent, _: ModifiersState) -> bool {
        false
    }
    /// Text from an input method.
    fn insert(&mut self, _: &str, _: &Context) {}
    /// The focus has gone elsewhere.
    fn blur(&mut self, _: &Context) {}
    /// Called in each turn of the event loop while the dock is open, before `is_dirty` is asked. For
    /// answers of the page that lead to more questions.
    fn update(&mut self, _: &Context) {}
    /// The user has picked an element on the page. The frames around it come first.
    fn choose_node(&mut self, _: Vec<u64>, _: &Context) {}
    /// Whether the user wants to pick an element on the page now.
    fn takes_pick(&mut self) -> bool {
        false
    }
    /// Shows on the page where a node is, or None of them any more.
    fn highlight(&mut self, _: Option<u64>, _: &Context) {}
    /// Picking has begun or ended.
    fn set_picking(&mut self, _: bool) {}
    /// Something else to show in the dock's status line.
    fn status(&self) -> Option<String> {
        None
    }
}

pub(super) struct Paint<'a> {
    pub canvas: &'a mut Canvas,
    pub fonts: &'a mut Fonts,
    pub scale: f64,
    /// Whether what is typed goes to the dock.
    pub is_focused: bool,
}

impl Paint<'_> {
    pub fn block(&mut self, x: f64, y: f64, w: f64, h: f64, color: Color) {
        self.fill(Rect::new(x, y, x + w, y + h), color);
    }

    pub fn fill(&mut self, place: Rect, color: Color) {
        self.canvas.fill(&scaled(place, self.scale), color);
    }

    pub fn round(&mut self, place: Rect, radius: f64, color: Color) {
        self.canvas.fill(&strip::rounded(place, radius, self.scale), color);
    }

    /// Writes text with its baseline starting at a point. Returns where it ends.
    pub fn label(&mut self, text: &str, x: f64, y: f64, size: f64, color: Color) -> f64 {
        let s = self.scale;
        let size = (size * s) as f32;
        let line = self.fonts.line(text, size);
        self.canvas
            .text(&line, size, ((x * s).round(), (y * s).round()), color);
        x + f64::from(line.width) / s
    }

    pub fn width(&mut self, text: &str, size: f64) -> f64 {
        f64::from(self.fonts.line(text, (size * self.scale) as f32).width) / self.scale
    }

    /// The same as `label` in the middle of a line's height, cut off with `…` where the room ends.
    pub fn cell(&mut self, text: &str, place: Rect, size: f64, color: Color) -> f64 {
        let y = place.center().y + size * 0.36;
        let room = place.width();
        if room < size {
            return place.x0;
        }
        // Shaping a megabyte for a cell would take seconds.
        let most = (room / size * 4.) as usize + 8;
        let short: String = text.chars().take(most).map(|c| if c.is_control() { ' ' } else { c }).collect();
        let is_all = short.len() == text.len();
        if is_all && self.width(&short, size) <= room {
            return self.label(&short, place.x0, y, size, color);
        }
        let line = self.fonts.line(&short, (size * self.scale) as f32);
        let end = ((room - self.width("…", size)).max(0.) * self.scale) as f32;
        let mut cut = line.position(end, short.len());
        if line.x(cut) > end {
            cut = short[..cut].char_indices().next_back().map_or(0, |(start, _)| start);
        }
        self.label(&format!("{}…", &short[..cut]), place.x0, y, size, color)
    }

    pub fn lines(&mut self, center: Point, lines: &[&[(f64, f64)]], color: Color) {
        draw_lines(self.canvas, center, lines, self.scale, color);
    }

    /// The triangle before something that can be opened.
    pub fn arrow(&mut self, center: Point, is_open: bool, color: Color) {
        let shape: &[(f64, f64)] = if is_open {
            &[(-3.5, -1.5), (0., 2.), (3.5, -1.5)]
        } else {
            &[(-1.5, -3.5), (2., 0.), (-1.5, 3.5)]
        };
        self.lines(center, &[shape], color);
    }

    pub fn checkbox(&mut self, center: Point, is_on: bool) {
        let place = Rect::from_center_size(center, (12., 12.));
        self.round(place, 3., if is_on { MINT } else { RULE });
        if is_on {
            self.lines(center, &[&[(-3., 0.), (-1., 2.5), (3., -2.5)]], BG);
        }
    }

    /// Draws only inside `area` while `draw` runs.
    pub fn within(&mut self, area: Rect, draw: impl FnOnce(&mut Self)) {
        self.canvas.clip(scaled(area, self.scale));
        draw(self);
        self.canvas.unclip();
    }

    /// Draws a text box. The place is with its border, and at least 27 high for normal text.
    pub fn field(&mut self, field: &TextField, place: Rect, hint: &str, is_focused: bool) {
        let colors = Colors {
            back: BG,
            clear_back: BG,
            front: BAR,
            field: BAR,
            hover: RULE,
            text: INK,
            faint: MUTED,
            accent: MINT,
            selection: Color::from_rgb8(40, 86, 100),
            active: None,
            tabs: &crate::tab_color::DARK,
        };
        let is_focused = is_focused && self.is_focused;
        self.round(place, 6., if is_focused { MINT } else { RULE });
        let inside = place.inset(-1.);
        self.round(inside, 5., BAR);
        draw_field(self.canvas, self.fonts, field, inside, is_focused, self.scale, &colors);
        if field.text().is_empty() && !hint.is_empty() {
            self.cell(hint, inside.inset((-9., 0.)), TEXT, MUTED);
        }
    }

    /// The position in the text of a text box, drawn by `field`, that is closest to a press.
    pub fn position(fonts: &mut Fonts, field: &TextField, place: Rect, scale: f64, x: f64) -> usize {
        field_position(fonts, field, place.inset(-1.), true, scale, x)
    }

    /// Draws a list's scrollbar.
    pub fn scrollbar(&mut self, area: Rect, scroll: &Scroll) {
        let most = scroll.most();
        if most <= 0. {
            return;
        }
        let thumb = (area.height() * area.height() / scroll.length).max(16.);
        let y = area.y0 + (area.height() - thumb) * (scroll.offset / most);
        self.round(Rect::new(area.x1 - 6., y, area.x1 - 2., y + thumb), 2., RULE);
    }
}

/// How far something long has been scrolled.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Scroll {
    pub offset: f64,
    /// How long all of it is, and how much of that shows. `fit` sets them.
    pub length: f64,
    pub shown: f64,
}

impl Scroll {
    pub fn most(&self) -> f64 {
        (self.length - self.shown).max(0.)
    }

    /// Call this before drawing.
    pub fn fit(&mut self, length: f64, shown: f64) {
        (self.length, self.shown) = (length, shown);
        self.offset = self.offset.clamp(0., self.most());
    }

    /// Returns whether it moved.
    pub fn by(&mut self, by: f64) -> bool {
        let before = self.offset;
        self.offset = (self.offset - by).clamp(0., self.most());
        self.offset != before
    }

    /// Brings a part into view.
    pub fn show(&mut self, start: f64, end: f64) {
        if start < self.offset {
            self.offset = start.max(0.);
        } else if end > self.offset + self.shown {
            // Before the first drawing nothing is known, and `fit` corrects it.
            self.offset = (end - self.shown).max(0.);
        }
    }

    /// Which rows of a list show, all being as high as each other.
    pub fn rows(&self, height: f64, count: usize) -> std::ops::Range<usize> {
        let first = ((self.offset / height) as usize).min(count);
        let last = ((self.offset + self.shown) / height).ceil() as usize;
        first..last.clamp(first, count)
    }
}

/// What can be pressed, and what each does. What was added last is on top.
#[derive(Debug)]
pub(super) struct Hits<T>(Vec<(Rect, T)>);

impl<T> Default for Hits<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Clone> Hits<T> {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn add(&mut self, place: Rect, what: T) {
        self.0.push((place, what));
    }

    pub fn all(&self) -> &[(Rect, T)] {
        &self.0
    }

    pub fn at(&self, point: Point) -> Option<T> {
        self.find(point).map(|(_, what)| what)
    }

    pub fn find(&self, point: Point) -> Option<(Rect, T)> {
        let mut found = self.0.iter().rev().filter(|(place, _)| place.contains(point));
        found.next().cloned()
    }
}

/// Draws a word that can be pressed in a toolbar, and returns its place. `x` is its left edge.
pub(super) fn button(g: &mut Paint, text: &str, x: f64, bar: Rect, color: Color) -> Rect {
    let width = g.width(text, 12.);
    let place = Rect::new(x, bar.y0, x + width + 16., bar.y1);
    g.cell(text, Rect::new(x + 8., bar.y0, x + 9. + width, bar.y1), 12., color);
    place
}

/// Draws the bar at the top of a tool, and returns the rest of the area.
pub(super) fn toolbar(g: &mut Paint, area: Rect) -> (Rect, Rect) {
    let bar = Rect::new(area.x0, area.y0, area.x1, area.y0 + TOOLBAR);
    g.fill(bar, BAR);
    g.block(area.x0, bar.y1 - 1., area.width(), 1., RULE);
    (bar, Rect::new(area.x0, bar.y1, area.x1, area.y1.max(bar.y1)))
}

/// A line that can be dragged, between two parts of a tool.
#[derive(Clone, Copy, Debug)]
pub(super) struct Split {
    /// The part of the first one, from 0 to 1.
    pub at: f64,
    is_held: bool,
    /// From the last drawing: whether they are side by side, and where.
    is_wide: bool,
    area: Rect,
}

impl Split {
    pub fn new(at: f64) -> Self {
        Self { at, is_held: false, is_wide: false, area: Rect::ZERO }
    }

    /// Puts the parts side by side if there is room for it, or else one above the other.
    pub fn place(&mut self, g: &mut Paint, area: Rect) -> (Rect, Rect) {
        (self.area, self.is_wide) = (area, area.width() >= 620.);
        if self.is_wide {
            let x = (area.x0 + area.width() * self.at).round();
            g.block(x, area.y0, 1., area.height(), RULE);
            (Rect { x1: x, ..area }, Rect { x0: x + 1., ..area })
        } else {
            let y = (area.y0 + area.height() * self.at).round();
            g.block(area.x0, y, area.width(), 1., RULE);
            (Rect { y1: y, ..area }, Rect { y0: y + 1., ..area })
        }
    }

    /// Returns whether the press was on the line.
    pub fn press(&mut self, point: Point) -> bool {
        let distance = if self.is_wide {
            point.x - (self.area.x0 + self.area.width() * self.at)
        } else {
            point.y - (self.area.y0 + self.area.height() * self.at)
        };
        self.is_held = self.area.contains(point) && distance.abs() <= 4.;
        self.is_held
    }

    /// Returns whether the line moved.
    pub fn drag(&mut self, point: Point) -> bool {
        if !self.is_held {
            return false;
        }
        let at = if self.is_wide {
            (point.x - self.area.x0) / self.area.width().max(1.)
        } else {
            (point.y - self.area.y0) / self.area.height().max(1.)
        };
        self.at = at.clamp(0.15, 0.85);
        true
    }

    pub fn release(&mut self) {
        self.is_held = false;
    }
}

/// What a key does to a text box that belongs to a tool.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Typed {
    Changed,
    /// The text is the same, but maybe not the cursor.
    Moved,
    /// Enter.
    Done,
    /// Escape.
    Cancelled,
    Tab,
}

pub(super) fn type_into(field: &mut TextField, event: &KeyEvent, modifiers: ModifiersState) -> Typed {
    match event.logical_key {
        Key::Named(NamedKey::Enter) => Typed::Done,
        Key::Named(NamedKey::Escape) => Typed::Cancelled,
        Key::Named(NamedKey::Tab) => Typed::Tab,
        _ if super::super::edit(field, event, modifiers) => Typed::Changed,
        _ => Typed::Moved,
    }
}

/// Whether it is Ctrl+F, or Cmd+F on a Mac.
pub(super) fn is_find(event: &KeyEvent, modifiers: ModifiersState) -> bool {
    crate::keys::has_command(modifiers)
        && matches!(&event.logical_key, Key::Character(key) if key.eq_ignore_ascii_case("f"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolling_stays_within_what_there_is() {
        let mut scroll = Scroll::default();
        scroll.fit(100., 40.);
        assert!(scroll.by(-25.));
        assert_eq!(scroll.rows(10., 10), 2..7);
        scroll.show(0., 10.);
        assert_eq!(scroll.offset, 0.);
        scroll.show(90., 100.);
        assert_eq!(scroll.offset, scroll.most());
        assert!(!scroll.by(-5.));
        // The list has become shorter.
        scroll.fit(20., 40.);
        assert_eq!(scroll.offset, 0.);
        assert_eq!(scroll.rows(10., 2), 0..2);
    }

    #[test]
    fn what_was_drawn_last_is_on_top() {
        let mut hits = Hits::default();
        hits.add(Rect::new(0., 0., 10., 10.), 1);
        hits.add(Rect::new(5., 5., 10., 10.), 2);
        assert_eq!(hits.at(Point::new(2., 2.)), Some(1));
        assert_eq!(hits.at(Point::new(7., 7.)), Some(2));
        assert_eq!(hits.at(Point::new(17., 7.)), None);
    }
}
