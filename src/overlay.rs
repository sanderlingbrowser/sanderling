//! What the browser shows on top of a page because the page asked for it: the list of a drop-down,
//! the right-click menu, colours, and messages.

use std::rc::Rc;

use sanderling::extensions::{MenuEntry, MenuKind};
use serde_json::Value;
use servo::{
    ContextMenu, ContextMenuAction, ContextMenuElementInformation, ContextMenuItem, DevicePoint,
    EmbedderControl, EmbedderControlId, SelectElement, SelectElementOption,
    SelectElementOptionOrOptgroup, SimpleDialog, WebViewId, WindowRenderingContext,
};
use url::Url;
use vello_cpu::kurbo::{Point, Rect, Vec2};
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::color_picker::{self, ColorPicker};
use crate::menu::{ARROW_RIGHT, CHECK};
use crate::strip::{self, draw_lines, rounded, scaled};
use crate::text::{Fonts, Line};
use crate::text_field::TextField;

const ROW: f64 = 26.0;
const LINE: f64 = 20.0;
const PADDING: f64 = 6.0;
const INDENT: f64 = 14.0;
const DIALOG_WIDTH: f64 = 420.0;
const DIALOG_PADDING: f64 = 20.0;
const BUTTON: (f64, f64) = (84.0, 30.0);
const FIELD: f64 = 32.0;
const NARROWEST: f64 = 120.0;
const WIDEST: f64 = 480.0;
/// Pages choose how long their messages are.
const LONGEST_MESSAGE: usize = 2000;
const MOST_LINES: usize = 20;
const LONGEST_LABEL: usize = 200;

/// The window that an overlay is on. Lengths are in pixels of the screen.
#[derive(Clone, Copy)]
pub struct Room {
    pub width: f64,
    pub height: f64,
    /// Where the page starts.
    pub left: f64,
    pub top: f64,
    pub scale: f64,
}

/// What a click or a key did.
pub enum Outcome {
    /// It is still open.
    Stays,
    Closed,
    /// Closed, and this is to open in a new tab.
    Open(Url),
    /// The same in a new window, which can be a private one.
    OpenWindow(Url, bool),
    /// Puts an address into the clipboard.
    Copy(Url),
    /// Closed, and this item of an extension was chosen.
    Extension(ExtensionClick),
}

pub struct ExtensionClick {
    pub page: WebViewId,
    pub extension_id: String,
    pub item: Value,
    pub info: ContextMenuElementInformation,
}

struct Row {
    label: String,
    action: Action,
    is_indented: bool,
    /// A sign at the end.
    sign: Option<Sign>,
}

#[derive(Clone, Copy, PartialEq)]
enum Sign {
    Closed,
    Open,
    Checked,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Option(usize),
    Menu(ContextMenuAction),
    /// Opens the link in a new window, which can be a private one.
    Window(bool),
    /// An item of an extension, by its index. A group opens and closes.
    Extension(usize),
    Group(usize),
    /// The name of a group, or something that cannot be used now.
    None,
    Separator,
}

enum Content {
    Select(SelectElement),
    Menu {
        menu: ContextMenu,
        entries: Vec<MenuEntry>,
        /// The groups that are open, by the index of their entry.
        open: Vec<usize>,
        /// How many rows come before those of extensions.
        own_rows: usize,
    },
    Color {
        control: servo::ColorPicker,
        picker: ColorPicker,
    },
    Dialog {
        dialog: SimpleDialog,
        lines: Vec<Line>,
        field: TextField,
        buttons: Vec<Rect>,
    },
}

pub struct Overlay {
    /// The page that it belongs to.
    pub page: WebViewId,
    id: EmbedderControlId,
    canvas: Canvas,
    room: Room,
    /// On the window, in pixels of the screen.
    place: Rect,
    content: Option<Content>,
    rows: Vec<Row>,
    chosen: Option<usize>,
    /// How far a list has scrolled.
    offset: f64,
    is_drawn: bool,
}

