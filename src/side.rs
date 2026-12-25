//! The list of tabs at the side of the window, in place of the row at the top.

use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use servo::WindowRenderingContext;
use vello_cpu::kurbo::{Point, Rect};
use winit::window::Theme;

use crate::canvas::{Canvas, Color};
use crate::strip::{
    PLUS, TabLook, TabView, Target, close_button, colors, draw_lines, draw_tab, rounded, scaled,
};
use crate::text::Fonts;

// Sizes are in pixels of a screen without scaling, up to where something is drawn. Places count
// from the top left of the list.

/// With only the icons.
pub const NARROW: f64 = 44.0;
pub const WIDTH: f64 = 220.0;
const NARROWEST: f64 = 120.0;
const WIDEST: f64 = 480.0;
/// Dragging the edge this far to the left leaves only the icons.
const FOLD_AT: f64 = 80.0;
/// The part of the right edge that can be dragged.
const EDGE: f64 = 5.0;
const HEADER: f64 = 36.0;
const ROW: f64 = 34.0;
const PADDING: f64 = 6.0;
/// How long the mouse has to stay on the icons before the names show. Not when it only passes.
const OPEN_AFTER: Duration = Duration::from_millis(200);

/// Where everything is.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    width: f64,
    height: f64,
    count: usize,
    offset: f64,
    can_resize: bool,
}

impl Layout {
    /// The part for the tabs. The button for a new one is below it.
    fn list(&self) -> Rect {
        let room = (self.height - HEADER - ROW - PADDING).max(ROW);
        let height = (self.count as f64 * ROW).min(room);
        Rect::new(0.0, HEADER, self.width, HEADER + height)
    }

    /// How far the tabs can scroll.
    fn most(&self) -> f64 {
        (self.count as f64 * ROW - self.list().height()).max(0.0)
    }

    fn row(&self, top: f64) -> Rect {
        Rect::new(
            PADDING,
            top + 1.0,
            (self.width - PADDING).max(PADDING + 1.0),
            top + ROW - 1.0,
        )
    }

    fn tab(&self, index: usize) -> Rect {
        self.row(HEADER + index as f64 * ROW - self.offset)
    }

    fn new_tab(&self) -> Rect {
        self.row(self.list().y1)
    }

    fn toggle(&self) -> Rect {
        Rect::new(PADDING, 4.0, PADDING + 32.0, 32.0)
    }

    /// Those that show, also in part.
    fn shown(&self) -> Range<usize> {
        let first = (self.offset / ROW) as usize;
        let end = ((self.offset + self.list().height()) / ROW).ceil() as usize;
        first.min(self.count)..end.min(self.count)
    }

    fn at(&self, point: Point) -> Option<Target> {
        if !(0.0..self.width).contains(&point.x) || !(0.0..self.height).contains(&point.y) {
            return None;
        }
        if self.can_resize && point.x >= self.width - EDGE {
            return Some(Target::SideEdge);
        }
        if self.toggle().contains(point) {
            return Some(Target::SideToggle);
        }
        if self.list().contains(point) {
            // Without the gaps between them, so that no click gets lost.
            let index = self.place(point.y);
            return Some(match close_button(self.tab(index)) {
                Some(close) if close.contains(point) => Target::CloseTab(index),
                _ => Target::Tab(index),
            });
        }
        Some(if self.new_tab().contains(point) {
            Target::NewTab
        } else {
            Target::Side
        })
    }

    /// The tab at a height, or the closest one that shows.
    fn place(&self, y: f64) -> usize {
        let list = self.list();
        let y = y.min(list.y1 - 1.0).max(list.y0);
        let index = ((y - HEADER + self.offset) / ROW) as usize;
        index.min(self.count.saturating_sub(1))
    }

    /// The offset with which a tab shows in full.
    fn reveal(&self, index: usize) -> f64 {
        let top = index as f64 * ROW;
        let lowest = (top + ROW - self.list().height()).max(0.0);
        self.offset.clamp(lowest.min(top), top).min(self.most())
    }
}

