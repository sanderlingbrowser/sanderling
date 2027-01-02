//! The window for a name and a password that a server asks for itself (HTTP sign-in), as routers
//! and test sites do. Also the one for the user's API key, which is typed here and never in a page.

use std::rc::Rc;

use servo::{AuthenticationRequest, DevicePoint, WebViewId, WindowRenderingContext};
use url::{Host, Url};
use vello_cpu::kurbo::Rect;
use winit::window::Theme;

use crate::browser::own_key::Checking;
use crate::canvas::Canvas;
use crate::overlay::{Room, centered, wrap};
use crate::parts::{Kind, Part};
use crate::strip::{self, TEXT_SIZE, draw_field, field_position, rounded, scaled};
use crate::text::{Fonts, Line};
use crate::text_field::TextField;

const WIDTH: f64 = 420.0;
const PADDING: f64 = 20.0;
const LINE: f64 = 20.0;
const FIELD: f64 = 32.0;
const ROW: f64 = 40.0;
const LABEL: f64 = 76.0;
const BUTTON: (f64, f64) = (84.0, 30.0);
/// The end of a name says whose it is, so that is what has to show.
const LONGEST_HOST: usize = 44;

/// What a click or a key asks for.
#[derive(Clone, Copy, PartialEq)]
pub enum Wish {
    Nothing,
    SignIn,
    Cancel,
}

/// What the window is for.
enum Purpose {
    Server(AuthenticationRequest),
    /// The API key for a large model.
    /// With the check of the key that was typed, which ends when the window is gone.
    Key(Option<Checking>),
}

impl Purpose {
    fn labels(&self) -> &'static [&'static str] {
        match self {
            Self::Server(_) => &["Name", "Password"],
            Self::Key(_) => &["API key"],
        }
    }

    fn button(&self) -> &'static str {
        match self {
            Self::Server(_) => "Sign in",
            Self::Key(_) => "Add key",
        }
    }
}

pub struct SignIn {
    /// The page that waits for it, or that the window belongs to.
    pub page: WebViewId,
    purpose: Purpose,
    lines: Vec<Line>,
    /// What went wrong with the key, or that it is being checked.
    news: Option<Line>,
    /// The name and the password, or the key.
    fields: Vec<TextField>,
    focused: usize,
    canvas: Canvas,
    /// On the window, in pixels of the screen.
    place: Rect,
    scale: f64,
    is_drawn: bool,
}

impl SignIn {
    /// For asking again in another window.
    pub fn into_request(self) -> Option<AuthenticationRequest> {
        match self.purpose {
            Purpose::Server(request) => Some(request),
            Purpose::Key(_) => None,
        }
    }

    pub fn new(
        page: WebViewId,
        request: AuthenticationRequest,
        window: Rc<WindowRenderingContext>,
        fonts: &mut Fonts,
        room: Room,
    ) -> Self {
        let lines = message(request.url(), request.for_proxy());
        let fields = vec![TextField::default(), TextField::secret()];
        Self::with(page, Purpose::Server(request), &lines, fields, window, fonts, room)
    }

    /// Asks for an API key. `text` says what happens with it, and its first line is the title.
    pub fn for_key(
        page: WebViewId,
        text: &str,
        window: Rc<WindowRenderingContext>,
        fonts: &mut Fonts,
        room: Room,
    ) -> Self {
        let size = (TEXT_SIZE * room.scale) as f32;
        let width = ((WIDTH - 2.0 * PADDING) * room.scale) as f32;
        let lines = wrap(text, |text| fonts.line(text, size).width <= width);
        let fields = vec![TextField::secret()];
        Self::with(page, Purpose::Key(None), &lines, fields, window, fonts, room)
    }

    fn with(
        page: WebViewId,
        purpose: Purpose,
        lines: &[String],
        fields: Vec<TextField>,
        window: Rc<WindowRenderingContext>,
        fonts: &mut Fonts,
        room: Room,
    ) -> Self {
        let size = (TEXT_SIZE * room.scale) as f32;
        let lines: Vec<_> = lines.iter().map(|line| fonts.line(line, size)).collect();
        let mut sign_in = Self {
            page,
            purpose,
            lines,
            news: None,
            fields,
            focused: 0,
            canvas: Canvas::new(window),
            place: Rect::ZERO,
            scale: room.scale,
            is_drawn: false,
        };
        sign_in.center(room);
        sign_in
    }

    /// Puts it in the middle, also when the window has another size.
    pub fn center(&mut self, room: Room) {
        let height = self.buttons_top() + BUTTON.1 + PADDING;
        let (width, height) = ((WIDTH * room.scale).round(), (height * room.scale).round());
        self.place = centered(width, height, room);
        self.scale = room.scale;
        self.is_drawn = false;
    }