impl Overlay {
    /// Returns None for what the browser has no overlay for, which then counts as closed by the
    /// user.
    pub fn new(
        page: WebViewId,
        site: &str,
        control: EmbedderControl,
        entries: Vec<MenuEntry>,
        window: Rc<WindowRenderingContext>,
        fonts: &mut Fonts,
        room: Room,
    ) -> Option<Self> {
        let id = control.id();
        let mut rows = Vec::new();
        let mut chosen = None;
        let (content, place) = match control {
            EmbedderControl::SelectElement(select) => {
                for option in select.options() {
                    match option {
                        SelectElementOptionOrOptgroup::Option(option) => {
                            rows.push(option_row(option, false));
                        }
                        SelectElementOptionOrOptgroup::Optgroup { label, options } => {
                            rows.push(Row {
                                label: short(label),
                                action: Action::None,
                                is_indented: false,
                                sign: None,
                            });
                            rows.extend(options.iter().map(|option| option_row(option, true)));
                        }
                    }
                }
                let selected = select.selected_options().first().copied();
                chosen = rows
                    .iter()
                    .position(|row| selected.is_some_and(|id| row.action == Action::Option(id)));
                let place = select.position().to_f64();
                let element = Rect::new(place.min.x, place.min.y, place.max.x, place.max.y)
                    + Vec2::new(room.left, room.top);
                let size = list_size(&rows, fonts, room, element.width());
                (Content::Select(select), below(element, size, room))
            }
            EmbedderControl::ContextMenu(menu) => {
                rows.extend(menu.items().iter().map(menu_row));
                let new_tab = Action::Menu(ContextMenuAction::OpenLinkInNewWebView);
                if let Some(index) = rows.iter().position(|row| row.action == new_tab) {
                    let row = |label, is_private| Row {
                        label: short(label),
                        action: Action::Window(is_private),
                        is_indented: false,
                        sign: None,
                    };
                    // From a private window there is only another private one.
                    let kinds: &[_] = match crate::private::is_private() {
                        true => &[("Open link in new window", true)],
                        false => &[
                            ("Open link in new window", false),
                            ("Open link in private window", true),
                        ],
                    };
                    let kinds = kinds.iter().map(|(label, is_private)| row(label, *is_private));
                    rows.splice(index + 1..index + 1, kinds);
                }
                if !entries.is_empty() {
                    rows.push(menu_row(&ContextMenuItem::Separator));
                }
                let own_rows = rows.len();
                // Wide enough for the groups that are still closed.
                rows.extend(extension_rows(&entries, None));
                let place = menu.position().min.to_f64();
                let (x, y) = (place.x + room.left, place.y + room.top);
                let size = list_size(&rows, fonts, room, 0.0);
                rows.truncate(own_rows);
                rows.extend(extension_rows(&entries, Some(&[])));
                let place = below(
                    Rect::new(x, y, x, y),
                    (size.0, list_height(&rows, room)),
                    room,
                );
                let content = Content::Menu {
                    menu,
                    entries,
                    open: Vec::new(),
                    own_rows,
                };
                (content, place)
            }
            EmbedderControl::ColorPicker(control) => {
                let place = control.position().to_f64();
                let element = Rect::new(place.min.x, place.min.y, place.max.x, place.max.y)
                    + Vec2::new(room.left, room.top);
                let size = [color_picker::WIDTH, color_picker::HEIGHT];
                let [width, height] = size.map(|length| (length * room.scale).round());
                let picker = ColorPicker::new(control.current_color());
                let content = Content::Color { control, picker };
                (content, below(element, (width, height), room))
            }
            EmbedderControl::SimpleDialog(dialog) => dialog_content(site, dialog, fonts, room),
            _ => return None,
        };
        Some(
            Self {
                page,
                id,
                canvas: Canvas::new(window),
                room,
                place,
                content: Some(content),
                rows,
                chosen,
                offset: 0.0,
                is_drawn: false,
            }
            .with_chosen_in_sight(),
        )
    }

    pub fn is(&self, id: EmbedderControlId) -> bool {
        self.id == id
    }

    pub fn is_closed(&self) -> bool {
        self.content.is_none()
    }

    /// Messages stay until they are answered. Clicking elsewhere closes the others.
    pub fn is_dialog(&self) -> bool {
        matches!(self.content, Some(Content::Dialog { .. }))
    }

    pub fn is_select(&self) -> bool {
        matches!(self.content, Some(Content::Select(_)))
    }

    /// Puts a message back in the middle when the window has another size.
    pub fn center(&mut self, room: Room) {
        self.place = centered(self.place.width(), self.place.height(), room);
        self.room = room;
    }

