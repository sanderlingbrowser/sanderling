//! What an empty tab shows: the name, the sites that are used most, and until there are some of
//! those, what someone new may want to do first. At the bottom, sanderlings run along a beach.
//!
//! It is drawn once and then stays as it is, so an open empty tab costs no work.

use std::rc::Rc;
use std::sync::Arc;

use servo::{DevicePoint, WindowRenderingContext};
use vello_cpu::Pixmap;
use vello_cpu::kurbo::{Affine, BezPath, Circle, Point, Rect};
use winit::window::Theme;

use crate::canvas::{Canvas, Color};
use crate::overlay::Room;
use crate::parts::{Kind, Part};
use crate::strip::{self, Colors, rounded, scaled};
use crate::text::{Fonts, Line};

pub const MOST_SITES: usize = 8;
/// The icon of a site.
pub const ICON: f64 = 32.0;
/// With fewer sites, the page also says what to do first.
const FEW_SITES: usize = 4;

/// The name as outlines, `brand/lettering.svg`, and its size there.
const LETTERING: &str = include_str!("lettering.txt");
const LETTERING_WIDTH: f64 = 730.0;
const LETTERING_HEIGHT: f64 = 160.0;
const NAME_HEIGHT: f64 = 56.0;

const WIDEST: f64 = 760.0;
const MARGIN: f64 = 16.0;
const GAP: f64 = 12.0;
const TILE: (f64, f64) = (128.0, 100.0);
const CARD: (f64, f64) = (232.0, 92.0);
const NOTE: &str = "Early preview: not for banking, passwords or anything private yet.";
const NOTE_HEIGHT: f64 = 28.0;
const BEACH: f64 = 150.0;

const INK: Color = Color::from_rgb8(0x0c, 0x2a, 0x30);
const SEA: Color = Color::from_rgb8(0x1a, 0x64, 0x70);
const SAND: Color = Color::from_rgb8(0xec, 0xc9, 0x8d);
const WET_SAND: Color = Color::from_rgb8(0xdc, 0xb6, 0x7a);
const FOAM: Color = Color::from_rgb8(0xff, 0xfd, 0xf8);
const BELLY: Color = Color::from_rgb8(0xd3, 0xe2, 0xdf);
const RUST: Color = Color::from_rgb8(0xc8, 0x55, 0x2b);
const WING: Color = Color::from_rgb8(0xa4, 0x40, 0x1d);

/// Something to click on.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// The address of a page.
    Site(String),
    Import,
    /// The menu of the ad blocker.
    Shield,
    SideTabs,
}

/// What someone new may want to do: the heading, and two lines below it.
const CARDS: [(Item, &str, [&str; 2]); 3] = [
    (
        Item::Import,
        "Bring your bookmarks",
        ["Import them from Brave or", "Chrome, with your history."],
    ),
    (
        Item::Shield,
        "Ads are already blocked",
        ["The shield at the top right", "allows them where you like."],
    ),
    (
        Item::SideTabs,
        "Tabs at the side",
        [
            "Move your tabs into a list.",
            "Click again to move them back.",
        ],
    ),
];

pub struct Site {
    url: String,
    name: String,
    host: String,
    icon: Option<Arc<Pixmap>>,
}

impl Site {
    pub fn new(url: String, title: &str, host: String) -> Self {
        // The start of a site is better known by its name than by its slogan.
        let is_front = url::Url::parse(&url).is_ok_and(|url| url.path() == "/");
        let name = if is_front || title.is_empty() {
            &host
        } else {
            title
        };
        Self {
            name: name.to_owned(),
            url,
            host,
            icon: None,
        }
    }
}

/// Where everything is, from the top left of the part with the text.
struct Layout {
    height: f64,
    sites: Vec<Rect>,
    cards: Vec<Rect>,
    /// The top of the line at the end.
    note: f64,
}