    fn fields_top(&self) -> f64 {
        PADDING + self.lines.len() as f64 * LINE + PADDING / 2.0
    }

    fn news_top(&self) -> f64 {
        self.fields_top() + self.fields.len() as f64 * ROW
    }

    fn buttons_top(&self) -> f64 {
        let news = if self.is_for_key() { LINE } else { 0.0 };
        self.fields_top() + self.fields.len() as f64 * ROW + news + PADDING / 2.0
    }

    pub fn is_for_key(&self) -> bool {
        matches!(self.purpose, Purpose::Key(_))
    }

    /// The check of its key. None for a window that is for something else.
    pub fn checking(&mut self) -> Option<&mut Option<Checking>> {
        match &mut self.purpose {
            Purpose::Key(checking) => Some(checking),
            Purpose::Server(_) => None,
        }
    }

    /// What was typed as the key.
    pub fn key(&self) -> &str {
        self.fields[0].text()
    }

    /// Says something about the key that was typed.
    pub fn tell(&mut self, text: &str, fonts: &mut Fonts) {
        self.news = Some(fonts.line(text, (TEXT_SIZE * self.scale) as f32));
        self.is_drawn = false;
    }

    fn field_area(&self, index: usize) -> Rect {
        let top = self.fields_top() + index as f64 * ROW;
        Rect::new(PADDING + LABEL, top, WIDTH - PADDING, top + FIELD)
    }

    fn button_area(&self, index: usize) -> Rect {
        let top = self.buttons_top();
        let right = WIDTH - PADDING - index as f64 * (BUTTON.0 + 8.0);
        Rect::new(right - BUTTON.0, top, right, top + BUTTON.1)
    }

    /// The text box that is typed in. Call this also after changing it, for drawing it again.
    pub fn field(&mut self) -> &mut TextField {
        self.is_drawn = false;
        &mut self.fields[self.focused]
    }

    /// Which of the text boxes is typed in.
    pub fn focused(&self) -> usize {
        self.focused
    }

    /// Goes to one of the text boxes.
    pub fn focus(&mut self, field: usize) {
        self.focused = field.min(self.fields.len() - 1);
        self.field().select_all();
    }

    pub fn area(&self) -> Rect {
        self.place
    }

    /// The text boxes are 0 and 1, the buttons 2 and 3, and the lines above them start at 10.
    pub fn parts(&self) -> Vec<Part> {
        let (corner, scale) = (self.place.origin(), self.scale);
        let mut parts = Vec::new();
        for (index, line) in self.lines.iter().enumerate() {
            let top = PADDING + index as f64 * LINE;
            let place = Rect::new(PADDING, top, WIDTH - PADDING, top + LINE);
            parts.push(Part::new(10 + index, Kind::Text, &line.text, place, corner, scale));
        }
        if let Some(news) = &self.news {
            let top = self.news_top();
            let place = Rect::new(PADDING, top, WIDTH - PADDING, top + LINE);
            let id = 10 + self.lines.len();
            parts.push(Part::new(id, Kind::Text, &news.text, place, corner, scale));
        }
        for (index, name) in self.purpose.labels().iter().enumerate() {
            let (field, place) = (&self.fields[index], self.field_area(index));
            parts.push(Part::field(index, name, field, place, corner, scale));
        }
        for (index, name) in [self.purpose.button(), "Cancel"].into_iter().enumerate() {
            let place = self.button_area(index);
            parts.push(Part::new(index + 2, Kind::Button, name, place, corner, scale));
        }
        parts
    }

    /// Enter goes on to the password first.
    pub fn enter(&mut self) -> Wish {
        if self.focused == 0 && self.fields.get(1).is_some_and(|field| field.text().is_empty()) {
            self.focus(1);
            return Wish::Nothing;
        }
        Wish::SignIn
    }

    /// Whether the mouse is on a text box.
    pub fn is_on_text(&self, point: DevicePoint) -> bool {
        let point = self.inside(point);
        (0..self.fields.len()).any(|index| self.field_area(index).contains(point))
    }

    fn inside(&self, point: DevicePoint) -> (f64, f64) {
        (
            (f64::from(point.x) - self.place.x0) / self.scale,
            (f64::from(point.y) - self.place.y0) / self.scale,
        )
    }