    /// Call this after changing the text box.
    pub fn typed(&mut self) {
        if let Some(Content::Color { picker, .. }) = &mut self.content {
            picker.typed();
        }
    }

    /// The mouse button is up again.
    pub fn release(&mut self) {
        if let Some(Content::Color { picker, .. }) = &mut self.content {
            picker.release();
        }
    }

    /// The text box of a dialog, or the one for a colour.
    pub fn field(&mut self) -> Option<&mut TextField> {
        match &mut self.content {
            Some(Content::Dialog {
                dialog: SimpleDialog::Prompt(_),
                field,
                ..
            }) => {
                self.is_drawn = false;
                Some(field)
            }
            Some(Content::Color { picker, .. }) => {
                self.is_drawn = false;
                Some(&mut picker.field)
            }
            _ => None,
        }
    }

    pub fn contains(&self, point: DevicePoint) -> bool {
        self.place
            .contains((f64::from(point.x), f64::from(point.y)))
    }

    /// Returns whether it looks different now.
    pub fn mouse_moved(&mut self, point: DevicePoint) -> bool {
        let inside = self.inside(point);
        if let Some(Content::Color { picker, .. }) = &mut self.content {
            let is_changed = picker.drag(inside);
            self.is_drawn &= !is_changed;
            return is_changed;
        }
        let row = self.row_at(point);
        if row.is_none() && (self.is_dialog() || self.contains(point)) {
            return false;
        }
        let is_changed = row.is_some() && row != self.chosen;
        if is_changed {
            self.chosen = row;
            self.is_drawn = false;
        }
        is_changed
    }

    /// The mouse was pressed on it.
    pub fn click(&mut self, point: DevicePoint) -> Outcome {
        let inside = self.inside(point);
        if let Some(Content::Color { picker, .. }) = &mut self.content {
            self.is_drawn = false;
            return if picker.click(inside) {
                self.accept()
            } else {
                Outcome::Stays
            };
        }
        if let Some(Content::Dialog { buttons, .. }) = &self.content {
            let (x, y) = self.inside(point);
            let button = buttons.iter().position(|button| button.contains((x, y)));
            return match button {
                Some(0) => self.accept(),
                Some(_) => self.dismiss(),
                None => Outcome::Stays,
            };
        }
        match self.row_at(point) {
            Some(row) => {
                self.chosen = Some(row);
                self.accept()
            }
            None => Outcome::Stays,
        }
    }

    pub fn scroll(&mut self, pixels: f64) {
        self.set_offset(self.offset - pixels / self.room.scale);
    }

    /// Goes to the next or previous row that can be chosen.
    pub fn step(&mut self, forward: bool) {
        let can_choose = |index: &usize| is_choice(self.rows[*index].action);
        let next = match (self.chosen, forward) {
            (Some(now), true) => (now + 1..self.rows.len()).find(can_choose),
            (Some(now), false) => (0..now).rev().find(can_choose),
            (None, true) => (0..self.rows.len()).find(can_choose),
            (None, false) => (0..self.rows.len()).rev().find(can_choose),
        };
        if next.is_some() {
            self.chosen = next;
            self.keep_chosen_in_sight();
        }
    }

    /// Goes to the next row that starts with a letter.
    pub fn step_to(&mut self, letter: &str) {
        let letter = letter.to_lowercase();
        let count = self.rows.len();
        let first = self.chosen.map_or(0, |chosen| chosen + 1);
        let next = (first..first + count)
            .map(|index| index % count)
            .find(|index| {
                let row = &self.rows[*index];
                is_choice(row.action) && row.label.to_lowercase().starts_with(&letter)
            });
        if next.is_some() {
            self.chosen = next;
            self.keep_chosen_in_sight();
        }
    }