impl Layout {
    fn new(width: f64, sites: usize) -> Self {
        let mut top = NAME_HEIGHT + 28.0;
        let mut grid = |count: usize, most: usize, (item_width, item_height): (f64, f64)| {
            let room = width - 2.0 * MARGIN + GAP;
            let columns = ((room / (item_width + GAP)) as usize).clamp(1, most.min(count).max(1));
            let row = columns as f64 * (item_width + GAP) - GAP;
            let left = (width - row) / 2.0;
            let places: Vec<_> = (0..count)
                .map(|index| {
                    let x = left + (index % columns) as f64 * (item_width + GAP);
                    let y = top + (index / columns) as f64 * (item_height + GAP);
                    Rect::new(x, y, x + item_width, y + item_height)
                })
                .collect();
            if let Some(last) = places.last() {
                top = last.y1 + 20.0;
            }
            places
        };
        let sites_places = grid(sites, 4, TILE);
        let cards = if sites < FEW_SITES { CARDS.len() } else { 0 };
        let cards = grid(cards, 3, CARD);
        Self {
            height: top + NOTE_HEIGHT,
            sites: sites_places,
            cards,
            note: top,
        }
    }
}

/// What it was drawn for.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    width: f64,
    scale: f64,
    theme: Theme,
}

pub struct StartPage {
    canvas: Canvas,
    beach: Canvas,
    sites: Vec<Site>,
    /// Of the history that the sites are from.
    pub revision: Option<u64>,
    hovered: Option<usize>,
    drawn: Option<Look>,
    beach_drawn: Option<Look>,
    /// Where the part with the text is on the window, in pixels of the screen, and the scale.
    corner: Point,
    layout: Layout,
    scale: f64,
}

impl StartPage {
    pub fn new(window: Rc<WindowRenderingContext>) -> Self {
        Self {
            canvas: Canvas::new(window.clone()),
            beach: Canvas::new(window),
            sites: Vec::new(),
            revision: None,
            hovered: None,
            drawn: None,
            beach_drawn: None,
            corner: Point::ZERO,
            layout: Layout::new(WIDEST, 0),
            scale: 1.0,
        }
    }

    /// Shows these sites. Returns the hosts whose icons are missing.
    pub fn show(&mut self, mut sites: Vec<Site>) -> Vec<String> {
        for site in &mut sites {
            let known = self.sites.iter().find(|known| known.host == site.host);
            site.icon = known.and_then(|known| known.icon.clone());
        }
        self.sites = sites;
        self.hovered = None;
        self.drawn = None;
        let unknown = self.sites.iter().filter(|site| site.icon.is_none());
        unknown.map(|site| site.host.clone()).collect()
    }

    pub fn wants_icon(&self, host: &str) -> bool {
        self.sites.iter().any(|site| site.host == host)
    }

    pub fn set_icon(&mut self, host: &str, icon: Pixmap) {
        if let Some(site) = self.sites.iter_mut().find(|site| site.host == host) {
            site.icon = Some(Arc::new(icon));
            self.drawn = None;
        }
    }

    /// None if the mouse is on something else. Returns whether that changes how it looks.
    pub fn mouse_moved(&mut self, cursor: Option<DevicePoint>) -> bool {
        let point = cursor.map(|cursor| {
            Point::new(
                (f64::from(cursor.x) - self.corner.x) / self.scale,
                (f64::from(cursor.y) - self.corner.y) / self.scale,
            )
        });
        let hovered = point.and_then(|point| {
            let mut places = self.layout.sites.iter().chain(&self.layout.cards);
            places.position(|place| place.contains(point))
        });
        let is_changed = hovered != self.hovered;
        if is_changed {
            self.hovered = hovered;
            self.drawn = None;
        }
        is_changed
    }

    /// The sites come first and then the cards, by their numbers. The line at the end has one that
    /// no other part gets.
    pub fn parts(&self) -> Vec<Part> {
        let part = |id, kind, name: &str, place| {
            Part::new(id, kind, name, place, self.corner, self.scale)
        };
        let mut parts = Vec::new();
        for (index, (site, place)) in self.sites.iter().zip(&self.layout.sites).enumerate() {
            parts.push(part(index, Kind::Button, &site.name, *place).with_value(&site.host));
        }
        for (index, ((_, heading, lines), place)) in CARDS.iter().zip(&self.layout.cards).enumerate() {
            let card = part(self.sites.len() + index, Kind::Button, heading, *place);
            parts.push(card.with_value(&lines.join(" ")));
        }
        let top = self.layout.note;
        let note = Rect::new(MARGIN, top, WIDEST - MARGIN, top + NOTE_HEIGHT);
        parts.push(part(usize::MAX, Kind::Text, NOTE, note));
        parts
    }

