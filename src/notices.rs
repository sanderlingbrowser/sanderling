//! The notifications of extensions, over the bottom right corner of the window.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use sanderling::extensions::{Icon, Notification};
use servo::{DevicePoint, WindowRenderingContext};
use vello_cpu::Pixmap;
use vello_cpu::kurbo::Rect;
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::overlay::{Room, wrap};
use crate::parts::{Kind, Part};
use crate::picture;
use crate::strip::{self, CROSS, draw_lines, rounded, scaled};
use crate::text::Fonts;

const WIDTH: f64 = 360.0;
const PADDING: f64 = 14.0;
/// Between two of them, and to the edges of the window.
const GAP: f64 = 10.0;
const LINE: f64 = 19.0;
const ICON: f64 = 40.0;
const CLOSE: f64 = 24.0;
const BUTTON: f64 = 30.0;
const BAR: f64 = 4.0;
const MOST_LINES: usize = 6;
/// The browser's own questions must not hide anything.
const MOST_LINES_OF_QUESTIONS: usize = 24;

/// What the names of the browser's own start with that stay until what they are about ends.
pub const FIXED: &str = "fixed ";

/// What a click asks for.
pub enum Wish {
    Nothing,
    Open,
    Button(usize),
    Close,
}

/// Those that show, the oldest first.
#[derive(Default)]
pub struct Notices {
    notices: Vec<Notice>,
    /// How many there have been.
    count: usize,
}

/// How many numbers the parts of one have.
pub const PARTS: usize = 16;

struct Notice {
    /// No other one has it.
    number: usize,
    notification: Rc<Notification>,
    canvas: Canvas,
    /// On the window, in pixels of the screen. Empty without room for it.
    place: Rect,
    scale: f64,
    theme: Option<Theme>,
    /// By the size that they have on the screen.
    icons: HashMap<u32, Option<Arc<Pixmap>>>,
}

impl Notices {
    /// Takes the notifications as they are now.
    pub fn update(
        &mut self,
        notifications: Vec<Rc<Notification>>,
        window: &Rc<WindowRenderingContext>,
    ) {
        let mut old = std::mem::take(&mut self.notices);
        for notification in notifications {
            let same = |notice: &Notice| Rc::ptr_eq(&notice.notification, &notification);
            let notice = match old.iter().position(same) {
                Some(index) => old.swap_remove(index),
                None => Notice {
                    number: {
                        self.count += 1;
                        self.count
                    },
                    notification,
                    canvas: Canvas::new(window.clone()),
                    place: Rect::ZERO,
                    scale: 0.0,
                    theme: None,
                    icons: HashMap::new(),
                },
            };
            self.notices.push(notice);
        }
    }

    pub fn contains(&self, point: DevicePoint) -> bool {
        self.at(point).is_some()
    }

    /// Those that show, with the latest first. Each has `PARTS` numbers: its text comes first, then
    /// the cross, and then the buttons.
    pub fn parts(&self) -> Vec<Part> {
        let mut parts = Vec::new();
        for notice in self.notices.iter().rev().filter(|notice| notice.place.area() > 0.0) {
            let notification = &notice.notification;
            let (first, scale) = (notice.number * PARTS, notice.scale);
            let height = notice.place.height() / scale;
            let part = |id, kind, name: &str, place| {
                Part::new(first + id, kind, name, place, notice.place.origin(), scale)
            };
            let texts = [&notification.message, &notification.context];
            let texts: Vec<_> = texts.into_iter().filter(|text| !text.is_empty()).cloned().collect();
            // A click on the browser's own questions is no answer.
            let kind = match notification.extension_id.is_empty() {
                true => Kind::Text,
                false => Kind::Button,
            };
            let whole = Rect::new(0.0, 0.0, WIDTH, height);
            let text = part(0, kind, &notification.title, whole).with_value(&texts.join("\n"));
            parts.push(text.with_others_on_it());
            for (index, label) in notification.buttons.iter().take(PARTS - 2).enumerate() {
                parts.push(part(index + 2, Kind::Button, label, button_area(index, height)));
            }
            parts.push(part(1, Kind::Button, "Close", close_area()));
        }
        parts
    }

    fn at(&self, point: DevicePoint) -> Option<&Notice> {
        let point = (f64::from(point.x), f64::from(point.y));
        self.notices
            .iter()
            .find(|notice| notice.place.contains(point))
    }

    /// What was clicked, if the point is on one of them.
    pub fn click(&self, point: DevicePoint) -> Option<(Rc<Notification>, Wish)> {
        let notice = self.at(point)?;
        let point = (
            (f64::from(point.x) - notice.place.x0) / notice.scale,
            (f64::from(point.y) - notice.place.y0) / notice.scale,
        );
        let height = notice.place.height() / notice.scale;
        let buttons = notice.notification.buttons.len();
        let wish = if can_close(&notice.notification) && close_area().contains(point) {
            Wish::Close
        } else if buttons > 0 && point.1 > height - BUTTON - PADDING {
            let button = (0..buttons).find(|index| button_area(*index, height).contains(point));
            button.map_or(Wish::Nothing, Wish::Button)
        } else {
            Wish::Open
        };
        Some((notice.notification.clone(), wish))
    }

