//! What the browser itself asks or says about a page, such as whether it may open another app or use
//! the camera. It is drawn on an [`Overlay`](crate::overlay::Overlay).

use std::time::{Duration, Instant};

use servo::WebViewId;
use url::Url;
use vello_cpu::kurbo::{Affine, Point, Rect};

use crate::browser::own_key::Grant;
use crate::appearance;
use crate::canvas::Canvas;
use crate::menu::CHECK;
use crate::overlay::{
    BUTTON, DIALOG_PADDING, DIALOG_WIDTH, LINE, LONGEST_MESSAGE, MOST_LINES, Outcome, Room,
    draw_button, wrap,
};
use crate::parts::{self, Part};
use crate::permissions::Kind;
use crate::start_page;
use crate::strip::{Colors, TEXT_SIZE, draw_lines, rounded, scaled};
use crate::text::{Fonts, Line};

/// Of the first line if there is something to choose from under it.
const TITLE_SIZE: f64 = 16.0;
const ROW: f64 = 32.0;
/// A question about the work has the page to itself, with the bird above it.
const FOCUS_TITLE: f64 = 26.0;
const FOCUS_WIDTH: f64 = 560.0;
/// The bird, as a part of its full size, and the room for it with the gap under it.
const BIRD: f64 = 0.5;
const BIRD_ROOM: f64 = 176.0 * BIRD + 30.0;
/// It runs in and stops.
const BIRD_RUNS: Duration = Duration::from_millis(1100);
const BIRD_STEP: Duration = Duration::from_millis(70);
const GROUP_GAP: f64 = 6.0;
/// The most devices of a kind that show. The chosen one is the first of them.
const MOST_NAMES: usize = 6;
const LONGEST_NAME: usize = 80;
/// The numbers of the lines and of the devices, for the keyboard. Buttons start at 0.
const FIRST_LINE: usize = 10;
pub const FIRST_ROW: usize = 100;