    /// Takes what is chosen, or presses the first button.
    pub fn accept(&mut self) -> Outcome {
        let action = self.chosen.map(|row| self.rows[row].action);
        let is_color = matches!(self.content, Some(Content::Color { .. }));
        if !self.is_dialog() && !is_color && !action.is_some_and(is_choice) {
            return Outcome::Stays;
        }
        if let Some(Action::Group(index)) = action {
            self.toggle(index);
            return Outcome::Stays;
        }
        match (self.content.take(), action) {
            (Some(Content::Menu { menu, entries, .. }), Some(Action::Extension(index))) => {
                let entry = &entries[index];
                if let MenuKind::Item { id, .. } = &entry.kind {
                    let click = ExtensionClick {
                        page: self.page,
                        extension_id: entry.extension_id.clone(),
                        item: id.clone(),
                        info: menu.element_info().clone(),
                    };
                    menu.dismiss();
                    return Outcome::Extension(click);
                }
            }
            (
                Some(Content::Color {
                    mut control,
                    picker,
                }),
                _,
            ) => {
                control.select(Some(picker.color()));
                control.submit();
            }
            (Some(Content::Select(mut select)), Some(Action::Option(id))) => {
                select.select(vec![id]);
                select.submit();
            }
            (Some(Content::Menu { menu, .. }), Some(Action::Window(is_private))) => {
                let link = menu.element_info().link_url.clone();
                menu.dismiss();
                if let Some(link) = link {
                    return Outcome::OpenWindow(link, is_private);
                }
            }
            (Some(Content::Menu { menu, .. }), Some(Action::Menu(action))) => {
                // Sanderling's own way leaves the page that the link is on in front.
                let link = match action {
                    ContextMenuAction::OpenLinkInNewWebView => menu.element_info().link_url.clone(),
                    ContextMenuAction::OpenImageInNewView => menu.element_info().image_url.clone(),
                    _ => None,
                };
                if let Some(link) = link {
                    menu.dismiss();
                    return Outcome::Open(link);
                }
                let copied = match action {
                    ContextMenuAction::CopyLink => menu.element_info().link_url.clone(),
                    ContextMenuAction::CopyImageLink => menu.element_info().image_url.clone(),
                    _ => None,
                };
                if let Some(link) = copied {
                    menu.dismiss();
                    return Outcome::Copy(link);
                }
                menu.select(action);
            }
            (
                Some(Content::Dialog {
                    mut dialog, field, ..
                }),
                _,
            ) => {
                if let SimpleDialog::Prompt(prompt) = &mut dialog {
                    prompt.set_current_value(field.text());
                }
                dialog.confirm();
            }
            _ => {}
        }
        Outcome::Closed
    }

    /// Opens or closes a group of an extension's items, in the same menu.
    fn toggle(&mut self, index: usize) {
        let Some(Content::Menu {
            menu,
            entries,
            open,
            own_rows,
        }) = &mut self.content
        else {
            return;
        };
        if open.contains(&index) {
            open.retain(|other| *other != index);
        } else {
            open.push(index);
        }
        self.rows.truncate(*own_rows);
        self.rows.extend(extension_rows(entries, Some(open)));
        let point = menu.position().min.to_f64();
        let (x, y) = (point.x + self.room.left, point.y + self.room.top);
        let size = (self.place.width(), list_height(&self.rows, self.room));
        self.place = below(Rect::new(x, y, x, y), size, self.room);
        self.keep_chosen_in_sight();
    }

    pub fn dismiss(&mut self) -> Outcome {
        match self.content.take() {
            Some(Content::Dialog { dialog, .. }) => dialog.dismiss(),
            // Keeps what was selected before.
            Some(Content::Select(select)) => select.submit(),
            Some(Content::Menu { menu, .. }) => menu.dismiss(),
            // The same as before.
            Some(Content::Color { control, .. }) => control.submit(),
            None => {}
        }
        Outcome::Closed
    }

    /// The point on it, in pixels of a screen without scaling.
    fn inside(&self, point: DevicePoint) -> (f64, f64) {
        (
            (f64::from(point.x) - self.place.x0) / self.room.scale,
            (f64::from(point.y) - self.place.y0) / self.room.scale,
        )
    }

    fn row_at(&self, point: DevicePoint) -> Option<usize> {
        if self.is_dialog() || !self.contains(point) {
            return None;
        }
        let y = self.inside(point).1 - PADDING + self.offset;
        let index = (y / ROW).floor();
        let row = self.rows.get(index as usize).filter(|_| index >= 0.0)?;
        is_choice(row.action).then_some(index as usize)
    }

    fn with_chosen_in_sight(mut self) -> Self {
        self.keep_chosen_in_sight();
        self
    }

    fn keep_chosen_in_sight(&mut self) {
        self.is_drawn = false;
        if let Some(chosen) = self.chosen {
            let height = self.place.height() / self.room.scale - 2.0 * PADDING;
            let top = chosen as f64 * ROW;
            self.set_offset(self.offset.min(top).max(top + ROW - height));
        }
    }