    /// The latest is at the bottom, and those without room do not show.
    pub fn draw(&mut self, fonts: &mut Fonts, theme: Theme, room: Room) {
        let right = room.width - GAP * room.scale;
        let mut bottom = room.height - GAP * room.scale;
        for notice in self.notices.iter_mut().rev() {
            notice.prepare(fonts, theme, room.scale);
            let (width, height) = (notice.place.width(), notice.place.height());
            let (left, top) = ((right - width).round(), (bottom - height).round());
            if top < room.top || left < 0.0 {
                // It is drawn again once there is room.
                notice.place = Rect::ZERO;
                notice.theme = None;
                bottom = room.top;
                continue;
            }
            notice.place = Rect::new(left, top, left + width, top + height);
            notice.canvas.show(left as i32, top as i32);
            bottom = top - GAP * room.scale;
        }
    }
}

impl Notice {
    fn prepare(&mut self, fonts: &mut Fonts, theme: Theme, scale: f64) {
        if self.theme == Some(theme) && self.scale == scale {
            return;
        }
        self.theme = Some(theme);
        self.scale = scale;
        let icon = self.icon((ICON * scale).round() as u32);
        let notification = &*self.notification;
        let colors = strip::colors(theme);
        let size = (strip::TEXT_SIZE * scale) as f32;

        let left = PADDING + if icon.is_some() { ICON + 12.0 } else { 0.0 };
        let most_lines = if notification.extension_id.is_empty() {
            MOST_LINES_OF_QUESTIONS
        } else {
            MOST_LINES
        };
        let text_width = |right: f64| ((right - left) * scale) as f32;
        let mut lines = Vec::new();
        for (text, right, most, color) in [
            (&notification.source, close_area().x0, 1, colors.faint),
            (&notification.title, WIDTH - PADDING, 2, colors.text),
            (
                &notification.message,
                WIDTH - PADDING,
                most_lines,
                colors.text,
            ),
            (&notification.context, WIDTH - PADDING, 1, colors.faint),
        ] {
            let fits = |text: &str| fonts.line(text, size).width <= text_width(right);
            let wrapped = wrap(text, fits);
            lines.extend(wrapped.into_iter().take(most).map(|line| (line, color)));
        }
        let text_height = lines.len() as f64 * LINE;
        let mut height = text_height.max(if icon.is_some() { ICON } else { 0.0 }) + 2.0 * PADDING;
        let bar_top = height - PADDING + 6.0;
        if notification.progress.is_some() {
            height += BAR + 6.0;
        }
        if !notification.buttons.is_empty() {
            height += BUTTON + 6.0;
        }

        let canvas = &mut self.canvas;
        self.place = Rect::new(0.0, 0.0, (WIDTH * scale).round(), (height * scale).round());
        canvas.begin(self.place.width() as u32, self.place.height() as u32);
        canvas.fill(&self.place, colors.faint);
        canvas.fill(&self.place.inset(-scale.round().max(1.0)), colors.front);
        if let Some(icon) = &icon {
            canvas.image(icon, (PADDING * scale, PADDING * scale));
        }
        for (index, (text, color)) in lines.iter().enumerate() {
            let line = fonts.line(text, size);
            let baseline = PADDING + index as f64 * LINE + LINE / 2.0 + strip::TEXT_SIZE * 0.36;
            canvas.text(&line, size, (left * scale, baseline * scale), *color);
        }
        if can_close(notification) {
            draw_lines(canvas, close_area().center(), CROSS, scale, colors.text);
        }
        if let Some(progress) = notification.progress {
            let bar = Rect::new(PADDING, bar_top, WIDTH - PADDING, bar_top + BAR);
            canvas.fill(&scaled(bar, scale), colors.field);
            let done = bar.width() * f64::from(progress) / 100.0;
            let bar = Rect::new(bar.x0, bar.y0, bar.x0 + done, bar.y1);
            canvas.fill(&scaled(bar, scale), colors.accent);
        }
        for (index, label) in notification.buttons.iter().enumerate() {
            let area = button_area(index, height);
            canvas.fill(&rounded(area, 6.0, scale), colors.field);
            canvas.clip(scaled(area, scale));
            let line = fonts.line(label, size);
            let space = area.width() * scale - f64::from(line.width);
            let x = area.x0 * scale + (space / 2.0).max(6.0 * scale);
            let baseline = area.center().y + strip::TEXT_SIZE * 0.36;
            canvas.text(&line, size, (x, baseline * scale), colors.text);
            canvas.unclip();
        }
        canvas.finish();
    }

    fn icon(&mut self, size: u32) -> Option<Arc<Pixmap>> {
        let icon = self.notification.icon.as_ref()?;
        let read = || match icon {
            Icon::File(path) => picture::from_file(path, size),
            Icon::Data(data) => picture::from_text(data, size),
        };
        self.icons
            .entry(size)
            .or_insert_with(|| read().map(Arc::new))
            .clone()
    }
}

fn can_close(notification: &Notification) -> bool {
    !(notification.extension_id.is_empty() && notification.id.starts_with(FIXED))
}

fn close_area() -> Rect {
    let right = WIDTH - PADDING / 2.0;
    Rect::new(right - CLOSE, PADDING / 2.0, right, PADDING / 2.0 + CLOSE)
}

fn button_area(index: usize, height: f64) -> Rect {
    let width = (WIDTH - 2.0 * PADDING - 8.0) / 2.0;
    let left = PADDING + index as f64 * (width + 8.0);
    let bottom = height - PADDING;
    Rect::new(left, bottom - BUTTON, left + width, bottom)
}
