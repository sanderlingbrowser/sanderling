//! A file that is open: how large its pages are, what leads where in it, and pictures of it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::object::String as Text;
use hayro::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, Rect};
use hayro::hayro_syntax::page::Page;
use hayro::hayro_syntax::{DecryptionError, LoadPdfError, Pdf};
use hayro::kurbo::{Affine, Point};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings};
use serde::Serialize;

use crate::form::{self, Field};
use crate::text::{self, Piece, turns_text};

/// The engine measures in 96 parts of an inch, PDF files in 72.
const PIXELS_PER_POINT: f64 = 96.0 / 72.0;

/// The longest side of a picture, and the most pixels in one.
const LONGEST_SIDE: u32 = 16_384;
const MOST_PIXELS: u64 = 64 * 1024 * 1024;

/// What was read for some pages is kept for the next time. After this many it starts anew, or it
/// would grow with every page of a long file.
const PAGES_IN_CACHE: u32 = 30;

pub(crate) const MOST_ENTRIES: usize = 20_000;
const MOST_NAMES: usize = 200_000;
const DEEPEST: usize = 32;
const LONGEST_TITLE: usize = 500;

/// A page is at least and at most this large, in pixels, or nobody could look at it.
const PAGE_SIDES: (f64, f64) = (1.0, 20_000.0);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Problem {
    /// It is locked, and the password that was given (or none) is wrong.
    Password,
    /// It is locked in a way that is not known.
    Locked,
    Broken,
    /// Drawing it would take too long, or it does not exist.
    Page,
}

impl Problem {
    pub fn name(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Locked => "locked",
            Self::Broken => "broken",
            Self::Page => "page",
        }
    }
}

/// How a page is looked at: pixels of the picture for each pixel of the page, and how often it was
/// turned to the right.
#[derive(Clone, Copy, Debug)]
pub struct View {
    pub scale: f64,
    pub turns: u32,
    /// The part of the scaled page that is wanted: left, top, width and height.
    pub area: Option<(u32, u32, u32, u32)>,
}

pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Red, green, blue and alpha. Nothing shines through.
    pub pixels: Vec<u8>,
}

/// A place in the file, with how far down on the page it is.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub(crate) struct Place {
    page: usize,
    top: f64,
}

#[derive(Serialize)]
struct Entry {
    level: usize,
    title: String,
    #[serde(flatten)]
    place: Option<Place>,
}

#[derive(Serialize)]
struct Info {
    title: String,
    /// Width and height of each page.
    pages: Vec<(f64, f64)>,
    outline: Vec<Entry>,
    /// Whether the file is locked in some way, which a filled copy is not.
    lock: bool,
}

#[derive(Serialize)]
struct Link {
    /// Left, top, width and height.
    area: [f64; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(flatten)]
    place: Option<Place>,
}

#[derive(Serialize)]
struct Content {
    pieces: Vec<Piece>,
    links: Vec<Link>,
    /// Always as if the page was not turned.
    fields: Vec<Field>,
}

pub struct Document<'a> {
    pdf: &'a Pdf,
    cache: RefCell<RenderCache<'a>>,
    drawn: Cell<u32>,
    settings: InterpreterSettings,
    page_numbers: HashMap<ObjectIdentifier, usize>,
    /// Places that have a name. None until they are needed.
    names: RefCell<Option<HashMap<Vec<u8>, Place>>>,
    /// Pages that were read to the end in time, so that drawing them is safe to begin.
    checked: RefCell<HashMap<usize, bool>>,
    /// Whether it has a form that nobody has signed.
    can_fill: bool,
    /// Nobody wants an answer any more.
    is_stopped: Arc<AtomicBool>,
}

pub(crate) fn open(bytes: Arc<Vec<u8>>, password: &str) -> Result<Pdf, Problem> {
    let pdf = Pdf::new_with_password(bytes, password).map_err(|error| match error {
        LoadPdfError::Decryption(DecryptionError::PasswordProtected) => Problem::Password,
        LoadPdfError::Decryption(_) => Problem::Locked,
        LoadPdfError::Invalid => Problem::Broken,
    })?;
    if pdf.pages().is_empty() {
        return Err(Problem::Broken);
    }
    Ok(pdf)
}