    fn set_offset(&mut self, offset: f64) {
        let height = self.place.height() / self.room.scale - 2.0 * PADDING;
        let most = (self.rows.len() as f64 * ROW - height).max(0.0);
        self.offset = offset.clamp(0.0, most);
        self.is_drawn = false;
    }

    pub fn draw(&mut self, fonts: &mut Fonts, theme: Theme) {
        if !self.is_drawn {
            self.is_drawn = true;
            self.draw_picture(fonts, theme);
        }
        self.canvas
            .show(self.place.x0.round() as i32, self.place.y0.round() as i32);
    }

    fn draw_picture(&mut self, fonts: &mut Fonts, theme: Theme) {
        let colors = strip::colors(theme);
        let scale = self.room.scale;
        let canvas = &mut self.canvas;
        let (width, height) = (self.place.width() / scale, self.place.height() / scale);
        canvas.begin(
            self.place.width().round() as u32,
            self.place.height().round() as u32,
        );
        let whole = scaled(Rect::new(0.0, 0.0, width, height), scale);
        canvas.fill(&whole, colors.faint);
        canvas.fill(&whole.inset(-scale.round().max(1.0)), colors.front);
        let size = (strip::TEXT_SIZE * scale) as f32;

        if let Some(Content::Color { picker, .. }) = &mut self.content {
            picker.draw(canvas, fonts, colors, scale);
        } else if let Some(Content::Dialog {
            dialog,
            lines,
            field,
            buttons,
        }) = &self.content
        {
            for (index, line) in lines.iter().enumerate() {
                let y = (DIALOG_PADDING + index as f64 * LINE + 14.0) * scale;
                // The first says which site this is.
                let color = if index == 0 {
                    colors.faint
                } else {
                    colors.text
                };
                canvas.text(line, size, (DIALOG_PADDING * scale, y), color);
            }
            if let SimpleDialog::Prompt(_) = dialog {
                let bottom = buttons[0].y0 - DIALOG_PADDING / 2.0;
                let place = Rect::new(
                    DIALOG_PADDING,
                    bottom - FIELD,
                    width - DIALOG_PADDING,
                    bottom,
                );
                strip::draw_field(canvas, fonts, field, place, true, scale, colors);
            }
            for (index, place) in buttons.iter().enumerate() {
                let (label, back, text) = match index {
                    0 => ("OK", colors.accent, colors.front),
                    _ => ("Cancel", colors.field, colors.text),
                };
                canvas.fill(&rounded(*place, 6.0, scale), back);
                let line = fonts.line(label, size);
                let x = place.center().x * scale - f64::from(line.width) / 2.0;
                let y = (place.center().y + strip::TEXT_SIZE * 0.36) * scale;
                canvas.text(&line, size, (x, y), text);
            }
        } else {
            canvas.clip(whole.inset(-(PADDING - 2.0) * scale));
            for (index, row) in self.rows.iter().enumerate() {
                let top = PADDING + index as f64 * ROW - self.offset;
                if top + ROW < 0.0 || top > height {
                    continue;
                }
                let place = Rect::new(4.0, top, width - 4.0, top + ROW);
                if row.action == Action::Separator {
                    let line =
                        Rect::new(10.0, top + ROW / 2.0, width - 10.0, top + ROW / 2.0 + 1.0);
                    canvas.fill(&scaled(line, scale), colors.hover);
                    continue;
                }
                if self.chosen == Some(index) {
                    canvas.fill(&rounded(place, 4.0, scale), colors.selection);
                }
                let color = if is_choice(row.action) {
                    colors.text
                } else {
                    colors.faint
                };
                let line = fonts.line(&row.label, size);
                let left = INDENT * if row.is_indented { 2.0 } else { 1.0 };
                let baseline = top + ROW / 2.0 + strip::TEXT_SIZE * 0.36;
                canvas.text(&line, size, (left * scale, baseline * scale), color);
                if let Some(sign) = row.sign {
                    let lines = match sign {
                        Sign::Closed => ARROW_RIGHT,
                        Sign::Open => ARROW_DOWN,
                        Sign::Checked => CHECK,
                    };
                    let center = Point::new(width - INDENT - 2.0, top + ROW / 2.0);
                    draw_lines(canvas, center, lines, scale, color);
                }
            }
            canvas.unclip();
        }
        self.canvas.finish();
    }
}

