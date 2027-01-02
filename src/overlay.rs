//! What the browser shows on top of a page because the page asked for it: the list of a drop-down,
//! the right-click menu, colours, and messages.

use std::rc::Rc;
use std::time::{Duration, Instant};

use sanderling::extensions::{MenuEntry, MenuKind};
use sanderling::spelling;
use serde_json::Value;
use servo::{
    ContextMenu, ContextMenuAction, ContextMenuElementInformation,
    ContextMenuElementInformationFlags, ContextMenuItem, DevicePoint,
    EmbedderControl, EmbedderControlId, SelectElement, SelectElementOption,
    SelectElementOptionOrOptgroup, SimpleDialog, WebViewId, WindowRenderingContext,
};
use url::Url;
use vello_cpu::kurbo::{Point, Rect, Vec2};
use winit::window::Theme;

use crate::address;
use crate::browser::own_key::Grant;
use crate::canvas::Canvas;
use crate::color_picker::{self, ColorPicker};
use crate::menu::{ARROW_RIGHT, CHECK};
use crate::model_page;
use crate::parts::{Kind, Part, RowState};
use crate::permissions;
use crate::question::{self, Consent, FocusAnswer, Question};
use crate::screen_chooser::{Picked, ScreenChooser};
use crate::strip::{self, Colors, draw_lines, rounded, scaled};
use crate::text::{Fonts, Line};
use crate::text_field::TextField;

const ROW: f64 = 26.0;
pub const LINE: f64 = 20.0;
const PADDING: f64 = 6.0;
const INDENT: f64 = 14.0;
pub const DIALOG_WIDTH: f64 = 420.0;
pub const DIALOG_PADDING: f64 = 20.0;
pub const BUTTON: (f64, f64) = (84.0, 30.0);
const FIELD: f64 = 32.0;
const NARROWEST: f64 = 120.0;
const WIDEST: f64 = 480.0;
/// Pages choose how long their messages are.
pub const LONGEST_MESSAGE: usize = 2000;
pub const MOST_LINES: usize = 20;
const LONGEST_LABEL: usize = 200;
/// How many letters of the selected text the menu shows.
const LONGEST_SEARCH: usize = 30;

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
    Inspect(DevicePoint),
    /// It is still open.
    Stays,
    Closed,
    /// Closed, and this is to open in a new tab.
    Open(Url),
    /// Closed, and this word is one of the user's own.
    AddWord(String),
    /// Closed, and this is to be read to the user.
    ReadAloud(String),
    /// The same for a search, which the user wants to see at once.
    Search(Url),
    /// Closed, and there is to be a 3D model of these words from the page.
    MakeModel(WebViewId, String),
    /// The same in a new window, which can be a private one.
    OpenWindow(Url, bool),
    /// Puts an address into the clipboard.
    Copy(Url),
    /// Closed, and this is to be saved: what a link on this page leads to, or a file that is in the
    /// page with the second address.
    SaveLink(WebViewId, Url),
    SaveFile(WebViewId, Url, Url),
    /// Closed, and the picture itself is to go into the clipboard. The addresses are as above.
    CopyPicture(WebViewId, Url, Url),
    SavePage,
    /// Closed, and this item of an extension was chosen.
    Extension(ExtensionClick),
    /// Closed, and this address is to go to its app.
    OpenApp(Url),
    /// Closed, and this is what the user says to a page that wants devices. The numbers are those of
    /// the devices that were chosen, one for each kind.
    Consent(WebViewId, Consent, Vec<usize>),
    /// Closed, and this is what the user says to a page that wants something else.
    Permit(WebViewId, permissions::Kind, Consent),
    /// Closed, and the user allows this for their API key.
    Grant(Grant),
    /// Closed, and this is what the user says about a page that does not seem to fit their work.
    Focus(WebViewId, FocusAnswer),
    /// Closed, and the user wants to leave a page or not, see `browser/leaving.rs`.
    Leave(u64, bool),
    /// Closed, and the page gets the screen or window with this number, or none.
    Share(WebViewId, Option<usize>),
}

/// A click or a key this soon after a question has come was meant for the page. So are those that
/// follow it fast, as in a game.
const CALM: Duration = Duration::from_millis(500);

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
    Inspect,
    Option(usize),
    Menu(ContextMenuAction),
    /// Opens the link in a new window, which can be a private one.
    Window(bool),
    Save(Saved),
    CopyPicture,
    SearchText,
    ShowModel,
    SearchPicture,
    ReadAloud,
    /// Puts a word in place of a misspelled one, by its index in the suggestions.
    Correct(usize),
    AddWord,
    /// Puts the address of a video or sound into the clipboard.
    CopyAddress(Saved),
    /// An item of an extension, by its index. A group opens and closes.
    Extension(usize),
    Group(usize),
    /// The name of a group, or something that cannot be used now.
    None,
    Separator,
}