    /// What the mouse is on.
    pub fn hovered(&self) -> Option<Item> {
        let index = self.hovered?;
        match self.sites.get(index) {
            Some(site) => Some(Item::Site(site.url.clone())),
            None => CARDS
                .get(index - self.sites.len())
                .map(|(item, _, _)| item.clone()),
        }
    }

    pub fn draw(&mut self, fonts: &mut Fonts, theme: Theme, room: Room) {
        let scale = room.scale;
        let look = Look {
            width: room.width - room.left,
            scale,
            theme,
        };
        if self.drawn != Some(look) {
            self.drawn = Some(look);
            self.scale = scale;
            self.draw_content(fonts, theme, (look.width / scale).min(WIDEST));
        }
        let content = (self.layout.height * scale).round();
        let free = room.height - room.top - content;
        let has_beach = free > (BEACH + 24.0) * scale;
        let above = if has_beach {
            (free - BEACH * scale) * 0.45
        } else {
            (free * 0.4).max(0.0)
        };
        let width = (look.width / scale).min(WIDEST) * scale;
        self.corner = Point::new(
            (room.left + (look.width - width) / 2.0).round(),
            (room.top + above).round(),
        );
        self.canvas.show(self.corner.x as i32, self.corner.y as i32);
        if has_beach {
            if self.beach_drawn != Some(look) {
                self.beach_drawn = Some(look);
                draw_beach(&mut self.beach, look);
            }
            let top = room.height - (BEACH * scale).round();
            self.beach.show(room.left as i32, top as i32);
        }
    }

    fn draw_content(&mut self, fonts: &mut Fonts, theme: Theme, width: f64) {
        let colors = strip::colors(theme);
        let scale = self.scale;
        self.layout = Layout::new(width, self.sites.len());
        let layout = &self.layout;
        let canvas = &mut self.canvas;
        canvas.begin(
            (width * scale) as u32,
            (layout.height * scale).round() as u32,
        );
        let whole = Rect::new(0.0, 0.0, width, layout.height);
        canvas.fill(&scaled(whole, scale), colors.front);

        let size = (NAME_HEIGHT / LETTERING_HEIGHT).min(width / LETTERING_WIDTH);
        let left = (width - LETTERING_WIDTH * size) / 2.0;
        let place = Affine::scale(scale) * Affine::translate((left, 0.0)) * Affine::scale(size);
        let color = if theme == Theme::Light {
            INK
        } else {
            colors.text
        };
        canvas.fill(&(place * outline(LETTERING)), color);

        for (index, (site, place)) in self.sites.iter().zip(&layout.sites).enumerate() {
            if self.hovered == Some(index) {
                canvas.fill(&rounded(*place, 10.0, scale), colors.hover);
            }
            draw_site(canvas, fonts, colors, site, *place, scale);
        }
        for (index, ((_, heading, lines), place)) in CARDS.iter().zip(&layout.cards).enumerate() {
            canvas.fill(&rounded(*place, 10.0, scale), colors.field);
            if self.hovered == Some(self.sites.len() + index) {
                canvas.fill(&rounded(*place, 10.0, scale), colors.hover);
            }
            let left = place.x0 + 16.0;
            let mut write = |text: &str, size: f64, baseline: f64, color| {
                let size = (size * scale) as f32;
                let line = fonts.line(text, size);
                let place = (left * scale, (place.y0 + baseline) * scale);
                canvas.text(&line, size, place, color);
            };
            write(heading, 14.0, 28.0, colors.text);
            write(lines[0], 12.5, 52.0, colors.faint);
            write(lines[1], 12.5, 70.0, colors.faint);
        }

        let size = (12.0 * scale) as f32;
        let note = fitting(fonts, NOTE, size, (width - 2.0 * MARGIN) * scale);
        let left = (width * scale - f64::from(note.width)) / 2.0;
        canvas.text(
            &note,
            size,
            (left, (layout.note + 14.0) * scale),
            colors.faint,
        );
        canvas.finish();
    }
}