/// What the picture shows, to draw only when that has changed.
#[derive(Clone, PartialEq)]
struct Drawn {
    layout: Layout,
    scale: f64,
    theme: Theme,
    active: usize,
    hovered: Option<Target>,
    tabs: Vec<TabView>,
}

pub struct View<'a> {
    pub scale: f64,
    pub theme: Theme,
    pub tabs: &'a [TabView],
    pub active: usize,
    pub hovered: Option<Target>,
}

pub struct Side {
    canvas: Canvas,
    drawn: Option<Drawn>,
    /// The width with names.
    width: f64,
    /// Whether only the icons show.
    is_narrow: bool,
    /// Whether the names show over the page while the mouse is there.
    is_open: bool,
    open_at: Option<Instant>,
    /// Whether the names stay away until the mouse has left, after the user has folded the list.
    is_folded: bool,
    /// The width from before the user took hold of the edge, while they have it.
    width_before: Option<f64>,
    /// The height of the list, and how wide it can be.
    height: f64,
    room: f64,
    count: usize,
    offset: f64,
    /// The tab that was brought into sight last.
    revealed: Option<usize>,
}

impl Side {
    pub fn new(window: Rc<WindowRenderingContext>, width: Option<f64>, is_narrow: bool) -> Self {
        Self {
            canvas: Canvas::new(window),
            drawn: None,
            width: width.unwrap_or(WIDTH).clamp(NARROWEST, WIDEST),
            is_narrow,
            is_open: false,
            open_at: None,
            is_folded: false,
            width_before: None,
            height: 0.0,
            room: 0.0,
            count: 0,
            offset: 0.0,
            revealed: None,
        }
    }

    /// Call this when the window has another size.
    pub fn arrange(&mut self, window_width: f64, height: f64) {
        self.room = window_width;
        self.height = height.max(0.0);
        self.offset = self.offset.min(self.layout().most());
    }

    fn layout(&self) -> Layout {
        Layout {
            width: if self.is_narrow && !self.is_open {
                NARROW
            } else {
                self.wide()
            },
            height: self.height,
            count: self.count,
            offset: self.offset,
            can_resize: !self.is_narrow,
        }
    }

    /// At least half of the window stays for the page.
    fn wide(&self) -> f64 {
        self.width.min(self.room / 2.0).max(NARROW)
    }

    /// How much of the window the page does not get.
    pub fn taken(&self) -> f64 {
        if self.is_narrow { NARROW } else { self.wide() }
    }

    /// The width that the user has chosen.
    pub fn chosen_width(&self) -> f64 {
        self.width
    }

    pub fn is_narrow(&self) -> bool {
        self.is_narrow
    }

    pub fn is_resizing(&self) -> bool {
        self.width_before.is_some()
    }

    pub fn at(&self, x: f64, y: f64) -> Option<Target> {
        self.layout().at(Point::new(x, y))
    }

    /// The tab at a height, or the closest one that shows.
    pub fn tab_place(&self, y: f64) -> usize {
        self.layout().place(y)
    }

    /// Shows only the icons, or the names again.
    pub fn toggle(&mut self) {
        self.is_narrow = !self.is_narrow;
        self.is_folded = self.is_narrow;
        self.is_open = false;
        self.open_at = None;
    }

    pub fn start_resizing(&mut self) {
        self.width_before = Some(self.width);
    }

    /// Returns whether it was being resized.
    pub fn stop_resizing(&mut self) -> bool {
        let Some(before) = self.width_before.take() else {
            return false;
        };
        if self.is_narrow {
            // On the way there the list was as narrow as it gets.
            self.width = before;
        }
        true
    }

    /// Moves the right edge along with the mouse. Returns whether the page gets another size.
    pub fn resize(&mut self, x: f64) -> bool {
        let before = self.taken();
        self.is_narrow = x < FOLD_AT;
        self.is_folded = self.is_narrow;
        if !self.is_narrow {
            self.width = x.clamp(NARROWEST, WIDEST).round();
        }
        self.taken() != before
    }