fn is_choice(action: Action) -> bool {
    !matches!(action, Action::None | Action::Separator)
}

fn option_row(option: &SelectElementOption, is_indented: bool) -> Row {
    Row {
        label: short(&option.label),
        action: if option.is_disabled {
            Action::None
        } else {
            Action::Option(option.id)
        },
        is_indented,
        sign: None,
    }
}

fn menu_row(item: &ContextMenuItem) -> Row {
    let (label, action) = match item {
        ContextMenuItem::Item {
            label,
            action,
            enabled,
        } => {
            // Servo has views where Sanderling has tabs.
            let label = match action {
                ContextMenuAction::OpenLinkInNewWebView => "Open link in new tab",
                ContextMenuAction::OpenImageInNewView => "Open image in new tab",
                _ => label,
            };
            let action = if *enabled {
                Action::Menu(*action)
            } else {
                Action::None
            };
            (short(label), action)
        }
        ContextMenuItem::Separator => (String::new(), Action::Separator),
    };
    Row {
        label,
        action,
        is_indented: false,
        sign: None,
    }
}

const ARROW_DOWN: &[&[(f64, f64)]] = &[&[(-4.0, -2.0), (0.0, 2.0), (4.0, -2.0)]];

/// The entries that show, which are those in no group that is closed. All are open for None.
fn extension_rows(entries: &[MenuEntry], open: Option<&[usize]>) -> Vec<Row> {
    let mut rows = Vec::new();
    // Entries deeper than this are in a closed group.
    let mut deepest = usize::MAX;
    for (index, entry) in entries.iter().enumerate() {
        if entry.depth > deepest {
            continue;
        }
        deepest = usize::MAX;
        let (action, sign) = match entry.kind {
            MenuKind::Separator => (Action::Separator, None),
            MenuKind::Group if open.is_none_or(|open| open.contains(&index)) => {
                (Action::Group(index), Some(Sign::Open))
            }
            MenuKind::Group => {
                deepest = entry.depth;
                (Action::Group(index), Some(Sign::Closed))
            }
            MenuKind::Item { is_checked, .. } => {
                let sign = is_checked.then_some(Sign::Checked);
                (Action::Extension(index), sign)
            }
        };
        rows.push(Row {
            // Deeper levels look the same as the second, and few extensions have them.
            label: short(&entry.label),
            action: if entry.is_enabled || action == Action::Separator {
                action
            } else {
                Action::None
            },
            is_indented: entry.depth > 0,
            sign,
        });
    }
    rows
}

fn list_height(rows: &[Row], room: Room) -> f64 {
    ((rows.len() as f64 * ROW + 2.0 * PADDING) * room.scale).round()
}

fn short(label: &str) -> String {
    label.trim().chars().take(LONGEST_LABEL).collect()
}

/// The size of a list on the screen, at least as wide as the element it belongs to.
fn list_size(rows: &[Row], fonts: &mut Fonts, room: Room, element: f64) -> (f64, f64) {
    /// Measuring more takes too long, and the longest are rarely far down.
    const MEASURED: usize = 300;
    let size = (strip::TEXT_SIZE * room.scale) as f32;
    let widest = rows
        .iter()
        .take(MEASURED)
        .map(|row| {
            let mut indents = if row.is_indented { 3.0 } else { 2.0 };
            if row.sign.is_some() {
                indents += 1.0;
            }
            f64::from(fonts.line(&row.label, size).width) + indents * INDENT * room.scale
        })
        .fold(0.0, f64::max);
    let width = widest
        .clamp(NARROWEST * room.scale, WIDEST * room.scale)
        .max(element)
        .min(room.width);
    (width.round(), list_height(rows, room))
}

/// The place for a list: under an element, or above it if there is more room.
pub fn below(element: Rect, (width, height): (f64, f64), room: Room) -> Rect {
    let left = element.x0.min(room.width - width).max(0.0);
    let bottom_of_element = element.y1.clamp(room.top, room.height);
    let top_of_element = element.y0.clamp(room.top, room.height);
    let (under, over) = (room.height - bottom_of_element, top_of_element - room.top);
    let (top, height) = if height <= under || under >= over {
        (bottom_of_element, height.min(under))
    } else {
        let height = height.min(over);
        (top_of_element - height, height)
    };
    Rect::new(left, top, left + width, top + height.max(1.0))
}