impl<'a> Document<'a> {
    pub fn new(pdf: &'a Pdf, is_stopped: Arc<AtomicBool>) -> Self {
        let pages = pdf.pages().iter().enumerate();
        Self {
            pdf,
            cache: RefCell::default(),
            drawn: Cell::new(0),
            settings: InterpreterSettings::default(),
            page_numbers: pages
                .filter_map(|(index, page)| Some((page.raw().obj_id()?, index)))
                .collect(),
            names: RefCell::default(),
            checked: RefCell::default(),
            can_fill: form::can_fill(pdf, &is_stopped),
            is_stopped,
        }
    }

    fn page(&self, index: usize) -> Option<&'a Page<'a>> {
        self.pdf.pages().get(index)
    }

    /// From what the file says to pixels of the page.
    fn placing(page: &Page<'_>, turns: u32) -> Affine {
        let (width, height) = page.render_dimensions();
        let (width, height) = (f64::from(width), f64::from(height));
        let turned = match turns % 4 {
            0 => Affine::IDENTITY,
            1 => Affine::new([0.0, 1.0, -1.0, 0.0, height, 0.0]),
            2 => Affine::new([-1.0, 0.0, 0.0, -1.0, width, height]),
            _ => Affine::new([0.0, -1.0, 1.0, 0.0, 0.0, width]),
        };
        let own = Affine::new(page.initial_transform(true).as_coeffs());
        Affine::scale(PIXELS_PER_POINT) * turned * own
    }

    fn size(page: &Page<'_>, turns: u32) -> (f64, f64) {
        let (width, height) = page.render_dimensions();
        let side = |length: f32| {
            let length = f64::from(length) * PIXELS_PER_POINT;
            // Also for what is not a number.
            if length >= PAGE_SIDES.0 {
                length.min(PAGE_SIDES.1)
            } else {
                PAGE_SIDES.0
            }
        };
        let (width, height) = (side(width), side(height));
        if turns % 2 == 0 {
            (width, height)
        } else {
            (height, width)
        }
    }

    /// Everything that the viewer needs to know at the start, as JSON.
    pub fn info(&self) -> String {
        let title = self.pdf.metadata().title.as_deref().map(readable);
        let info = Info {
            title: title.unwrap_or_default(),
            pages: (self.pdf.pages().iter())
                .map(|page| Self::size(page, 0))
                .collect(),
            outline: self.outline(),
            lock: self
                .pdf
                .data()
                .as_ref()
                .windows(8)
                .any(|part| part == b"/Encrypt"),
        };
        serde_json::to_string(&info).unwrap_or_default()
    }

    /// The text of a page and where it leads, as JSON.
    pub fn content(&self, index: usize, turns: u32) -> Result<String, Problem> {
        let page = self.page(index).ok_or(Problem::Page)?;
        let placing = Self::placing(page, turns);
        let pieces = self.read(index, page, placing)?;
        let links = self.links(page, placing);
        let fields = if self.can_fill {
            form::fields(self.pdf, page, Self::placing(page, 0))
        } else {
            Vec::new()
        };
        let content = Content {
            pieces,
            links,
            fields,
        };
        serde_json::to_string(&content).map_err(|_| Problem::Page)
    }

    fn read(
        &self,
        index: usize,
        page: &'a Page<'a>,
        placing: Affine,
    ) -> Result<Vec<Piece>, Problem> {
        // A page that took too long once would take as long again.
        if self.checked.borrow().get(&index) == Some(&false) {
            return Err(Problem::Page);
        }
        let (width, height) = Self::size(page, 0);
        let longest = width.max(height);
        let pieces = text::read(page, &self.settings, placing, longest, &self.is_stopped);
        self.checked.borrow_mut().insert(index, pieces.is_ok());
        pieces
    }