#[derive(Clone, Copy, PartialEq)]
enum Saved {
    Link,
    Picture,
    Video,
    Sound,
    Page,
}

impl Saved {
    /// What can be saved or copied where a menu was opened.
    fn all(info: &ContextMenuElementInformation) -> Vec<(Action, &'static str)> {
        let mut all = Vec::new();
        let has_address = |url: &Option<Url>| {
            (url.as_ref()).is_some_and(|url| matches!(url.scheme(), "http" | "https" | "file"))
        };
        let is_stream = info.flags.contains(ContextMenuElementInformationFlags::Stream);
        // Scripts can keep a whole file under such an address too.
        let is_file = |url: &Option<Url>| {
            let is_kept = url.as_ref().is_some_and(|url| matches!(url.scheme(), "blob" | "data"));
            !is_stream && (has_address(url) || is_kept)
        };
        if has_address(&info.link_url) {
            all.push((Action::Save(Self::Link), "Save link as…"));
        }
        if info.image_url.is_some() {
            all.push((Action::Save(Self::Picture), "Save image as…"));
            all.push((Action::CopyPicture, "Copy image"));
        }
        let is_video = info.video_url.is_some();
        if is_file(&info.video_url) {
            all.push((Action::Save(Self::Video), "Save video as…"));
        } else if is_stream && is_video {
            // So that nobody looks for it.
            all.push((Action::None, "Save video as… (a stream, not a file)"));
        }
        if !is_stream && has_address(&info.video_url) {
            all.push((Action::CopyAddress(Self::Video), "Copy video link"));
        }
        if is_file(&info.audio_url) {
            all.push((Action::Save(Self::Sound), "Save audio as…"));
        }
        if !is_stream && has_address(&info.audio_url) {
            all.push((Action::CopyAddress(Self::Sound), "Copy audio link"));
        }
        let has_text = info.selection.as_ref().is_some_and(|text| !text.is_empty())
            || (info.flags).intersects(
                ContextMenuElementInformationFlags::EditableText
                    | ContextMenuElementInformationFlags::Selection,
            );
        if all.is_empty() && !has_text && info.video_url.is_none() && info.audio_url.is_none() {
            all.push((Action::Save(Self::Page), "Save page as…"));
        }
        all
    }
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
        /// For a misspelled word.
        suggestions: Vec<String>,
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
    Question(question::Asked),
    /// The screens and windows that a page can get.
    Screens(ScreenChooser),
}

