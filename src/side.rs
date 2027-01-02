//! The list of tabs at the side of the window, in place of the row at the top.

use std::rc::Rc;
use std::time::{Duration, Instant};

use servo::WindowRenderingContext;
use vello_cpu::kurbo::{Point, Rect};
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::strip::{
    PLUS, TabLook, TabView, Target, close_button, colors, draw_lines, draw_ring, draw_tab, mix, rounded, scaled,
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
/// Pinned tabs share rows. Each is at least this wide.
const PINNED: f64 = 40.0;
/// Between the pinned tabs and the others.
const GAP: f64 = 9.0;
/// How long the mouse has to stay on the icons before the names show. Not when it only passes.
const OPEN_AFTER: Duration = Duration::from_millis(200);

/// Where everything is.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    width: f64,
    height: f64,
    count: usize,
    /// How many of the tabs are pinned. They are the first ones.
    pinned: usize,
    offset: f64,
    can_resize: bool,
}

impl Layout {
    /// The most height that all tabs together can get.
    fn room(&self) -> f64 {
        (self.height - HEADER - ROW - PADDING).max(ROW)
    }

    /// How many pinned tabs share a row. With only the icons each has its own, so that they stay
    /// where they are when the names show.
    fn columns(&self) -> usize {
        if self.can_resize {
            (((self.width - 2.0 * PADDING) / PINNED) as usize).max(1)
        } else {
            1
        }
    }

    /// The height of the pinned tabs, with the gap below them.
    fn pinned_height(&self) -> f64 {
        let gap = if (1..self.count).contains(&self.pinned) { GAP } else { 0.0 };
        self.pinned.div_ceil(self.columns()) as f64 * ROW + gap
    }

    /// Whether the pinned tabs stay when the others scroll. Not if there are too many of them.
    fn pins_stay(&self) -> bool {
        self.pinned_height() <= self.room() / 2.0
    }

    /// The height of the pinned tabs that scroll with the others.
    fn scrolled_pins(&self) -> f64 {
        if self.pins_stay() { 0.0 } else { self.pinned_height() }
    }

    /// The height of all that scrolls.
    fn content(&self) -> f64 {
        self.scrolled_pins() + (self.count - self.pinned) as f64 * ROW
    }

    /// The part that scrolls. The button for a new tab is below it.
    fn list(&self) -> Rect {
        let above = self.pinned_height() - self.scrolled_pins();
        let height = self.content().min(self.room() - above);
        Rect::new(0.0, HEADER + above, self.width, HEADER + above + height)
    }

    /// The part for all tabs.
    fn tabs(&self) -> Rect {
        Rect { y0: HEADER, ..self.list() }
    }

    /// How far the tabs can scroll.
    fn most(&self) -> f64 {
        (self.content() - self.list().height()).max(0.0)
    }

    /// Where the first pinned tab starts, and the first of the others.
    fn tops(&self) -> (f64, f64) {
        let others = self.list().y0 + self.scrolled_pins() - self.offset;
        let pins = if self.pins_stay() { HEADER } else { others - self.pinned_height() };
        (pins, others)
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
        let (pins, others) = self.tops();
        if index >= self.pinned {
            return self.row(others + (index - self.pinned) as f64 * ROW);
        }
        let columns = self.columns();
        let row = self.row(pins + (index / columns) as f64 * ROW);
        if columns == 1 {
            return row;
        }
        let width = (row.width() + 2.0) / columns as f64;
        let left = row.x0 + (index % columns) as f64 * width;
        Rect::new(left, row.y0, left + width - 2.0, row.y1)
    }

    fn new_tab(&self) -> Rect {
        self.row(self.list().y1)
    }

    fn toggle(&self) -> Rect {
        Rect::new(PADDING, 4.0, PADDING + 32.0, 32.0)
    }