    pub fn draw(&self, index: usize, view: View) -> Result<Picture, Problem> {
        let page = self.page(index).ok_or(Problem::Page)?;
        if !(view.scale.is_finite() && view.scale > 0.0) {
            return Err(Problem::Page);
        }
        let placing = Self::placing(page, view.turns);
        let is_checked = self.checked.borrow().get(&index) == Some(&true);
        if !is_checked {
            self.read(index, page, placing)?;
        }
        let (whole_width, whole_height) = Self::size(page, view.turns);
        let side = |length: f64| (length * view.scale).round().max(1.0) as u32;
        let (left, top, width, height) = match view.area {
            Some(area) => area,
            None => (0, 0, side(whole_width), side(whole_height)),
        };
        if width == 0
            || height == 0
            || width.max(height) > LONGEST_SIDE
            || u64::from(width) * u64::from(height) > MOST_PIXELS
        {
            return Err(Problem::Page);
        }

        if self.drawn.replace(self.drawn.get() + 1) >= PAGES_IN_CACHE {
            self.forget();
        }
        // Both are at most LONGEST_SIDE.
        let mut context = RenderContext::new(width as u16, height as u16);
        let shift = Affine::translate((-f64::from(left), -f64::from(top)));
        // Without fitting letters to the pixels: the program for that (skrifa's `autohint`) never comes
        // to an end with some damaged fonts.
        let settings = RenderSettings {
            hinting: false,
            ..Default::default()
        };
        hayro::render_into(
            page,
            &self.cache.borrow(),
            &self.settings,
            &settings,
            &mut context,
            shift * Affine::scale(view.scale) * placing,
        );
        context.flush();
        let mut pixmap = Pixmap::new(context.width(), context.height());
        let settings = RasterizerSettings {
            target_init: TargetInit::Clear(WHITE),
            ..Default::default()
        };
        context.render_with(&mut pixmap, &mut Resources::default(), settings);
        Ok(Picture {
            width,
            height,
            pixels: pixmap.data_as_u8_slice().to_vec(),
        })
    }

    /// Lets go of what was kept for the next time.
    pub fn forget(&self) {
        self.cache.replace(RenderCache::new());
        self.drawn.set(0);
    }