    pub fn click(&mut self, point: DevicePoint, select: bool, fonts: &mut Fonts) -> Wish {
        let point = self.inside(point);
        for index in 0..self.fields.len() {
            let area = self.field_area(index);
            if area.contains(point) {
                let was_focused = self.focused == index;
                self.focused = index;
                let field = &self.fields[index];
                let position = field_position(fonts, field, area, was_focused, self.scale, point.0);
                self.field().move_to(position, select && was_focused);
                return Wish::Nothing;
            }
        }
        match (0..2).find(|index| self.button_area(*index).contains(point)) {
            Some(0) => Wish::SignIn,
            Some(_) => Wish::Cancel,
            None => Wish::Nothing,
        }
    }

    /// Without this, the server's answer to someone who has not signed in shows.
    pub fn sign_in(self) {
        if let (Purpose::Server(request), [name, password]) = (self.purpose, &self.fields[..]) {
            request.authenticate(name.text().to_owned(), password.text().to_owned());
        }
    }

    /// Draws it again in the new colours.
    pub fn theme_changed(&mut self) {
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
        let scale = self.scale;
        let areas: Vec<_> = (0..self.fields.len()).map(|index| self.field_area(index)).collect();
        let news_top = self.news_top();
        let sign_in = self.purpose.button();
        let buttons = [self.button_area(0), self.button_area(1)];
        let canvas = &mut self.canvas;
        let (width, height) = (self.place.width().round(), self.place.height().round());
        canvas.begin(width as u32, height as u32);
        let whole = Rect::new(0.0, 0.0, width, height);
        canvas.fill(&whole, colors.faint);
        canvas.fill(&whole.inset(-scale.round().max(1.0)), colors.front);
        let size = (TEXT_SIZE * scale) as f32;
        canvas.clip(scaled(
            Rect::new(PADDING, 0.0, WIDTH - PADDING, height / scale),
            scale,
        ));
        for (index, line) in self.lines.iter().enumerate() {
            let y = (PADDING + index as f64 * LINE + 14.0) * scale;
            let color = if index == 0 {
                colors.text
            } else {
                colors.faint
            };
            canvas.text(line, size, (PADDING * scale, y), color);
        }
        canvas.unclip();
        if let Some(news) = &self.news {
            let y = (news_top + 14.0) * scale;
            canvas.text(news, size, (PADDING * scale, y), colors.text);
        }
        for (index, label) in self.purpose.labels().iter().enumerate() {
            let area = areas[index];
            let label = fonts.line(label, size);
            let y = (area.center().y + TEXT_SIZE * 0.36) * scale;
            canvas.text(&label, size, (PADDING * scale, y), colors.text);
            let is_focused = self.focused == index;
            draw_field(
                canvas,
                fonts,
                &self.fields[index],
                area,
                is_focused,
                scale,
                colors,
            );
        }
        for (index, area) in buttons.into_iter().enumerate() {
            let (label, back, text) = match index {
                0 => (sign_in, colors.accent, colors.front),
                _ => ("Cancel", colors.field, colors.text),
            };
            canvas.fill(&rounded(area, 6.0, scale), back);
            let line = fonts.line(label, size);
            let x = area.center().x * scale - f64::from(line.width) / 2.0;
            let y = (area.center().y + TEXT_SIZE * 0.36) * scale;
            canvas.text(&line, size, (x, y), text);
        }
        self.canvas.finish();
    }
}

/// Who asks, and whether others can read the answer. The server's own words are left out, because
/// they can say anything.
fn message(url: &Url, for_proxy: bool) -> Vec<String> {
    let host = url.host_str().unwrap_or_default();
    let count = host.chars().count();
    let mut site = if count > LONGEST_HOST {
        let end: String = host.chars().skip(count - LONGEST_HOST).collect();
        format!("…{end}")
    } else {
        host.to_owned()
    };
    if let Some(port) = url.port() {
        site.push_str(&format!(":{port}"));
    }
    let mut lines = vec![if for_proxy {
        // It says who gets the password: anybody can set up a proxy.
        format!("Sign in to the proxy {site}")
    } else {
        format!("Sign in to {site}")
    }];
    let is_local = match url.host() {
        Some(Host::Domain(host)) => host == "localhost" || host.ends_with(".localhost"),
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    if url.scheme() == "http" && !is_local {
        lines.push("Others on the network can read what you send: no encryption.".into());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        let message = |url: &str| message(&Url::parse(url).unwrap(), false);
        assert_eq!(message("https://a.example/x"), ["Sign in to a.example"]);
        let lines = message("http://192.168.0.1:8080/");
        assert_eq!(lines[0], "Sign in to 192.168.0.1:8080");
        assert_eq!(lines.len(), 2);
        assert_eq!(message("http://localhost/").len(), 1);
        let long = format!("https://brave.com.{}.example/", "a".repeat(60));
        let line = message(&long).remove(0);
        assert!(line.starts_with("Sign in to …a") && line.ends_with("a.example"));
    }
}