    /// Those that show, also in part.
    fn shown(&self) -> Vec<usize> {
        let list = self.list();
        let is_shown = |index: &usize| {
            let tab = self.tab(*index);
            let is_fixed = *index < self.pinned && self.pins_stay();
            is_fixed || (tab.y0 < list.y1 && tab.y1 > list.y0)
        };
        (0..self.count).filter(is_shown).collect()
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
        if self.tabs().contains(point) {
            // Without the gaps between them, so that no click gets lost.
            let index = self.place(point);
            if index < self.pinned {
                let is_there = self.tab(index).inset(2.0).contains(point);
                return Some(if is_there { Target::Tab(index) } else { Target::Side });
            }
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

    /// The tab at a point, or the closest one that shows.
    fn place(&self, point: Point) -> usize {
        let tabs = self.tabs();
        let y = point.y.min(tabs.y1 - 1.0).max(tabs.y0);
        let (pins, others) = self.tops();
        // Others that have scrolled up are behind pinned tabs that stay.
        let end = if self.pins_stay() { self.list().y0 } else { others };
        if y < end && self.pinned > 0 {
            let columns = self.columns();
            let width = (self.width - 2.0 * PADDING) / columns as f64;
            let column = ((point.x - PADDING) / width).max(0.0) as usize;
            let row = ((y - pins) / ROW).max(0.0) as usize;
            return (row * columns + column.min(columns - 1)).min(self.pinned - 1);
        }
        let index = self.pinned + ((y - others).max(0.0) / ROW) as usize;
        index.min(self.count.saturating_sub(1))
    }

    /// The offset with which a tab shows in full.
    fn reveal(&self, index: usize) -> f64 {
        let top = if index >= self.pinned {
            self.scrolled_pins() + (index - self.pinned) as f64 * ROW
        } else if self.pins_stay() {
            return self.offset;
        } else {
            (index / self.columns()) as f64 * ROW
        };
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
    /// Whether what is behind the window shows through.
    is_clear: bool,
    active: usize,
    hovered: Option<Target>,
    tabs: Vec<TabView>,
}

pub struct View<'a> {
    pub scale: f64,
    pub theme: Theme,
    pub is_clear: bool,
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
    pinned: usize,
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
            pinned: 0,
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
            pinned: self.pinned,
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

    /// The tab at a point, or the closest one that shows.
    pub fn tab_place(&self, x: f64, y: f64) -> usize {
        self.layout().place(Point::new(x, y))
    }

    /// Where a tab is, also if the list has to scroll to it.
    pub fn tab_area(&self, index: usize) -> Rect {
        self.layout().tab(index)
    }

    /// Where something of the list is, below the strip.
    pub fn area(&self, target: Target) -> Option<Rect> {
        let layout = self.layout();
        match target {
            Target::Tab(index) if index < self.count => Some(layout.tab(index)),
            Target::CloseTab(index) if index < self.count => close_button(layout.tab(index)),
            Target::NewTab => Some(layout.new_tab()),
            Target::SideToggle => Some(layout.toggle()),
            _ => None,
        }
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

    /// Brings a tab into sight when it has become the active one, or the keys go to it, or it has
    /// moved.
    pub fn follow(&mut self, count: usize, pinned: usize, tab: usize) {
        self.count = count;
        self.pinned = pinned;
        self.offset = self.offset.min(self.layout().most());
        if self.revealed.replace(tab) != Some(tab) {
            self.offset = self.layout().reveal(tab);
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
            // Over the page it would show the page.
            is_clear: view.is_clear && !self.is_open,
            active: view.active,
            hovered: view.hovered.filter(of_side),
            tabs: (shown.iter())
                .filter_map(|index| view.tabs.get(*index).cloned())
                .collect(),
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
        canvas.fill(
            &scaled(whole, scale),
            colors.behind_tabs(drawn.is_clear),
        );

        let toggle = layout.toggle();
        if drawn.hovered == Some(Target::SideToggle) {
            canvas.fill(&rounded(toggle, 6.0, scale), colors.hover);
        }
        draw_lines(canvas, toggle.center(), PANEL, scale, colors.text);

        let list = layout.list();
        let pins_stay = layout.pins_stay();
        for (index, tab) in shown.into_iter().zip(&drawn.tabs) {
            let place = layout.tab(index);
            let is_fixed = tab.is_pinned && pins_stay;
            if !is_fixed {
                canvas.clip(scaled(list, scale));
            }
            let look = TabLook {
                is_active: index == view.active,
                is_hovered: matches!(drawn.hovered,
                    Some(Target::Tab(hovered) | Target::CloseTab(hovered)) if hovered == index),
                is_close_hovered: drawn.hovered == Some(Target::CloseTab(index)),
                has_letter: true,
            };
            // Side by side, pinned tabs would look like loose icons without anything behind them.
            let is_tile = tab.is_pinned && layout.can_resize;
            let back = look.back(tab.color, colors);
            let back = back.or(is_tile.then(|| colors.hover.multiply_alpha(0.25)));
            if let Some(color) = back {
                canvas.fill(&rounded(place, 7.0, scale), color);
            }
            if let Some(color) = look.ring(tab.color, colors) {
                draw_ring(canvas, place, 7.0, scale, color);
            }
            draw_tab(canvas, fonts, colors, tab, place, look, scale);
            if !is_fixed {
                canvas.unclip();
            }
        }
        let gap = layout.tops().1 - GAP / 2.0;
        if (1..layout.count).contains(&layout.pinned) && (pins_stay || gap > list.y0) {
            let y = if pins_stay { list.y0 - GAP / 2.0 } else { gap };
            let line = Rect::new(PADDING + 4.0, y - 0.5, layout.width - PADDING - 4.0, y + 0.5);
            canvas.fill(&scaled(line, scale), colors.hover);
        }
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
        let back = colors.behind_tabs(drawn.is_clear);
        self.canvas.fill_window((0, top, width, height), back);
        self.canvas.show(0, top);
        if self.is_open {
            // It is over the page, which can have the same colour.
            let line = (scale.round() as i32).max(1);
            let color = mix(colors.back, colors.faint, 0.5);
            self.canvas.fill_window((width, top, line, height), color);
        }
    }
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
            pinned: 0,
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
        assert_eq!(layout.place(Point::new(9.0, 1000.0)), 99);
        assert_eq!(layout.place(Point::new(9.0, -5.0)), layout.shown()[0]);
    }

    #[test]
    fn pinned_tabs() {
        for (width, pinned, count, stay) in [
            (WIDTH, 1, 3, true),
            (WIDTH, 7, 9, true),
            (WIDTH, 7, 7, true),
            (NARROWEST, 5, 40, true),
            (WIDTH, 60, 100, false),
            (NARROW, 3, 40, true),
            (NARROW, 20, 40, false),
            (NARROW, 20, 20, false),
        ] {
            let mut layout = Layout {
                pinned,
                ..layout(width, count, 0.0)
            };
            assert_eq!(layout.pins_stay(), stay);
            assert!(layout.new_tab().y1 <= layout.height);
            for index in (0..count).chain((0..count).rev()) {
                layout.offset = layout.reveal(index);
                assert!((0.0..=layout.most()).contains(&layout.offset));
                let (area, tab) = (layout.tabs(), layout.tab(index));
                assert!(area.y0 <= tab.y0 && tab.y1 <= area.y1);
                assert!(tab.x0 >= PADDING && tab.x1 <= width - PADDING + 0.01);
                assert_eq!(layout.at(tab.center()), Some(Target::Tab(index)));
                assert!(layout.shown().contains(&index));
                if index < pinned {
                    assert!(close_button(tab).is_none());
                }
            }
            // Wherever the list is, no tab is over another.
            for step in 0..=10 {
                layout.offset = layout.most() * f64::from(step) / 10.0;
                for index in (0..pinned).filter(|_| stay) {
                    let tab = layout.tab(index);
                    assert!(HEADER <= tab.y0 && tab.y1 <= layout.list().y0);
                    assert_eq!(layout.at(tab.center()), Some(Target::Tab(index)));
                }
                for y in 0..500 {
                    for x in [10.0, width / 2.0, width - 10.0] {
                        let point = Point::new(x, f64::from(y));
                        if let Some(Target::Tab(index)) = layout.at(point) {
                            let tab = layout.tab(index).inset(2.0);
                            assert!(tab.y0 <= point.y && point.y <= tab.y1);
                        }
                    }
                }
            }
        }
        // Beside the last one of a row that is not full there is nothing.
        let layout = Layout {
            pinned: 1,
            ..layout(WIDTH, 2, 0.0)
        };
        let beside = Point::new(WIDTH - 20.0, layout.tab(0).center().y);
        assert_eq!(layout.at(beside), Some(Target::Side));
        assert_eq!(layout.place(beside), 0);
    }

    #[test]
    fn no_room() {
        let layout = Layout {
            width: 1.0,
            height: 0.0,
            count: 0,
            pinned: 0,
            offset: 0.0,
            can_resize: true,
        };
        assert_eq!(layout.at(Point::new(0.0, 0.0)), None);
        assert_eq!(layout.place(Point::new(0.0, 3.0)), 0);
        assert!(layout.shown().is_empty());
        assert!(layout.new_tab().width() >= 0.0);
    }
}