pub struct Overlay {
    /// The page that it belongs to. None if the tab has none.
    pub page: Option<WebViewId>,
    /// None if no page has asked for it.
    id: Option<EmbedderControlId>,
    canvas: Canvas,
    room: Room,
    /// On the window, in pixels of the screen.
    place: Rect,
    content: Option<Content>,
    rows: Vec<Row>,
    chosen: Option<usize>,
    /// How far a list has scrolled.
    offset: f64,
    /// For what the browser itself asks: since when it has been on the screen without a click or a
    /// key that was not meant for it.
    calm_since: Option<Instant>,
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
        can_inspect: bool,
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
                // Not in the side panel, whose pages are those of extensions.
                if can_inspect {
                    add_saving(&mut rows, menu.element_info());
                    add_searches(&mut rows, menu.element_info());
                    rows.push(menu_row(&ContextMenuItem::Separator));
                    rows.push(Row {
                        label: "Inspect element".into(),
                        action: Action::Inspect,
                        is_indented: false,
                        sign: None,
                    });
                }
                let suggestions = match &menu.element_info().misspelled {
                    Some(word) => spelling::suggest(word),
                    None => Vec::new(),
                };
                if menu.element_info().misspelled.is_some() {
                    rows.splice(0..0, spelling_rows(&suggestions));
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
                    suggestions,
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
                page: Some(page),
                id: Some(id),
                canvas: Canvas::new(window),
                room,
                place,
                content: Some(content),
                rows,
                chosen,
                offset: 0.0,
                calm_since: None,
                is_drawn: false,
            }
            .with_chosen_in_sight(),
        )
    }

    /// A question of the browser about a page.
    pub fn ask(
        page: Option<WebViewId>,
        question: Question,
        window: Rc<WindowRenderingContext>,
        fonts: &mut Fonts,
        room: Room,
    ) -> Self {
        let (asked, size) = question::Asked::new(question, fonts, room);
        Self::of_browser(page, Content::Question(asked), size, window, room)
    }

    /// Lets the user choose a screen or a window for a page.
    pub fn choose_screen(
        page: WebViewId,
        chooser: ScreenChooser,
        window: Rc<WindowRenderingContext>,
        room: Room,
    ) -> Self {
        let size = chooser.size();
        Self::of_browser(Some(page), Content::Screens(chooser), size, window, room)
    }

    fn of_browser(
        page: Option<WebViewId>,
        content: Content,
        (width, height): (f64, f64),
        window: Rc<WindowRenderingContext>,
        room: Room,
    ) -> Self {
        let (width, height) = ((width * room.scale).round(), (height * room.scale).round());
        Self {
            page,
            id: None,
            canvas: Canvas::new(window),
            room,
            place: centered(width, height, room),
            content: Some(content),
            rows: Vec::new(),
            chosen: None,
            offset: 0.0,
            calm_since: None,
            is_drawn: false,
        }
    }

    pub fn is(&self, id: EmbedderControlId) -> bool {
        self.id == Some(id)
    }

    /// Whether it is about a link for another app.
    pub fn is_app_question(&self) -> bool {
        matches!(&self.content, Some(Content::Question(asked)) if asked.is_about_app())
    }

    /// Whether it asks if a page belongs to the user's work.
    pub fn is_about_focus(&self) -> bool {
        matches!(&self.content, Some(Content::Question(asked)) if asked.is_about_focus())
    }

    /// The number of a question about leaving a page.
    pub fn leaving(&self) -> Option<u64> {
        match &self.content {
            Some(Content::Question(asked)) => asked.leaving(),
            _ => None,
        }
    }

    /// Whether the browser itself asks or says something.
    /// Whether it has to be drawn again all the time.
    pub fn is_moving(&self) -> bool {
        matches!(&self.content, Some(Content::Question(asked)) if asked.is_moving())
    }

    pub fn is_question(&self) -> bool {
        matches!(self.content, Some(Content::Question(_)))
    }

    /// Whether the page waits for something that the user has to allow.
    pub fn is_consent(&self) -> bool {
        match &self.content {
            Some(Content::Question(asked)) => asked.is_consent(),
            content => matches!(content, Some(Content::Screens(_))),
        }
    }

    /// The button that Enter goes to first then.
    pub fn first_button(&self) -> usize {
        match &self.content {
            Some(Content::Question(asked)) => asked.first_button(),
            _ => 0,
        }
    }

    /// The same only about devices and screens.
    pub fn asks_for_devices(&self) -> bool {
        match &self.content {
            Some(Content::Question(asked)) => asked.asks_for_devices(),
            content => matches!(content, Some(Content::Screens(_))),
        }
    }

    /// What else the page waits for.
    pub fn permission(&self) -> Option<permissions::Kind> {
        match &self.content {
            Some(Content::Question(asked)) => asked.permission(),
            _ => None,
        }
    }

    pub fn is_screens(&self) -> bool {
        matches!(self.content, Some(Content::Screens(_)))
    }

    fn is_of_browser(&self) -> bool {
        matches!(self.content, Some(Content::Question(_) | Content::Screens(_)))
    }

    /// Another tab is on the screen now.
    pub fn hidden(&mut self) {
        self.calm_since = None;
    }

    /// Has the next click or key wait again before it can be an answer.
    pub fn calm_down(&mut self) {
        self.calm_since = self.calm_since.map(|_| Instant::now());
    }

    /// Whether a click or a key now can be an answer. If not, that has to wait once more.
    fn is_calm(&mut self) -> bool {
        if !self.is_of_browser() {
            return true;
        }
        let is_calm = (self.calm_since).is_some_and(|since| since.elapsed() >= CALM);
        if !is_calm && self.calm_since.is_some() {
            self.calm_since = Some(Instant::now());
        }
        is_calm
    }

    pub fn is_closed(&self) -> bool {
        self.content.is_none()
    }

    /// Messages stay until they are answered. Clicking elsewhere closes the others.
    pub fn is_dialog(&self) -> bool {
        matches!(self.content, Some(Content::Dialog { .. })) || self.is_of_browser()
    }

    /// What a program says to a message of a page.
    pub fn answer_dialog(&mut self, accepts: bool, text: Option<&str>) {
        // Not what the browser asks.
        let taken = self.content.take_if(|content| matches!(content, Content::Dialog { .. }));
        if let Some(Content::Dialog { mut dialog, .. }) = taken {
            if let (SimpleDialog::Prompt(prompt), Some(text)) = (&mut dialog, text) {
                prompt.set_current_value(text);
            }
            match accepts {
                true => dialog.confirm(),
                false => dialog.dismiss(),
            }
        }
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
        let is_changed = match &mut self.content {
            Some(Content::Question(asked)) => asked.mouse_moved(inside),
            Some(Content::Screens(chooser)) => chooser.mouse_moved(inside),
            _ => false,
        };
        if is_changed {
            self.is_drawn = false;
            return true;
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
        // Choosing does nothing yet.
        let has_chosen = match &mut self.content {
            Some(Content::Question(asked)) => asked.choose_at(inside),
            Some(Content::Screens(chooser)) => chooser.choose_at(inside),
            _ => false,
        };
        self.is_drawn &= !has_chosen;
        if has_chosen || !self.is_calm() {
            return Outcome::Stays;
        }
        match &self.content {
            Some(Content::Question(asked)) => {
                return match asked.button_at(inside) {
                    Some(button) => self.answer(button),
                    None => Outcome::Stays,
                };
            }
            Some(Content::Screens(chooser)) => {
                return match chooser.button_at(inside) {
                    Some(picked) => self.share(picked),
                    None => Outcome::Stays,
                };
            }
            _ => {}
        }
        if let Some(Content::Dialog { buttons, .. }) = &self.content {
            let button = buttons.iter().position(|button| button.contains(inside));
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

    /// The user has pressed a button of a question.
    fn answer(&mut self, button: usize) -> Outcome {
        match self.content.take() {
            Some(Content::Question(asked)) => asked.answer(self.page, button),
            _ => Outcome::Closed,
        }
    }

    fn share(&mut self, picked: Picked) -> Outcome {
        self.content = None;
        let number = match picked {
            Picked::Source(number) => Some(number),
            Picked::Cancel => None,
        };
        self.page.map_or(Outcome::Closed, |page| Outcome::Share(page, number))
    }

    pub fn is_color(&self) -> bool {
        matches!(self.content, Some(Content::Color { .. }))
    }

    pub fn area(&self) -> Rect {
        self.place
    }

    /// The rows of a list by their numbers, without the lines between them. The buttons of a message
    /// are 0 and 1, its text box is 2, and its lines start at 10. For those of a colour see there.
    pub fn parts(&self) -> Vec<Part> {
        let (corner, scale) = (self.place.origin(), self.room.scale);
        let width = self.place.width() / scale;
        let part = |id, kind, name: &str, place| Part::new(id, kind, name, place, corner, scale);
        let (lines, buttons, labels) = match &self.content {
            Some(Content::Color { picker, .. }) => return picker.pieces(corner, scale),
            Some(Content::Dialog { lines, buttons, .. }) => (lines, buttons, ["OK", "Cancel"]),
            Some(Content::Question(asked)) => return asked.parts(corner, scale),
            Some(Content::Screens(chooser)) => return chooser.parts(corner, scale),
            _ => {
                let rows = self.rows.iter().enumerate();
                let rows = rows.filter(|(_, row)| row.action != Action::Separator);
                return rows
                    .map(|(index, row)| {
                        let top = PADDING + index as f64 * ROW - self.offset;
                        let state = RowState {
                            is_chosen: self.chosen == Some(index),
                            is_checked: (row.sign == Some(Sign::Checked)).then_some(true),
                            is_open: match row.sign {
                                Some(Sign::Open) => Some(true),
                                Some(Sign::Closed) => Some(false),
                                _ => None,
                            },
                        };
                        let place = Rect::new(4.0, top, width - 4.0, top + ROW);
                        part(index, Kind::Row(state), &row.label, place).enabled(is_choice(row.action))
                    })
                    .collect();
            }
        };
        let mut parts = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let top = DIALOG_PADDING + index as f64 * LINE;
            let place = Rect::new(DIALOG_PADDING, top, width - DIALOG_PADDING, top + LINE);
            parts.push(part(10 + index, Kind::Text, &line.text, place));
        }
        if let Some(Content::Dialog {
            dialog: SimpleDialog::Prompt(_),
            field,
            ..
        }) = &self.content
        {
            let place = prompt_area(buttons[0], width);
            parts.push(Part::field(PROMPT, "Answer", field, place, corner, scale));
        }
        for (index, place) in buttons.iter().enumerate() {
            parts.push(part(index, Kind::Button, labels[index], *place));
        }
        parts
    }

    /// The number of the text box, if there is one.
    pub fn field_id(&self) -> Option<usize> {
        match &self.content {
            Some(Content::Color { .. }) => Some(color_picker::FIELD_ID),
            Some(Content::Dialog {
                dialog: SimpleDialog::Prompt(_),
                ..
            }) => Some(PROMPT),
            _ => None,
        }
    }

    /// Chooses another colour with the arrow keys.
    pub fn nudge(&mut self, id: usize, right: f64, up: f64) {
        if let Some(Content::Color { picker, .. }) = &mut self.content {
            picker.nudge(id, right, up);
            self.is_drawn = false;
        }
    }

    /// Takes a row by its number.
    pub fn choose(&mut self, index: usize) -> Outcome {
        if let Some(Content::Screens(chooser)) = &mut self.content {
            // Enter on what is chosen already shares it.
            let is_again = chooser.is_chosen(index);
            if !is_again && chooser.choose(index) {
                self.is_drawn = false;
                return Outcome::Stays;
            }
            return if is_again { self.accept() } else { Outcome::Stays };
        }
        if self.rows.get(index).is_none_or(|row| !is_choice(row.action)) {
            return Outcome::Stays;
        }
        self.chosen = Some(index);
        self.accept()
    }

    /// Goes to the first or the last row that can be chosen.
    pub fn step_to_end(&mut self, last: bool) {
        self.chosen = None;
        self.step(!last);
    }

    /// Goes on by as many rows as show.
    pub fn step_page(&mut self, forward: bool) {
        let rows = (self.place.height() / self.room.scale - 2.0 * PADDING) / ROW;
        for _ in 1..(rows as usize).max(2) {
            self.step(forward);
        }
    }

    pub fn scroll(&mut self, pixels: f64) {
        if let Some(Content::Screens(chooser)) = &mut self.content {
            self.is_drawn &= !chooser.scroll(pixels / self.room.scale);
            return;
        }
        self.set_offset(self.offset - pixels / self.room.scale);
    }

    /// Has something with this number in sight, before the keys go to it.
    pub fn reveal(&mut self, id: usize) {
        if let Some(Content::Screens(chooser)) = &mut self.content {
            chooser.reveal(id);
            self.is_drawn = false;
        }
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
        // A held key comes again and again, and never gets there.
        if !self.is_calm() {
            return Outcome::Stays;
        }
        match &self.content {
            // Nobody lets a page look into the room by a key that was meant for something else: one
            // has to go to a button first.
            Some(Content::Question(asked)) if asked.is_consent() => return Outcome::Stays,
            Some(Content::Question(_)) => return self.answer(0),
            Some(Content::Screens(chooser)) => {
                return match chooser.accept() {
                    Some(picked) => self.share(picked),
                    None => Outcome::Stays,
                };
            }
            _ => {}
        }
        // Pages have asked for all the others.
        let Some(owner) = self.page else {
            return self.dismiss();
        };
        match (self.content.take(), action) {
            (Some(Content::Menu { menu, .. }), Some(Action::Inspect)) => {
                let point = menu.position().min.to_f32();
                menu.dismiss();
                return Outcome::Inspect(point);
            }
            (Some(Content::Menu { menu, entries, .. }), Some(Action::Extension(index))) => {
                let entry = &entries[index];
                if let MenuKind::Item { id, .. } = &entry.kind {
                    let click = ExtensionClick {
                        page: owner,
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
            (Some(Content::Menu { menu, .. }), Some(Action::Save(what))) => {
                let info = menu.element_info().clone();
                menu.dismiss();
                let url = match what {
                    Saved::Page => return Outcome::SavePage,
                    Saved::Link => match info.link_url {
                        Some(url) => return Outcome::SaveLink(owner, url),
                        None => None,
                    },
                    Saved::Picture => info.image_url,
                    Saved::Video => info.video_url,
                    Saved::Sound => info.audio_url,
                };
                let page = info.frame.map(|(_, url)| url).or(info.page_url);
                if let Some(url) = url {
                    let page = page.unwrap_or_else(|| url.clone());
                    return Outcome::SaveFile(owner, url, page);
                }
            }
            (Some(Content::Menu { menu, .. }), Some(Action::CopyPicture)) => {
                let info = menu.element_info().clone();
                menu.dismiss();
                if let Some(url) = info.image_url {
                    let page = info.frame.map(|(_, url)| url).or(info.page_url);
                    let page = page.unwrap_or_else(|| url.clone());
                    return Outcome::CopyPicture(owner, url, page);
                }
            }
            (Some(Content::Menu { menu, .. }), Some(Action::ReadAloud)) => {
                let text = menu.element_info().selection.clone();
                menu.dismiss();
                if let Some(text) = text {
                    return Outcome::ReadAloud(text);
                }
            }
            (
                Some(Content::Menu { menu, .. }),
                Some(action @ (Action::SearchText | Action::SearchPicture | Action::ShowModel)),
            ) => {
                let info = menu.element_info().clone();
                menu.dismiss();
                let search = match action {
                    Action::SearchText => text_search(&info).map(|(url, _)| url),
                    Action::ShowModel => model_of(&info).map(|(url, _)| url),
                    _ => picture_search(&info).map(|(url, _)| url),
                };
                if let Some(url) = search {
                    return Outcome::Search(url);
                }
                if let Some(words) = made_model_of(&info).filter(|_| action == Action::ShowModel) {
                    return Outcome::MakeModel(owner, words);
                }
            }
            (
                Some(Content::Menu {
                    menu, suggestions, ..
                }),
                Some(Action::Correct(index)),
            ) => {
                if let Some(word) = suggestions.into_iter().nth(index) {
                    menu.correct_spelling(word);
                }
            }
            (Some(Content::Menu { menu, .. }), Some(Action::AddWord)) => {
                let word = menu.element_info().misspelled.clone();
                menu.dismiss();
                if let Some(word) = word {
                    return Outcome::AddWord(word);
                }
            }
            (Some(Content::Menu { menu, .. }), Some(Action::CopyAddress(what))) => {
                let info = menu.element_info().clone();
                menu.dismiss();
                let url = match what {
                    Saved::Video => info.video_url,
                    _ => info.audio_url,
                };
                if let Some(url) = url {
                    return Outcome::Copy(url);
                }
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
            ..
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
            Some(Content::Question(asked)) => return asked.dismiss(self.page),
            Some(Content::Screens(_)) => return self.share(Picked::Cancel),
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

    /// Draws it again in the new colours.
    pub fn theme_changed(&mut self) {
        self.is_drawn = false;
    }

    pub fn draw(&mut self, fonts: &mut Fonts, theme: Theme) {
        if !self.is_drawn || self.is_moving() {
            self.is_drawn = true;
            self.draw_picture(fonts, theme);
        }
        if self.is_about_focus() {
            // The page waits behind it.
            let Room { width, height, left, top, .. } = self.room;
            let area = [left, top, width - left, height - top].map(|length| length.round() as i32);
            self.canvas.fill_window(area.into(), strip::colors(theme).front);
        }
        self.calm_since.get_or_insert_with(Instant::now);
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
        // Messages have an edge, but not what fills the page.
        let edge = if matches!(&self.content, Some(Content::Question(asked)) if asked.is_about_focus()) { colors.front } else { colors.faint };
        canvas.fill(&whole, edge);
        canvas.fill(&whole.inset(-scale.round().max(1.0)), colors.front);
        let size = (strip::TEXT_SIZE * scale) as f32;

        if let Some(Content::Color { picker, .. }) = &mut self.content {
            picker.draw(canvas, fonts, colors, scale);
        } else if let Some(Content::Question(asked)) = &mut self.content {
            asked.draw(canvas, fonts, colors, scale);
        } else if let Some(Content::Screens(chooser)) = &self.content {
            chooser.draw(canvas, fonts, colors, scale);
        } else if let Some(Content::Dialog {
            dialog,
            lines,
            field,
            buttons,
        }) = &self.content
        {
            let prompt = matches!(dialog, SimpleDialog::Prompt(_)).then_some(field);
            let labels = ["OK", "Cancel"];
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
            if let Some(field) = prompt {
                let place = prompt_area(buttons[0], width);
                strip::draw_field(canvas, fonts, field, place, true, scale, colors);
            }
            for (index, place) in buttons.iter().enumerate() {
                draw_button(canvas, fonts, colors, labels[index], *place, index == 0, scale);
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

/// `is_main` is for the one that most want.
pub fn draw_button(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    colors: &Colors,
    label: &str,
    place: Rect,
    is_main: bool,
    scale: f64,
) {
    let (back, text) = match is_main {
        true => (colors.accent, colors.front),
        false => (colors.field, colors.text),
    };
    canvas.fill(&rounded(place, 6.0, scale), back);
    let size = (strip::TEXT_SIZE * scale) as f32;
    let line = fonts.line(label, size);
    let x = place.center().x * scale - f64::from(line.width) / 2.0;
    let y = (place.center().y + strip::TEXT_SIZE * 0.36) * scale;
    canvas.text(&line, size, (x, y), text);
}

/// The number of the text box of a message.
const PROMPT: usize = 2;

/// Where that is, above the buttons.
fn prompt_area(button: Rect, width: f64) -> Rect {
    let bottom = button.y0 - DIALOG_PADDING / 2.0;
    Rect::new(DIALOG_PADDING, bottom - FIELD, width - DIALOG_PADDING, bottom)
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

/// The first rows of the menu for a misspelled word.
fn spelling_rows(suggestions: &[String]) -> Vec<Row> {
    let row = |label: &str, action| Row {
        label: short(label),
        action,
        is_indented: false,
        sign: None,
    };
    let mut rows: Vec<_> = (suggestions.iter().enumerate())
        .map(|(index, word)| row(word, Action::Correct(index)))
        .collect();
    if rows.is_empty() {
        rows.push(row("No suggestions", Action::None));
    }
    rows.push(row("Add to dictionary", Action::AddWord));
    rows.push(menu_row(&ContextMenuItem::Separator));
    rows
}

/// Puts each item after the last one about the same thing, and the page after the ways to go. The
/// engine has nothing about videos and sounds, so these come first.
fn add_saving(rows: &mut Vec<Row>, info: &ContextMenuElementInformation) {
    let mut media = 0;
    for (action, label) in Saved::all(info) {
        let row = Row {
            label: label.into(),
            action,
            is_indented: false,
            sign: None,
        };
        let neighbours: &[ContextMenuAction] = match action {
            Action::Save(Saved::Link) => &[
                ContextMenuAction::CopyLink,
                ContextMenuAction::OpenLinkInNewWebView,
            ],
            Action::Save(Saved::Picture) | Action::CopyPicture => {
                &[ContextMenuAction::CopyImageLink, ContextMenuAction::OpenImageInNewView]
            }
            Action::Save(Saved::Page) => &[
                ContextMenuAction::GoBack,
                ContextMenuAction::GoForward,
                ContextMenuAction::Reload,
            ],
            _ => &[],
        };
        let is_neighbour = |row: &Row| match row.action {
            Action::Menu(action) => neighbours.contains(&action),
            Action::Window(_) => action == Action::Save(Saved::Link),
            Action::Save(Saved::Picture) => action == Action::CopyPicture,
            _ => false,
        };
        let place = match neighbours {
            [] => {
                media += 1;
                media - 1
            }
            _ => (rows.iter().rposition(is_neighbour)).map_or(rows.len(), |place| place + 1),
        };
        rows.insert(place, row);
    }
    if media > 0 {
        rows.insert(media, menu_row(&ContextMenuItem::Separator));
    }
}

/// The search for the selected text, and how the menu names it.
fn text_search(info: &ContextMenuElementInformation) -> Option<(Url, String)> {
    let (url, words) = address::search_for_selection(info.selection.as_deref()?)?;
    let mut shown: String = words.chars().take(LONGEST_SEARCH).collect();
    if shown.len() < words.len() {
        shown.truncate(shown.trim_end().len());
        shown.push('…');
    }
    let name = address::search_name();
    // Not "Search Brave Search".
    let name = name.strip_suffix(" Search").unwrap_or(&name);
    Some((url, format!("Search {name} for “{shown}”")))
}

/// The 3D model for the selected text.
fn model_of(info: &ContextMenuElementInformation) -> Option<(Url, String)> {
    model_page::for_selection(info.selection.as_deref()?)
}

/// The words that a model has to be made for first.
fn made_model_of(info: &ContextMenuElementInformation) -> Option<String> {
    model_page::IS_ON.then(|| model_page::making::wish(info.selection.as_deref()?))?
}

fn picture_search(info: &ContextMenuElementInformation) -> Option<(Url, String)> {
    let url = address::search_for_picture(info.image_url.as_ref()?)?;
    Some((url, "Search image with Google Lens".into()))
}

/// Puts the searches, and reading aloud, after the ways to copy what they are about.
fn add_searches(rows: &mut Vec<Row>, info: &ContextMenuElementInformation) {
    let has_words = |text: &String| text.chars().any(char::is_alphanumeric);
    let can_read = info.selection.as_ref().is_some_and(has_words);
    let label = |search: Option<(Url, String)>| search.map(|(_, label)| label);
    let make = || made_model_of(info).map(|words| format!("Make a 3D model of “{words}”"));
    let searches = [
        (Action::SearchPicture, label(picture_search(info))),
        // Below the search, as each goes right after what it is about.
        (Action::ReadAloud, can_read.then(|| "Listen Mode".to_owned())),
        (Action::SearchText, label(text_search(info))),
        // Ends up above the search, since each goes right after copying.
        (Action::ShowModel, label(model_of(info)).or_else(make)),
    ];
    for (action, label) in searches {
        let Some(label) = label else {
            continue;
        };
        let is_before = |row: &Row| match action {
            Action::SearchPicture => row.action == Action::CopyPicture,
            _ => row.action == Action::Menu(ContextMenuAction::Copy),
        };
        let place = rows.iter().rposition(is_before).map_or(0, |place| place + 1);
        rows.insert(
            place,
            Row {
                label,
                action,
                is_indented: false,
                sign: None,
            },
        );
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
                ContextMenuAction::CopyLink => "Copy link",
                ContextMenuAction::CopyImageLink => "Copy image link",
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
    let mut field = TextField::default();
    let mut field_height = None;
    if let SimpleDialog::Prompt(prompt) = &dialog {
        field.set(prompt.current_value());
        field.select_all();
        field_height = Some(FIELD);
    }
    let count = if matches!(dialog, SimpleDialog::Alert(_)) {
        1
    } else {
        2
    };
    let title = format!("{site} says");
    let layout = Layout::new(&title, dialog.message(), field_height, count, fonts, room);
    let content = Content::Dialog {
        dialog,
        lines: layout.lines,
        field,
        buttons: layout.buttons,
    };
    (content, layout.place)
}

/// Where the parts of a message are.
struct Layout {
    lines: Vec<Line>,
    buttons: Vec<Rect>,
    place: Rect,
}

impl Layout {
    fn new(
        title: &str,
        text: &str,
        field: Option<f64>,
        count: usize,
        fonts: &mut Fonts,
        room: Room,
    ) -> Self {
        let size = (strip::TEXT_SIZE * room.scale) as f32;
        let width = DIALOG_WIDTH.min((room.width - room.left) / room.scale);
        let text: String = text.chars().take(LONGEST_MESSAGE).collect();
        let text_width = ((width - 2.0 * DIALOG_PADDING) * room.scale) as f32;
        let mut lines = vec![fonts.line(title, size)];
        lines.extend(
            wrap(&text, |text| fonts.line(text, size).width <= text_width)
                .iter()
                .take(MOST_LINES)
                .map(|text| fonts.line(text, size)),
        );
        let mut height = DIALOG_PADDING + lines.len() as f64 * LINE + DIALOG_PADDING / 2.0;
        height += field.map_or(0.0, |field| field + DIALOG_PADDING / 2.0);
        let buttons = (0..count)
            .map(|index| {
                let right = width - DIALOG_PADDING - index as f64 * (BUTTON.0 + 8.0);
                Rect::new(right - BUTTON.0, height, right, height + BUTTON.1)
            })
            .collect();
        height += BUTTON.1 + DIALOG_PADDING;
        let (width, height) = ((width * room.scale).round(), (height * room.scale).round());
        Self {
            lines,
            buttons,
            place: centered(width, height, room),
        }
    }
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
    fn searching() {
        let item = |action| {
            menu_row(&ContextMenuItem::Item {
                label: format!("{action:?}"),
                action,
                enabled: true,
            })
        };
        let labels = |info: &ContextMenuElementInformation| {
            let mut rows = vec![item(ContextMenuAction::Copy), item(ContextMenuAction::Paste)];
            add_saving(&mut rows, info);
            add_searches(&mut rows, info);
            rows.into_iter().map(|row| row.label).collect::<Vec<_>>()
        };
        let mut info = ContextMenuElementInformation {
            selection: Some("two\n words".into()),
            ..Default::default()
        };
        let search = "Search Brave for “two words”";
        assert_eq!(labels(&info), ["Copy", search, "Listen Mode", "Paste"]);
        info.selection = Some("a".repeat(99));
        let search = format!("Search Brave for “{}…”", "a".repeat(LONGEST_SEARCH));
        assert_eq!(labels(&info)[1], search);
        info.selection = None;
        info.image_url = Url::parse("https://example.com/a.png").ok();
        let rows = labels(&info);
        let place = rows.iter().position(|label| label == "Copy image").unwrap();
        assert_eq!(rows[place + 1], "Search image with Google Lens");
        info.image_url = Url::parse("data:image/png,a").ok();
        assert!(!labels(&info).iter().any(|label| label.starts_with("Search")));
    }

    #[test]
    fn saving_and_copying() {
        let url = |text: &str| Some(Url::parse(text).unwrap());
        let labels = |info: &ContextMenuElementInformation| {
            let item = |action| ContextMenuItem::Item {
                label: format!("{action:?}"),
                action,
                enabled: true,
            };
            let mut rows = Vec::new();
            if info.image_url.is_some() {
                rows.push(menu_row(&item(ContextMenuAction::OpenImageInNewView)));
                rows.push(menu_row(&item(ContextMenuAction::CopyImageLink)));
            }
            rows.push(menu_row(&item(ContextMenuAction::Reload)));
            add_saving(&mut rows, info);
            rows.into_iter().map(|row| row.label).collect::<Vec<_>>()
        };
        let image = ContextMenuElementInformation {
            image_url: url("https://a.test/a.png"),
            ..Default::default()
        };
        let expected = [
            "Open image in new tab",
            "Copy image link",
            "Save image as…",
            "Copy image",
            "Reload",
        ];
        assert_eq!(labels(&image), expected);
        let mut video = ContextMenuElementInformation {
            video_url: url("https://a.test/a.mp4"),
            ..Default::default()
        };
        assert_eq!(labels(&video), ["Save video as…", "Copy video link", "", "Reload"]);
        video.video_url = url("blob:https://a.test/1");
        assert_eq!(labels(&video), ["Save video as…", "", "Reload"]);
        video.flags = ContextMenuElementInformationFlags::Stream;
        let expected = ["Save video as… (a stream, not a file)", "", "Reload"];
        assert_eq!(labels(&video), expected);
        let page = ContextMenuElementInformation::default();
        assert_eq!(labels(&page), ["Reload", "Save page as…"]);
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