fn draw_site(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    colors: &Colors,
    site: &Site,
    place: Rect,
    scale: f64,
) {
    let center = Point::new(place.center().x, place.y0 + 40.0);
    canvas.fill(
        &rounded(Rect::from_center_size(center, (52.0, 52.0)), 14.0, scale),
        colors.field,
    );
    if let Some(icon) = &site.icon {
        let corner = Rect::from_center_size(center, (ICON, ICON));
        canvas.image(icon, (corner.x0 * scale, corner.y0 * scale));
    } else {
        let letter: String = site
            .host
            .chars()
            .take(1)
            .flat_map(char::to_uppercase)
            .collect();
        let size = (22.0 * scale) as f32;
        let line = fonts.line(&letter, size);
        let left = center.x * scale - f64::from(line.width) / 2.0;
        canvas.text(&line, size, (left, (center.y + 8.0) * scale), colors.accent);
    }
    let size = (12.0 * scale) as f32;
    let name = fitting(fonts, &site.name, size, (place.width() - 12.0) * scale);
    let left = place.center().x * scale - f64::from(name.width) / 2.0;
    canvas.text(&name, size, (left, (place.y1 - 12.0) * scale), colors.text);
}

/// A line that is not wider than this, if need be with its end cut off.
fn fitting(fonts: &mut Fonts, text: &str, size: f32, width: f64) -> Line {
    let line = fonts.line(text, size);
    if f64::from(line.width) <= width {
        return line;
    }
    let end = line.position(width as f32, text.len());
    let mut kept: Vec<char> = text[..end].chars().collect();
    loop {
        let start: String = kept.iter().collect();
        let line = fonts.line(&format!("{}…", start.trim_end()), size);
        if f64::from(line.width) <= width || kept.pop().is_none() {
            return line;
        }
    }
}

/// A path that is part of the program.
fn outline(path: &str) -> BezPath {
    BezPath::from_svg(path.trim()).expect("a path that a test has read")
}

/// The sea, its foam and the sand, with a few birds that run from the wave.
fn draw_beach(canvas: &mut Canvas, look: Look) {
    let scale = look.scale;
    let width = look.width / scale;
    let colors = strip::colors(look.theme);
    canvas.begin(look.width as u32, (BEACH * scale).round() as u32);
    let whole = scaled(Rect::new(0.0, 0.0, width, BEACH), scale);
    canvas.fill(&whole, colors.front);
    let waves = [
        (10.0, 7.0, 260.0, 0.0, SEA),
        (44.0, 9.0, 340.0, 70.0, FOAM),
        (51.0, 9.0, 340.0, 70.0, WET_SAND),
        (84.0, 5.0, 620.0, 200.0, SAND),
    ];
    for (top, height, length, start, color) in waves {
        canvas.fill(
            &(Affine::scale(scale) * wave(width, top, height, length, start)),
            color,
        );
    }
    if look.theme == Theme::Dark {
        // A beach in the evening.
        canvas.fill(&whole, colors.front.with_alpha(0.45));
    }
    // From the left: the place, the size, and which way the legs are.
    let birds = [
        (0.10, 0.30, 0),
        (0.17, 0.36, 1),
        (0.25, 0.27, 2),
        (0.86, 0.62, 1),
    ];
    for (left, size, step) in birds {
        let (left, top) = (width * left, BEACH - 14.0 - 170.0 * size);
        // On a narrow window they would run into each other.
        if width > 620.0 || size > 0.5 {
            let place = Affine::scale(scale) * Affine::translate((left, top)) * Affine::scale(size);
            draw_bird(canvas, place, size * scale, step);
        }
    }
    canvas.finish();
}

/// Everything below a wavy line, across the whole width.
fn wave(width: f64, top: f64, height: f64, length: f64, start: f64) -> BezPath {
    let mut path = BezPath::new();
    let mut x = -start;
    path.move_to((x, top));
    let mut is_up = true;
    while x < width {
        let bend = if is_up { top - height } else { top + height };
        path.quad_to((x + length / 4.0, bend), (x + length / 2.0, top));
        x += length / 2.0;
        is_up = !is_up;
    }
    path.line_to((x, BEACH));
    path.line_to((-start, BEACH));
    path.close_path();
    path
}

