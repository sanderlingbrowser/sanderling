//! Says as long as a page uses a camera, a microphone or a screen, and lets the user stop it. It is
//! a part of the strip, which no page can cover. While a page fills the screen there is no strip, and
//! a small sign stays in the corner.

use std::rc::Rc;

use servo::WindowRenderingContext;
use vello_cpu::kurbo::{Point, Rect};
use winit::window::Theme;

use crate::canvas::{Canvas, Color};
use crate::overlay::Room;
use crate::question::{CAMERA, MICROPHONE};
use crate::strip::{TEXT_SIZE, draw_lines, rounded, scaled};
use crate::text::{Fonts, Line};

pub const HEIGHT: f64 = 34.0;
const MARGIN: f64 = 14.0;
/// Hosts can be long. What matters is at their end.
const LONGEST_SITE: usize = 48;

/// A site, and what it uses now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct User {
    pub name: String,
    pub camera: bool,
    pub microphone: bool,
    pub screen: bool,
    /// Whether it is an extension that controls a page.
    pub control: bool,
}

struct Colors {
    back: Color,
    text: Color,
    dot: Color,
    button: Color,
    button_hovered: Color,
    button_text: Color,
}

const LIGHT: Colors = Colors {
    back: Color::from_rgb8(0xfb, 0xdd, 0xda),
    text: Color::from_rgb8(0x4a, 0x12, 0x0d),
    dot: Color::from_rgb8(0xd9, 0x2b, 0x1f),
    button: Color::from_rgb8(0xc8, 0x24, 0x19),
    button_hovered: Color::from_rgb8(0xa8, 0x1a, 0x11),
    button_text: Color::from_rgb8(0xff, 0xff, 0xff),
};
const DARK: Colors = Colors {
    back: Color::from_rgb8(0x4d, 0x1c, 0x1a),
    text: Color::from_rgb8(0xff, 0xe4, 0xe1),
    dot: Color::from_rgb8(0xff, 0x5b, 0x4d),
    button: Color::from_rgb8(0xe2, 0x3d, 0x30),
    button_hovered: Color::from_rgb8(0xf2, 0x5a, 0x4d),
    button_text: Color::from_rgb8(0xff, 0xff, 0xff),
};

fn colors(theme: Theme) -> &'static Colors {
    match theme {
        Theme::Light if !crate::private::is_private() => &LIGHT,
        _ => &DARK,
    }
}

/// Of the dot on a tab.
pub fn dot_color(theme_text: Color) -> Color {
    // On dark tabs the text is light.
    let [red, ..] = theme_text.components;
    if red > 0.5 { DARK.dot } else { LIGHT.dot }
}

pub struct CaptureSign {
    text: Line,
    label: Line,
    /// How wide the button is.
    pub button: f64,
}

impl CaptureSign {
    /// What it says.
    pub fn text(&self) -> &str {
        &self.text.text
    }

    pub fn new(users: &[User], fonts: &mut Fonts, scale: f64) -> Self {
        let size = (TEXT_SIZE * scale) as f32;
        let label = fonts.line(if users.len() > 1 { "Stop all" } else { "Stop" }, size);
        Self {
            text: fonts.line(&sentence(users), size),
            button: (f64::from(label.width) / scale + 28.0).ceil(),
            label,
        }
    }

    /// Where the button is on a bar.
    pub fn stop_area(bar: Rect, button: f64) -> Rect {
        let right = bar.x1 - 8.0;
        // It is there however narrow the window is.
        let left = (right - button).max(bar.x0);
        Rect::new(left, bar.y0 + 4.0, right, bar.y1 - 4.0)
    }

    pub fn draw(&self, canvas: &mut Canvas, theme: Theme, bar: Rect, is_stop_hovered: bool, scale: f64) {
        let colors = colors(theme);
        let size = (TEXT_SIZE * scale) as f32;
        canvas.fill(&scaled(bar, scale), colors.back);
        let middle = bar.center().y;
        let baseline = (middle + TEXT_SIZE * 0.36) * scale;
        let dot = Rect::from_center_size((bar.x0 + MARGIN + 5.0, middle), (10.0, 10.0));
        canvas.fill(&rounded(dot, 5.0, scale), colors.dot);
        let stop = Self::stop_area(bar, self.button);
        let area = Rect::new(dot.x1 + 9.0, bar.y0, (stop.x0 - 12.0).max(dot.x1 + 9.0), bar.y1);
        canvas.clip(scaled(area, scale));
        canvas.text(&self.text, size, (area.x0 * scale, baseline), colors.text);
        canvas.unclip();
        let back = if is_stop_hovered { colors.button_hovered } else { colors.button };
        canvas.fill(&rounded(stop, 6.0, scale), back);
        let left = stop.center().x * scale - f64::from(self.label.width) / 2.0;
        canvas.text(&self.label, size, (left, baseline), colors.button_text);
    }
}

/// The end of a long site, which is where it says whose it is.
pub fn shortened(site: &str) -> String {
    let length = site.chars().count();
    if length <= LONGEST_SITE {
        return site.into();
    }
    let end: String = site.chars().skip(length - LONGEST_SITE).collect();
    format!("…{end}")
}