    fn catalog(&self) -> Option<Dict<'a>> {
        let xref = self.pdf.xref();
        xref.get::<Dict<'_>>(xref.root_id())
    }

    /// Where `target` is, which is a name or a list with a page.
    fn place(&self, target: Object<'a>) -> Option<Place> {
        match target {
            Object::Array(array) => self.place_in(&array),
            // As in `<< /D [...] >>`.
            Object::Dict(dict) => self.place_in(&dict.get::<Array<'_>>("D")?),
            Object::Name(name) => self.named(&name),
            Object::String(name) => self.named(name.as_bytes()),
            _ => None,
        }
    }

    fn named(&self, name: &[u8]) -> Option<Place> {
        let mut names = self.names.borrow_mut();
        names.get_or_insert_with(|| self.names()).get(name).copied()
    }

    fn names(&self) -> HashMap<Vec<u8>, Place> {
        let mut names = HashMap::new();
        let Some(catalog) = self.catalog() else {
            return names;
        };
        let place = |target: Object<'a>| match target {
            Object::Array(array) => self.place_in(&array),
            Object::Dict(dict) => self.place_in(&dict.get::<Array<'_>>("D")?),
            _ => None,
        };
        // In old files.
        if let Some(old) = catalog.get::<Dict<'_>>("Dests") {
            for key in old.keys().take(MOST_NAMES) {
                if let Some(place) = old.get::<Object<'_>>(&*key).and_then(place) {
                    names.insert(key.to_vec(), place);
                }
            }
        }
        let root = catalog.get::<Dict<'_>>("Names");
        let root = root.and_then(|names| names.get::<Dict<'_>>("Dests"));
        let mut left: Vec<_> = root.map(|root| (root, 0)).into_iter().collect();
        let mut seen = 0;
        while let Some((node, depth)) = left.pop() {
            seen += 1;
            if seen > MOST_NAMES || names.len() > MOST_NAMES {
                break;
            }
            if let Some(list) = node.get::<Array<'_>>("Names") {
                let mut list = list.iter::<Object<'_>>();
                while let (Some(name), Some(target)) = (list.next(), list.next()) {
                    if let (Object::String(name), Some(place)) = (name, place(target)) {
                        names.insert(name.as_bytes().to_vec(), place);
                    }
                    if names.len() > MOST_NAMES {
                        break;
                    }
                }
            }
            if depth < DEEPEST
                && let Some(kids) = node.get::<Array<'_>>("Kids")
            {
                left.extend(kids.filter_iter::<Dict<'_>>().map(|kid| (kid, depth + 1)));
            }
        }
        names
    }

    /// Such as `[12 0 R /XYZ 72 700 0]`.
    fn place_in(&self, array: &Array<'a>) -> Option<Place> {
        let index = match array.raw_iter().next()? {
            MaybeRef::Ref(page) => *self.page_numbers.get(&page.into())?,
            MaybeRef::NotRef(Object::Number(number)) => usize::try_from(number.as_i64()).ok()?,
            MaybeRef::NotRef(_) => return None,
        };
        let page = self.page(index)?;
        let mut rest = array.iter::<Object<'_>>().skip(1);
        let kind = rest.next().and_then(Object::into_name);
        let numbers: Vec<Option<f64>> = (rest.take(4))
            .map(|value| Some(f64::from(value.into_f32()?)))
            .collect();
        let number = |index: usize| numbers.get(index).copied().flatten();
        let point = match kind.as_deref() {
            Some(b"XYZ") => number(1).map(|y| Point::new(number(0).unwrap_or(0.0), y)),
            Some(b"FitH" | b"FitBH") => number(0).map(|y| Point::new(0.0, y)),
            Some(b"FitR") => number(3).map(|y| Point::new(number(0).unwrap_or(0.0), y)),
            _ => None,
        };
        let (_, height) = Self::size(page, 0);
        let top = point.map_or(0.0, |point| (Self::placing(page, 0) * point).y);
        let top = if top.is_finite() {
            top.clamp(0.0, height)
        } else {
            0.0
        };
        Some(Place { page: index, top })
    }

    /// Where a link or an entry of the outline leads in the file.
    fn target(&self, from: &Dict<'a>) -> Option<Place> {
        if let Some(target) = from.get::<Object<'_>>("Dest") {
            return self.place(target);
        }
        let action = from.get::<Dict<'_>>("A")?;
        (action.get::<Name<'_>>("S")?.as_str() == "GoTo")
            .then(|| self.place(action.get::<Object<'_>>("D")?))?
    }

    fn links(&self, page: &Page<'a>, placing: Affine) -> Vec<Link> {
        let Some(notes) = page.raw().get::<Array<'_>>("Annots") else {
            return Vec::new();
        };
        let link = |note: Dict<'a>| {
            if note.get::<Name<'_>>("Subtype")?.as_str() != "Link" {
                return None;
            }
            let area = note.get::<Rect>("Rect")?;
            let (one, other) = (
                placing * Point::new(area.x0, area.y0),
                placing * Point::new(area.x1, area.y1),
            );
            let area = [
                one.x.min(other.x),
                one.y.min(other.y),
                (one.x - other.x).abs(),
                (one.y - other.y).abs(),
            ];
            if !area.iter().all(|number| number.is_finite()) {
                return None;
            }
            let action = note.get::<Dict<'_>>("A");
            let url = action.and_then(|action| {
                let is_url = action.get::<Name<'_>>("S")?.as_str() == "URI";
                let url = is_url.then(|| action.get::<Text<'_>>("URI"))??;
                web_address(url.as_bytes())
            });
            let place = if url.is_none() {
                self.target(&note)
            } else {
                None
            };
            (url.is_some() || place.is_some()).then_some(Link { area, url, place })
        };
        notes
            .filter_iter::<Dict<'_>>()
            .filter_map(link)
            .take(MOST_ENTRIES)
            .collect()
    }

    fn outline(&self) -> Vec<Entry> {
        let mut entries = Vec::new();
        let root = self
            .catalog()
            .and_then(|catalog| catalog.get::<Dict<'_>>("Outlines"));
        let first = root.and_then(|root| root.get::<Dict<'_>>("First"));
        let mut left: Vec<_> = first.map(|first| (first, 0)).into_iter().collect();
        // A file can lead in circles.
        let mut seen = HashSet::new();
        while let Some((entry, level)) = left.pop() {
            if entries.len() >= MOST_ENTRIES || entry.obj_id().is_some_and(|id| !seen.insert(id)) {
                continue;
            }
            if let Some(next) = entry.get::<Dict<'_>>("Next") {
                left.push((next, level));
            }
            if level < DEEPEST
                && let Some(first) = entry.get::<Dict<'_>>("First")
            {
                left.push((first, level + 1));
            }
            let title = entry.get::<Text<'_>>("Title");
            entries.push(Entry {
                level,
                title: title
                    .map(|title| readable(title.as_bytes()))
                    .unwrap_or_default(),
                place: self.target(&entry),
            });
        }
        entries
    }
}