    /// The mouse has moved. Returns whether the list has to be drawn again.
    pub fn mouse_moved(&mut self, is_here: bool) -> bool {
        if !is_here {
            self.open_at = None;
            self.is_folded = false;
            return std::mem::take(&mut self.is_open);
        }
        if self.is_narrow && !self.is_open && !self.is_folded && self.open_at.is_none() {
            self.open_at = Some(Instant::now() + OPEN_AFTER);
        }
        false
    }

    /// Shows the names if it is time to. Returns whether it did, and when to come again.
    pub fn tick(&mut self) -> (bool, Option<Instant>) {
        match self.open_at {
            Some(time) if time <= Instant::now() => {
                self.open_at = None;
                self.is_open = self.is_narrow;
                (self.is_open, None)
            }
            time => (false, time),
        }
    }

    /// Returns whether that has moved anything.
    pub fn scroll(&mut self, by: f64) -> bool {
        let before = self.offset;
        self.offset = (self.offset - by).clamp(0.0, self.layout().most());
        self.offset != before
    }

    /// Brings the active tab into sight when another one has become active or it has moved.
    pub fn follow(&mut self, count: usize, active: usize) {
        self.count = count;
        self.offset = self.offset.min(self.layout().most());
        if self.revealed.replace(active) != Some(active) {
            self.offset = self.layout().reveal(active);
        }
    }

    pub fn draw(&mut self, fonts: &mut Fonts, view: &View) {
        let layout = self.layout();
        let shown = layout.shown();
        let of_side = |target: &Target| match target {
            Target::Tab(_) | Target::CloseTab(_) | Target::NewTab => true,
            target => *target == Target::SideToggle,
        };
        let drawn = Drawn {
            layout,
            scale: view.scale,
            theme: view.theme,
            active: view.active,
            hovered: view.hovered.filter(of_side),
            tabs: view.tabs.get(shown.clone()).unwrap_or_default().to_vec(),
        };
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let colors = colors(view.theme);
        let scale = view.scale;
        let canvas = &mut self.canvas;
        // The rest of the list has only one colour, which needs no picture.
        let bottom = (layout.new_tab().y1 + PADDING).min(layout.height);
        let side = |length: f64| (length * scale).round() as u32;
        canvas.begin(side(layout.width), side(bottom));
        let whole = Rect::new(0.0, 0.0, layout.width + 1.0, bottom + 1.0);
        canvas.fill(&scaled(whole, scale), colors.back);

        let toggle = layout.toggle();
        if drawn.hovered == Some(Target::SideToggle) {
            canvas.fill(&rounded(toggle, 6.0, scale), colors.hover);
        }
        draw_lines(canvas, toggle.center(), PANEL, scale, colors.text);

        let list = layout.list();
        canvas.clip(scaled(list, scale));
        for (index, tab) in shown.zip(&drawn.tabs) {
            let place = layout.tab(index);
            let look = TabLook {
                is_active: index == view.active,
                is_hovered: matches!(drawn.hovered,
                    Some(Target::Tab(hovered) | Target::CloseTab(hovered)) if hovered == index),
                is_close_hovered: drawn.hovered == Some(Target::CloseTab(index)),
                has_letter: true,
            };
            if let Some(color) = look.back(colors) {
                canvas.fill(&rounded(place, 7.0, scale), color);
            }
            draw_tab(canvas, fonts, colors, tab, place, look, scale);
        }
        canvas.unclip();
        let most = layout.most();
        if most > 0.0 {
            let length = (list.height() * list.height() / (list.height() + most)).max(20.0);
            let top = list.y0 + (list.height() - length) * layout.offset / most;
            let bar = Rect::new(layout.width - 4.0, top, layout.width - 1.0, top + length);
            canvas.fill(&rounded(bar, 1.5, scale), colors.faint.multiply_alpha(0.5));
        }

        let new_tab = layout.new_tab();
        if drawn.hovered == Some(Target::NewTab) {
            canvas.fill(&rounded(new_tab, 7.0, scale), colors.hover);
        }
        let middle = new_tab.center().y;
        let plus = Point::new(new_tab.x0 + 16.0, middle);
        draw_lines(canvas, plus, PLUS, scale, colors.text);
        if new_tab.width() > 80.0 {
            let size = (12.0 * scale) as f32;
            let line = fonts.line("New tab", size);
            let start = ((new_tab.x0 + 32.0) * scale, (middle + 4.5) * scale);
            canvas.text(&line, size, start, colors.faint);
        }
        canvas.finish();
        self.drawn = Some(drawn);
    }