pub struct Question {
    pub title: String,
    pub text: String,
    /// The devices that a page wants, by kind. Empty for other questions.
    pub groups: Vec<Group>,
    /// The first is what most want. Escape is the last.
    pub choices: Vec<(&'static str, Choice)>,
}

/// Devices of one kind, one of which the page gets. The first is chosen before the user says
/// something else.
pub struct Group {
    pub is_camera: bool,
    pub names: Vec<String>,
}

#[derive(Clone)]
pub enum Choice {
    Close,
    /// Leaves a link for another app alone.
    KeepHere,
    OpenApp(Url),
    Consent(Consent),
    /// The same about something else that a site can have.
    Permit(Kind, Consent),
    /// What the user's API key may be used for.
    Grant(Grant),
    /// About a page that does not seem to fit what the user works on.
    Focus(FocusAnswer),
    /// Whether to leave a page with something that is not saved. The number says what it was for.
    Leave(u64, bool),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FocusAnswer {
    /// Away from this page.
    Back,
    Break,
    /// The page belongs to the work.
    Fits,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Consent {
    /// Until the page goes.
    Now,
    Always,
    Never,
    /// Not on this site, without another question.
    Block,
    /// The user does not want to decide.
    Later,
}

/// A question on the screen. Lengths are in pixels of a screen without scaling.
pub struct Asked {
    title: Line,
    lines: Vec<Line>,
    groups: Vec<Group>,
    chosen: Vec<usize>,
    choices: Vec<(&'static str, Choice)>,
    /// The places of names, with their group and their number in it.
    rows: Vec<(Rect, usize, usize)>,
    buttons: Vec<Rect>,
    hovered: Option<usize>,
    text_top: f64,
    title_size: f64,
    /// Where the title starts.
    title_top: f64,
    width: f64,
    is_about_focus: bool,
    /// Since when the bird has been running.
    runs_since: Option<Instant>,
}

impl Asked {
    /// Also returns how wide and high it is.
    pub fn new(question: Question, fonts: &mut Fonts, room: Room) -> (Self, (f64, f64)) {
        let Question { title, text, mut groups, choices } = question;
        let scale = room.scale;
        let size = (TEXT_SIZE * scale) as f32;
        let is_about_focus = choices.iter().any(|(_, choice)| matches!(choice, Choice::Focus(_)));
        let (title_size, title_top, narrowest) = match is_about_focus {
            true => (FOCUS_TITLE, DIALOG_PADDING + BIRD_ROOM, FOCUS_WIDTH),
            false => (title_size(&groups), DIALOG_PADDING, DIALOG_WIDTH),
        };
        let title = fonts.line(&title, (title_size * scale) as f32);
        let mut buttons_width = -8.0;
        let widths: Vec<f64> = (choices.iter())
            .map(|(label, _)| {
                let text = f64::from(fonts.line(label, size).width) / scale;
                let width = (text + 28.0).max(BUTTON.0).ceil();
                buttons_width += width + 8.0;
                width
            })
            .collect();
        let width = (buttons_width + 2.0 * DIALOG_PADDING).max(narrowest);
        let width = width.min((room.width - room.left) / scale);
        let text: String = text.chars().take(LONGEST_MESSAGE).collect();
        let text_width = ((width - 2.0 * DIALOG_PADDING) * scale) as f32;
        let lines: Vec<_> = wrap(&text, |text| fonts.line(text, size).width <= text_width)
            .iter()
            .take(MOST_LINES)
            .map(|text| fonts.line(text, size))
            .collect();
        let gap = match is_about_focus {
            true => 28.0,
            false if groups.is_empty() => 0.0,
            false => 6.0,
        };
        let text_top = title_top + LINE + gap;
        let mut top = text_top + lines.len() as f64 * LINE + DIALOG_PADDING / 2.0;
        let mut rows = Vec::new();
        for (group, devices) in groups.iter_mut().enumerate() {
            devices.names.truncate(MOST_NAMES);
            for name in 0..devices.names.len() {
                let row = Rect::new(DIALOG_PADDING, top, width - DIALOG_PADDING, top + ROW - 2.0);
                rows.push((row, group, name));
                top += ROW;
            }
            // Two lists have to be told apart, and two lines do not.
            if devices.names.len() > 1 {
                top += GROUP_GAP;
            }
        }
        if !groups.is_empty() {
            top += DIALOG_PADDING / 2.0;
        }
        if is_about_focus {
            top += DIALOG_PADDING;
        }
        let mut right = match is_about_focus {
            true => (width + buttons_width) / 2.0,
            false => width - DIALOG_PADDING,
        };
        let buttons = (widths.iter())
            .map(|width| {
                let place = Rect::new(right - width, top, right, top + BUTTON.1);
                right -= width + 8.0;
                place
            })
            .collect();
        let height = top + BUTTON.1 + DIALOG_PADDING;
        let asked = Self {
            title,
            lines,
            chosen: vec![0; groups.len()],
            groups,
            choices,
            rows,
            buttons,
            hovered: None,
            text_top,
            title_size,
            title_top,
            width,
            is_about_focus,
            runs_since: None,
        };
        (asked, (width, height))
    }

    pub fn is_about_app(&self) -> bool {
        self.choices.iter().any(|(_, choice)| matches!(choice, Choice::OpenApp(_) | Choice::KeepHere))
    }

    pub fn is_about_focus(&self) -> bool {
        self.is_about_focus
    }

    /// Whether the picture changes by itself.
    pub fn is_moving(&self) -> bool {
        self.is_about_focus && self.runs_since.is_none_or(|since| since.elapsed() < BIRD_RUNS)
    }

    /// Where a line starts, without scaling.
    fn left_of(&self, line: &Line, scale: f64) -> f64 {
        match self.is_about_focus {
            true => (self.width - f64::from(line.width) / scale) / 2.0,
            false => DIALOG_PADDING,
        }
    }

    fn draw_bird(&mut self, canvas: &mut Canvas, scale: f64) {
        let since = *self.runs_since.get_or_insert_with(Instant::now);
        let ran = match appearance::reduces_motion() {
            true => BIRD_RUNS,
            false => since.elapsed().min(BIRD_RUNS),
        };
        // It gets slower towards the end.
        let left = 1.0 - ran.as_secs_f64() / BIRD_RUNS.as_secs_f64();
        let stop = (self.width - 210.0 * BIRD) / 2.0;
        let x = stop - (stop + 210.0 * BIRD) * left * left;
        let step = match ran < BIRD_RUNS {
            true => (ran.as_millis() / BIRD_STEP.as_millis()) as usize % 3,
            false => 1,
        };
        let place = Affine::scale(scale) * Affine::translate((x, DIALOG_PADDING)) * Affine::scale(BIRD);
        start_page::draw_bird(canvas, place, BIRD * scale, step);
    }

    pub fn is_consent(&self) -> bool {
        let is_grant = |choice: &Choice| matches!(choice, Choice::Grant(_));
        self.asks_for_devices()
            || self.permission().is_some()
            || opens_app(&self.choices)
            || self.choices.iter().any(|(_, choice)| is_grant(choice))
    }

    /// The button that Enter goes to first if this is a consent. What another program does with a
    /// link cannot be taken back, so there it is the one that says no.
    pub fn first_button(&self) -> usize {
        match opens_app(&self.choices) {
            true => self.choices.len() - 1,
            false => 0,
        }
    }

    pub fn asks_for_devices(&self) -> bool {
        self.choices.iter().any(|(_, choice)| matches!(choice, Choice::Consent(_)))
    }

    /// The number of a question about leaving a page.
    pub fn leaving(&self) -> Option<u64> {
        self.choices.iter().find_map(|(_, choice)| match choice {
            Choice::Leave(number, _) => Some(*number),
            _ => None,
        })
    }

    /// What else it asks for.
    pub fn permission(&self) -> Option<Kind> {
        self.choices.iter().find_map(|(_, choice)| match choice {
            Choice::Permit(kind, _) => Some(*kind),
            _ => None,
        })
    }

    /// Whether there is something to choose between in the group of a row.
    fn is_choice(&self, row: usize) -> bool {
        self.groups[self.rows[row].1].names.len() > 1
    }

    fn row_at(&self, point: (f64, f64)) -> Option<usize> {
        let mut rows = self.rows.iter();
        let row = rows.position(|(place, ..)| place.contains(point))?;
        self.is_choice(row).then_some(row)
    }

    /// Returns whether it looks different now.
    pub fn mouse_moved(&mut self, point: (f64, f64)) -> bool {
        let hovered = self.row_at(point);
        std::mem::replace(&mut self.hovered, hovered) != hovered
    }

    /// Returns whether there is a device at that point.
    pub fn choose_at(&mut self, point: (f64, f64)) -> bool {
        let row = self.row_at(point);
        if let Some(row) = row {
            self.choose(row);
        }
        row.is_some()
    }

    fn choose(&mut self, row: usize) {
        let (_, group, name) = self.rows[row];
        self.chosen[group] = name;
    }

    pub fn button_at(&self, point: (f64, f64)) -> Option<usize> {
        self.buttons.iter().position(|button| button.contains(point))
    }

    /// What is in it, for the keyboard and screen readers: the buttons by their numbers, and the
    /// devices from [`FIRST_ROW`] on.
    pub fn parts(&self, corner: Point, scale: f64) -> Vec<Part> {
        let part = |id, kind, name: &str, place| Part::new(id, kind, name, place, corner, scale);
        let mut parts = Vec::new();
        for (index, line) in std::iter::once(&self.title).chain(&self.lines).enumerate() {
            let top = match index {
                0 => self.title_top,
                index => self.text_top + (index - 1) as f64 * LINE,
            };
            let width = f64::from(line.width) / scale;
            let left = self.left_of(line, scale);
            let place = Rect::new(left, top, left + width, top + LINE);
            parts.push(part(FIRST_LINE + index, parts::Kind::Text, &line.text, place));
        }
        for (index, (place, group, name)) in self.rows.iter().enumerate() {
            let kind = match self.is_choice(index) {
                true => parts::Kind::Radio(self.chosen[*group] == *name),
                false => parts::Kind::Text,
            };
            parts.push(part(FIRST_ROW + index, kind, &self.groups[*group].names[*name], *place));
        }
        for (index, place) in self.buttons.iter().enumerate() {
            parts.push(part(index, parts::Kind::Button, self.choices[index].0, *place));
        }
        parts
    }

    pub fn answer(self, page: Option<WebViewId>, button: usize) -> Outcome {
        match (self.choices.into_iter().nth(button), page) {
            (Some((_, Choice::OpenApp(url))), _) => Outcome::OpenApp(url),
            (Some((_, Choice::Grant(grant))), _) => Outcome::Grant(grant),
            (Some((_, Choice::Consent(consent))), Some(page)) => {
                Outcome::Consent(page, consent, self.chosen)
            }
            (Some((_, Choice::Permit(kind, consent))), Some(page)) => {
                Outcome::Permit(page, kind, consent)
            }
            (Some((_, Choice::Focus(answer))), Some(page)) => Outcome::Focus(page, answer),
            (Some((_, Choice::Leave(number, leaves))), _) => Outcome::Leave(number, leaves),
            _ => Outcome::Closed,
        }
    }

    pub fn dismiss(self, page: Option<WebViewId>) -> Outcome {
        if self.is_about_focus() {
            return self.answer(page, 0);
        }
        let last = self.choices.len().saturating_sub(1);
        self.answer(page, last)
    }

    pub fn draw(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, colors: &Colors, scale: f64) {
        let size = (TEXT_SIZE * scale) as f32;
        if self.is_about_focus {
            self.draw_bird(canvas, scale);
        }
        let title_size = (self.title_size * scale) as f32;
        let left = self.left_of(&self.title, scale) * scale;
        canvas.text(&self.title, title_size, (left, (self.title_top + 14.0) * scale), colors.text);
        for (index, line) in self.lines.iter().enumerate() {
            let y = (self.text_top + index as f64 * LINE + 14.0) * scale;
            canvas.text(line, size, (self.left_of(line, scale) * scale, y), colors.text);
        }
        for (index, (place, group, name)) in self.rows.iter().enumerate() {
            let is_choice = self.is_choice(index);
            let is_chosen = self.chosen[*group] == *name;
            if is_choice && is_chosen {
                canvas.fill(&rounded(*place, 6.0, scale), colors.selection);
            } else if self.hovered == Some(index) {
                canvas.fill(&rounded(*place, 6.0, scale), colors.hover);
            }
            let icon = if self.groups[*group].is_camera { CAMERA } else { MICROPHONE };
            let middle = place.center().y;
            // Those that are not chosen are quieter.
            let color = if is_chosen { colors.text } else { colors.faint };
            let icon_x = if is_choice { place.x0 + 18.0 } else { place.x0 + 8.0 };
            draw_lines(canvas, Point::new(icon_x, middle), icon, scale, color);
            let text_left = icon_x + 18.0;
            let text_right = place.x1 - if is_choice { 32.0 } else { 0.0 };
            let name: String = self.groups[*group].names[*name].chars().take(LONGEST_NAME).collect();
            let line = fonts.line(&name, size);
            canvas.clip(scaled(Rect::new(text_left, place.y0, text_right, place.y1), scale));
            let baseline = (middle + TEXT_SIZE * 0.36) * scale;
            canvas.text(&line, size, (text_left * scale, baseline), color);
            canvas.unclip();
            if is_choice && is_chosen {
                draw_lines(canvas, Point::new(place.x1 - 18.0, middle), CHECK, scale, colors.text);
            }
        }
        for (index, place) in self.buttons.iter().enumerate() {
            let label = self.choices[index].0;
            draw_button(canvas, fonts, colors, label, *place, index == 0, scale);
        }
    }
}

fn title_size(groups: &[Group]) -> f64 {
    if groups.is_empty() { TEXT_SIZE } else { TITLE_SIZE }
}

pub const CAMERA: &[&[(f64, f64)]] = &[
    &[(-7.5, -4.5), (2.5, -4.5), (2.5, 4.5), (-7.5, 4.5), (-7.5, -4.5)],
    &[(2.5, -1.0), (7.5, -4.0), (7.5, 4.0), (2.5, 1.0)],
];
pub const MICROPHONE: &[&[(f64, f64)]] = &[
    &[
        (-2.5, -4.5),
        (-1.8, -6.3),
        (0.0, -7.0),
        (1.8, -6.3),
        (2.5, -4.5),
        (2.5, -1.0),
        (1.8, 0.8),
        (0.0, 1.5),
        (-1.8, 0.8),
        (-2.5, -1.0),
        (-2.5, -4.5),
    ],
    &[
        (-5.0, -1.0),
        (-4.5, 1.2),
        (-2.8, 3.3),
        (0.0, 4.0),
        (2.8, 3.3),
        (4.5, 1.2),
        (5.0, -1.0),
    ],
    &[(0.0, 4.0), (0.0, 7.0)],
];

fn opens_app(choices: &[(&str, Choice)]) -> bool {
    choices.iter().any(|(_, choice)| matches!(choice, Choice::OpenApp(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(width: f64) -> Room {
        Room { width, height: 800.0, left: 0.0, top: 80.0, scale: 1.0 }
    }

    fn ask(cameras: usize, microphones: usize) -> (Asked, (f64, f64)) {
        let names = |count: usize| (0..count).map(|at| format!("Device {at}")).collect();
        let question = Question {
            title: "Use your camera and microphone?".into(),
            text: "meet.example wants to see and hear you.".into(),
            groups: vec![
                Group { is_camera: true, names: names(cameras) },
                Group { is_camera: false, names: names(microphones) },
            ],
            choices: vec![
                ("Allow", Choice::Consent(Consent::Now)),
                ("Always allow", Choice::Consent(Consent::Always)),
                ("Don't allow", Choice::Consent(Consent::Never)),
            ],
        };
        Asked::new(question, &mut Fonts::new(), room(1280.0))
    }

    #[test]
    fn enter_alone_opens_no_app() {
        let url = Url::parse("some-app://sign-in").unwrap();
        let question = Question {
            title: "Open Some App?".into(),
            text: "example.com wants to open a link in Some App.".into(),
            groups: Vec::new(),
            choices: vec![("Open", Choice::OpenApp(url)), ("Cancel", Choice::KeepHere)],
        };
        let (asked, _) = Asked::new(question, &mut Fonts::new(), room(1280.0));
        assert!(asked.is_consent());
        let first = asked.first_button();
        assert!(matches!(asked.answer(None, first), Outcome::Closed));
        assert_eq!(ask(1, 1).0.first_button(), 0);
    }

    #[test]
    fn choosing_with_the_mouse() {
        let (mut asked, (width, height)) = ask(1, 3);
        let whole = Rect::new(0.0, 0.0, width, height);
        let places: Vec<Rect> = (asked.rows.iter().map(|(place, ..)| *place))
            .chain(asked.buttons.iter().copied())
            .collect();
        for (at, place) in places.iter().enumerate() {
            assert_eq!(whole.intersect(*place), *place);
            assert!(places[..at].iter().all(|other| other.intersect(*place).area() == 0.0));
        }
        // There is only one camera.
        let center = |place: Rect| (place.center().x, place.center().y);
        assert!(!asked.choose_at(center(asked.rows[0].0)));
        assert!(asked.choose_at(center(asked.rows[3].0)));
        assert_eq!(asked.chosen, [0, 2]);
        assert_eq!(asked.button_at(center(asked.buttons[1])), Some(1));
        assert_eq!(asked.button_at((1.0, 1.0)), None);
        assert_eq!(ask(20, 0).0.rows.len(), MOST_NAMES);
    }

    #[test]
    fn choosing_with_the_keyboard() {
        let (mut asked, _) = ask(1, 2);
        let parts = asked.parts(Point::new(5.0, 7.0), 2.0);
        let stops: Vec<_> = parts.iter().filter(|part| part.is_stop()).collect();
        // There is only one camera, so there is nothing to choose there.
        let ids: Vec<_> = stops.iter().map(|part| part.id).collect();
        assert_eq!(ids, [FIRST_ROW + 1, FIRST_ROW + 2, 0, 1, 2]);
        assert_eq!(stops[0].kind, parts::Kind::Radio(true));
        let point = |part: &Part| ((part.point.x - 5.0) / 2.0, (part.point.y - 7.0) / 2.0);
        assert!(asked.choose_at(point(stops[1])));
        assert_eq!(asked.chosen, [0, 1]);
        assert_eq!(asked.button_at(point(stops[4])), Some(2));
        assert_eq!(stops[4].name, "Don't allow");
    }
}