/// What the sign says.
fn sentence(users: &[User]) -> String {
    let is_idle = |user: &&User| !(user.camera || user.microphone || user.screen);
    if let Some(user) = users.iter().find(|user| user.control) {
        // This matters more than the rest.
        let more = match users.len() - 1 {
            0 if is_idle(&user) => "",
            _ => ", and your devices are in use",
        };
        return format!("{} controls a page in this window{more}", shortened(&user.name));
    }
    let is_any = |uses: fn(&User) -> bool| users.iter().any(uses);
    let (who, is_one) = match users {
        [user] => (shortened(&user.name), true),
        [one, other] => (format!("{} and {}", shortened(&one.name), shortened(&other.name)), false),
        _ => (format!("{} sites", users.len()), false),
    };
    let uses = if is_one { "uses" } else { "use" };
    let sees = if is_one { "sees" } else { "see" };
    let devices = match (is_any(|user| user.camera), is_any(|user| user.microphone)) {
        (true, true) => Some("your camera and microphone"),
        (true, false) => Some("your camera"),
        (false, true) => Some("your microphone"),
        (false, false) => None,
    };
    match (is_any(|user| user.screen), devices) {
        (true, Some(devices)) => format!("{who} {sees} your screen and {uses} {devices}"),
        (true, None) => format!("{who} {sees} your screen"),
        (false, devices) => format!("{who} {uses} {}", devices.unwrap_or("your devices")),
    }
}

/// The sign for a page that fills the screen.
pub struct SmallSign {
    canvas: Canvas,
    /// What was drawn, and the scale.
    drawn: Option<([bool; 3], f64)>,
    width: f64,
}

impl SmallSign {
    pub fn new(window: Rc<WindowRenderingContext>) -> Self {
        Self { canvas: Canvas::new(window), drawn: None, width: 0.0 }
    }

    pub fn draw(&mut self, users: &[User], room: Room) {
        const HEIGHT: f64 = 30.0;
        const ICON: f64 = 24.0;
        let is_any = |uses: fn(&User) -> bool| users.iter().any(uses);
        let used = [is_any(|user| user.camera), is_any(|user| user.microphone), is_any(|user| user.screen)];
        let scale = room.scale;
        if self.drawn != Some((used, scale)) {
            self.drawn = Some((used, scale));
            let count = used.iter().filter(|is_used| **is_used).count();
            let width = 28.0 + count as f64 * ICON + 6.0;
            self.width = (width * scale).round();
            let canvas = &mut self.canvas;
            canvas.begin(self.width as u32, (HEIGHT * scale).round() as u32);
            // Up to the corners, because nothing shines through what is drawn over a page.
            canvas.fill(&scaled(Rect::new(0.0, 0.0, width + 1.0, HEIGHT + 1.0), scale), DARK.back);
            let middle = HEIGHT / 2.0;
            let dot = Rect::from_center_size((16.0, middle), (10.0, 10.0));
            canvas.fill(&rounded(dot, 5.0, scale), DARK.dot);
            let icons = [CAMERA, MICROPHONE, SCREEN];
            let shown = icons.iter().zip(used).filter(|(_, is_used)| *is_used);
            for (index, (icon, _)) in shown.enumerate() {
                let center = Point::new(28.0 + (index as f64 + 0.5) * ICON, middle);
                draw_lines(canvas, center, icon, scale, DARK.text);
            }
            canvas.finish();
        }
        let margin = (14.0 * scale).round();
        let left = (room.width - self.width - margin).max(0.0);
        self.canvas.show(left.round() as i32, margin as i32);
    }
}

const SCREEN: &[&[(f64, f64)]] = &[
    &[(-7.5, -5.5), (7.5, -5.5), (7.5, 3.5), (-7.5, 3.5), (-7.5, -5.5)],
    &[(-3.0, 6.5), (3.0, 6.5)],
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_says_who_uses_what() {
        let user = |name: &str, camera, microphone, screen| User {
            control: false,
            name: name.into(),
            camera,
            microphone,
            screen,
        };
        let one = user("example.com", true, true, false);
        assert_eq!(sentence(&[one.clone()]), "example.com uses your camera and microphone");
        let screen = user("b.test", false, false, true);
        assert_eq!(sentence(&[screen.clone()]), "b.test sees your screen");
        assert_eq!(
            sentence(&[one.clone(), screen.clone()]),
            "example.com and b.test see your screen and use your camera and microphone"
        );
        let third = user("c.test", false, true, false);
        assert!(sentence(&[one, screen, third]).starts_with("3 sites see"));
        let long = format!("bank.com.{}.evil.test", "a".repeat(200));
        let text = sentence(&[user(&long, false, true, false)]);
        assert!(text.starts_with('…') && text.ends_with("aa.evil.test uses your microphone"));
    }

    #[test]
    fn the_button_is_always_there() {
        for width in [40.0, 300.0, 2000.0] {
            let bar = Rect::new(0.0, 80.0, width, 80.0 + HEIGHT);
            let stop = CaptureSign::stop_area(bar, 58.0);
            assert_eq!(bar.intersect(stop), stop);
            assert!(stop.width() > 30.0);
        }
    }
}