    /// Puts the list on the window, below the strip.
    pub fn show(&self, top: u32) {
        let Some(drawn) = &self.drawn else { return };
        let (layout, scale) = (drawn.layout, drawn.scale);
        let colors = colors(drawn.theme);
        let (width, height) = (
            (layout.width * scale).round() as i32,
            (layout.height * scale).round() as i32,
        );
        let top = top as i32;
        self.canvas
            .fill_window((0, top, width, height), colors.back);
        self.canvas.show(0, top);
        if self.is_open {
            // It is over the page, which can have the same colour.
            let line = (scale.round() as i32).max(1);
            let color = mix(colors.back, colors.faint, 0.5);
            self.canvas.fill_window((width, top, line, height), color);
        }
    }
}

fn mix(one: Color, other: Color, part: f32) -> Color {
    let mut mixed = one;
    for (component, other) in mixed.components.iter_mut().zip(other.components) {
        *component += (other - *component) * part;
    }
    mixed
}

/// A window with something at its side.
const PANEL: &[&[(f64, f64)]] = &[
    &[
        (-7.0, -5.5),
        (7.0, -5.5),
        (7.0, 5.5),
        (-7.0, 5.5),
        (-7.0, -5.5),
    ],
    &[(-2.5, -5.5), (-2.5, 5.5)],
];

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(width: f64, count: usize, offset: f64) -> Layout {
        Layout {
            width,
            height: 500.0,
            count,
            offset,
            can_resize: width > NARROW,
        }
    }

    #[test]
    fn everything_can_be_clicked() {
        for width in [NARROW, WIDTH] {
            let layout = layout(width, 5, 0.0);
            let at = |place: Rect| layout.at(place.center()).unwrap();
            assert_eq!(at(layout.toggle()), Target::SideToggle);
            assert_eq!(at(layout.new_tab()), Target::NewTab);
            for index in 0..5 {
                assert_eq!(at(layout.tab(index)), Target::Tab(index));
                if let Some(close) = close_button(layout.tab(index)) {
                    assert_eq!(at(close), Target::CloseTab(index));
                }
            }
            assert_eq!(layout.at(Point::new(9.0, 450.0)), Some(Target::Side));
            assert_eq!(layout.at(Point::new(width, 100.0)), None);
            assert_eq!(layout.at(Point::new(-1.0, 100.0)), None);
        }
        let edge = Point::new(WIDTH - 1.0, 100.0);
        assert_eq!(layout(WIDTH, 5, 0.0).at(edge), Some(Target::SideEdge));
    }

    #[test]
    fn many_tabs() {
        let mut layout = layout(WIDTH, 100, 0.0);
        assert!(layout.new_tab().y1 <= layout.height);
        for index in [0, 50, 99, 98, 3] {
            layout.offset = layout.reveal(index);
            let (list, tab) = (layout.list(), layout.tab(index));
            assert!(list.y0 <= tab.y0 && tab.y1 <= list.y1);
            assert!(layout.shown().contains(&index));
            assert_eq!(layout.at(tab.center()), Some(Target::Tab(index)));
        }
        // One that shows already does not make the others move.
        let before = layout.offset;
        assert_eq!(layout.reveal(4), before);
        layout.offset = layout.most();
        assert_eq!(layout.place(1000.0), 99);
        assert_eq!(layout.place(-5.0), layout.shown().start);
    }

    #[test]
    fn no_room() {
        let layout = Layout {
            width: 1.0,
            height: 0.0,
            count: 0,
            offset: 0.0,
            can_resize: true,
        };
        assert_eq!(layout.at(Point::new(0.0, 0.0)), None);
        assert_eq!(layout.place(3.0), 0);
        assert!(layout.shown().is_empty());
        assert!(layout.new_tab().width() >= 0.0);
    }
}