/// The bird of `brand/bird.svg`, 210 wide and 176 high before `place`.
pub(crate) fn draw_bird(canvas: &mut Canvas, place: Affine, scale: f64, step: usize) {
    const LEGS: [[&str; 2]; 3] = [
        [
            "M97 118L102 144L128 167L141 167",
            "M103 118L81 135L57 141L66 151",
        ],
        ["M84 122L64 140L38 141", "M110 124L130 140L121 166L133 168"],
        [
            "M97 118L80 143L92 167L105 167",
            "M103 118L103 143L87 153L98 160",
        ],
    ];
    const BODY: &str = "M14 90C42 73 72 56 104 52C113 32 131 22 149 24C166 26 175 38 173 53C176 92 154 127 112 128C74 129 38 114 14 90Z";
    const PARTS: [(&str, Color); 4] = [
        (
            "M0 87C28 89 44 92 62 94C96 99 122 87 140 66C156 52 172 47 200 41V140H0Z",
            FOAM,
        ),
        ("M0 90C60 122 140 122 180 62V140H0Z", BELLY),
        (
            "M0 0H200V46C176 52 160 56 146 70C128 92 96 104 62 99C44 97 28 94 0 92Z",
            RUST,
        ),
        (
            "M104 52C100 72 80 90 40 96L62 99C96 104 128 92 146 70C136 60 122 53 104 52Z",
            WING,
        ),
    ];
    const WING_TIP: &str = "M4 88C34 90 62 88 92 78C82 98 54 106 34 99Z";
    const BILL: &str = "M172 41L203 51.5Q188 54 173 52.5Z";

    for leg in LEGS[step] {
        canvas.stroke(&(place * outline(leg)), 6.0 * scale, INK);
    }
    canvas.clip_to(&(place * outline(BODY)));
    for (part, color) in PARTS {
        canvas.fill(&(place * outline(part)), color);
    }
    canvas.unclip();
    canvas.fill(&(place * outline(WING_TIP)), INK);
    canvas.fill(&(place * outline(BILL)), INK);
    canvas.fill(&(place * Circle::new((153.0, 42.0), 5.0)), INK);
    canvas.fill(&(place * Circle::new((154.8, 40.3), 1.6)), Color::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_fits() {
        assert!(!outline(LETTERING).is_empty());
        for width in [300.0, 500.0, WIDEST] {
            for sites in [0, 1, FEW_SITES, MOST_SITES] {
                let layout = Layout::new(width, sites);
                assert_eq!(layout.sites.len(), sites);
                assert_eq!(layout.cards.is_empty(), sites >= FEW_SITES);
                let places: Vec<_> = layout.sites.iter().chain(&layout.cards).collect();
                for (index, place) in places.iter().enumerate() {
                    assert!(place.x0 >= 0.0 && place.x1 <= width, "{width} {place:?}");
                    assert!(place.y1 < layout.note);
                    let others = &places[..index];
                    assert!(others.iter().all(|other| !other.overlaps(**place)));
                }
            }
        }
    }

    #[test]
    fn sites_have_short_names() {
        let site = |url: &str, title| Site::new(url.into(), title, "a.test".into()).name;
        assert_eq!(
            site("https://a.test/", "A: the best site there is"),
            "a.test"
        );
        assert_eq!(site("https://a.test/mail", "Mail"), "Mail");
        assert_eq!(site("https://a.test/mail", ""), "a.test");
    }

    #[test]
    fn long_names_are_cut() {
        let mut fonts = Fonts::new();
        let long = "A name that is much too long for this ".repeat(4);
        let line = fitting(&mut fonts, &long, 12.0, 100.0);
        assert!(line.width <= 100.0 && line.width > 60.0, "{}", line.width);
        assert_eq!(
            fitting(&mut fonts, "Short", 12.0, 100.0).width,
            fonts.line("Short", 12.0).width
        );
    }
}