fn dialog_content(
    site: &str,
    dialog: SimpleDialog,
    fonts: &mut Fonts,
    room: Room,
) -> (Content, Rect) {
    let size = (strip::TEXT_SIZE * room.scale) as f32;
    let width = DIALOG_WIDTH.min((room.width - room.left) / room.scale);
    let message: String = dialog.message().chars().take(LONGEST_MESSAGE).collect();
    let text_width = ((width - 2.0 * DIALOG_PADDING) * room.scale) as f32;
    let mut lines = vec![fonts.line(&format!("{site} says"), size)];
    lines.extend(
        wrap(&message, |text| fonts.line(text, size).width <= text_width)
            .iter()
            .take(MOST_LINES)
            .map(|text| fonts.line(text, size)),
    );
    let mut field = TextField::default();
    let mut height = DIALOG_PADDING + lines.len() as f64 * LINE + DIALOG_PADDING / 2.0;
    if let SimpleDialog::Prompt(prompt) = &dialog {
        field.set(prompt.current_value());
        field.select_all();
        height += FIELD + DIALOG_PADDING / 2.0;
    }
    let count = if matches!(dialog, SimpleDialog::Alert(_)) {
        1
    } else {
        2
    };
    let buttons = (0..count)
        .map(|index| {
            let right = width - DIALOG_PADDING - index as f64 * (BUTTON.0 + 8.0);
            Rect::new(right - BUTTON.0, height, right, height + BUTTON.1)
        })
        .collect();
    height += BUTTON.1 + DIALOG_PADDING;

    let (width, height) = ((width * room.scale).round(), (height * room.scale).round());
    let place = centered(width, height, room);
    let content = Content::Dialog {
        dialog,
        lines,
        field,
        buttons,
    };
    (content, place)
}

pub fn centered(width: f64, height: f64, room: Room) -> Rect {
    let left = ((room.width + room.left - width) / 2.0)
        .min(room.width - width)
        .max(0.0)
        .round();
    let top = room.top + ((room.height - room.top - height) / 4.0).max(0.0).round();
    Rect::new(left, top, left + width, top + height)
}

/// Splits a text into lines that fit.
pub fn wrap(text: &str, mut fits: impl FnMut(&str) -> bool) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_inclusive(' ') {
            let mut longer = format!("{line}{word}");
            if !line.is_empty() && !fits(longer.trim_end()) {
                lines.push(line);
                longer = word.to_owned();
            }
            // One long word goes over several lines.
            while !fits(longer.trim_end()) {
                let mut end = 0;
                for (start, character) in longer.char_indices() {
                    let next = start + character.len_utf8();
                    if end > 0 && !fits(&longer[..next]) {
                        break;
                    }
                    end = next;
                }
                if end == longer.len() {
                    break;
                }
                let rest = longer.split_off(end);
                lines.push(std::mem::replace(&mut longer, rest));
            }
            line = longer;
        }
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping() {
        let wrap = |text| wrap(text, |line| line.chars().count() <= 6);
        assert_eq!(wrap("one two three"), ["one ", "two ", "three"]);
        assert_eq!(wrap("a\n\nb"), ["a", "", "b"]);
        assert_eq!(wrap("abcdefghijklmnop"), ["abcdef", "ghijkl", "mnop"]);
        assert_eq!(wrap(""), Vec::<String>::new());
    }

    #[test]
    fn placing_lists() {
        let room = Room {
            width: 800.0,
            height: 600.0,
            left: 0.0,
            top: 76.0,
            scale: 1.0,
        };
        let element = |y: f64| Rect::new(700.0, y, 780.0, y + 20.0);
        let place = below(element(100.0), (200.0, 300.0), room);
        assert_eq!(place, Rect::new(600.0, 120.0, 800.0, 420.0));
        let place = below(element(500.0), (200.0, 300.0), room);
        assert_eq!(place, Rect::new(600.0, 200.0, 800.0, 500.0));
        let place = below(element(100.0), (200.0, 3000.0), room);
        assert_eq!(place, Rect::new(600.0, 120.0, 800.0, 600.0));
    }
}