/// Only addresses that a page could have a link to. Never those that run something, or that are on
/// this computer.
fn web_address(bytes: &[u8]) -> Option<String> {
    let address = readable(bytes);
    let address = address.trim();
    let lower = address.to_ascii_lowercase();
    if ["http://", "https://", "mailto:"]
        .iter()
        .any(|start| lower.starts_with(start))
    {
        Some(address.to_owned())
    } else if lower.starts_with("www.") {
        Some(format!("https://{address}"))
    } else {
        None
    }
}

/// Text outside of pages, which has one of three encodings.
fn readable(bytes: &[u8]) -> String {
    let text = decode(bytes).replace(['\r', '\n', '\t'], " ");
    let text = text
        .chars()
        .filter(|&letter| !letter.is_control() && !turns_text(letter));
    text.take(LONGEST_TITLE.max(bytes.len().min(8192)))
        .collect()
}

pub(crate) fn decode(bytes: &[u8]) -> String {
    /// What is from 0x80 on, as far as it differs from Latin-1.
    const SPECIAL: &str = "•†‡…—–ƒ⁄‹›−‰„“”‘’‚™ﬁﬂŁŒŠŸŽıłœšž";
    match bytes {
        [0xfe, 0xff, rest @ ..] => wide(rest, u16::from_be_bytes),
        [0xff, 0xfe, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => (bytes.iter())
            .map(|&byte| match byte {
                0x80..=0x9e => SPECIAL.chars().nth(usize::from(byte - 0x80)).unwrap_or(' '),
                0xa0 => '€',
                _ => char::from(byte),
            })
            .collect(),
    }
}

fn wide(bytes: &[u8], read: fn([u8; 2]) -> u16) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units = pairs.iter().map(|pair| read(*pair));
    char::decode_utf16(units)
        .map(|letter| letter.unwrap_or('\u{fffd}'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_addresses() {
        let address = |text: &str| web_address(text.as_bytes());
        assert_eq!(
            address(" https://a.example/b ").as_deref(),
            Some("https://a.example/b")
        );
        assert_eq!(
            address("www.a.example").as_deref(),
            Some("https://www.a.example")
        );
        for bad in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,a",
            "java\nscript:a",
            "",
            "a",
        ] {
            assert_eq!(address(bad), None, "{bad}");
        }
    }

    #[test]
    fn titles() {
        assert_eq!(readable(b"\xfe\xff\0H\0i\x20\xac"), "Hi€");
        assert_eq!(readable(b"caf\xe9 \x84 \x92"), "café — ™");
        assert_eq!(readable("\u{feff}é".as_bytes()), "é");
        assert_eq!(
            readable("\u{feff}bird\u{202e}fdp.exe".as_bytes()),
            "birdfdp.exe"
        );
    }
}
