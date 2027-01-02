//! Fields of a form: what they are, and a copy of the file in which they are filled in.
//!
//! Nothing of a form is ever run. Many files calculate or check their fields with scripts, which are
//! not looked at.
//!
//! The copy is written anew, with everything that can be reached from the start of the file. So it
//! does not matter how the file was written, or whether it was locked.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, Rect, Stream,
};
use hayro::hayro_syntax::page::Page;
use hayro::kurbo::{Affine, Point};
use serde::{Deserialize, Serialize};

use crate::document::{MOST_ENTRIES, Problem, decode};

const DEEPEST: usize = 32;
const MOST_CHOICES: usize = 5_000;
const LONGEST_VALUE: usize = 100_000;
const LONGEST_NAME: usize = 1_000;
/// Of what the viewer is told about the fields of a page, and of the copy of the file.
const MOST_TOLD: usize = 16 << 20;
const MOST_BYTES: usize = 512 << 20;
/// What takes longer was made to take long.
const READ_TIME: Duration = Duration::from_secs(2);
const FILL_TIME: Duration = Duration::from_secs(60);

/// Of a field, counted from 0.
const READ_ONLY: u32 = 1 << 0;
const MULTILINE: u32 = 1 << 12;
const PASSWORD: u32 = 1 << 13;
const RADIO: u32 = 1 << 15;
const BUTTON: u32 = 1 << 16;
const COMBO: u32 = 1 << 17;
const FILE: u32 = 1 << 20;
const MULTIPLE: u32 = 1 << 21;
const COMB: u32 = 1 << 24;
/// Of a note: not there, hidden, or not to be seen on a screen.
const UNSEEN: u32 = 1 << 1 | 1 << 5;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Text,
    Check,
    Radio,
    Choice,
}

/// What is in a field: a text, the name of the state of a box ("Off" for none), or what is chosen.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum Value {
    One(String),
    Many(Vec<String>),
}

impl Value {
    fn texts(&self) -> &[String] {
        match self {
            Self::One(text) => std::slice::from_ref(text),
            Self::Many(texts) => texts,
        }
    }
}

/// One place of a field on a page. A field can have several, such as the buttons of a choice.
#[derive(Debug, Serialize)]
pub(crate) struct Field {
    /// The same for all places of a field.
    key: String,
    kind: Kind,
    /// Left, top, width and height.
    area: [f64; 4],
    /// For people who cannot see it.
    label: String,
    value: Value,
    /// The state of a box when it is ticked.
    #[serde(skip_serializing_if = "Option::is_none")]
    on: Option<String>,
    /// What is written to the file, and what is shown for it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    choices: Vec<(String, String)>,
    lines: bool,
    /// Several can be chosen.
    many: bool,
    /// A list that shows all the time.
    list: bool,
    /// At most this many letters. 0 if there is no limit.
    most: usize,
    /// Each letter has a box of its own.
    comb: bool,
    /// Of the letters, in pixels. 0 if they are to fit.
    size: f64,
    /// 0 to the left, 1 in the middle, 2 to the right.
    side: u32,
}

/// A place of a field in the file.
struct Widget<'a> {
    note: Dict<'a>,
    id: ObjectIdentifier,
    /// Has the value.
    field: ObjectIdentifier,
    key: String,
    kind: Kind,
    flags: u32,
}

/// What a field does not say itself, one above it can.
fn above<'a>(from: &Dict<'a>) -> impl Iterator<Item = Dict<'a>> + use<'a> {
    std::iter::successors(Some(from.clone()), |dict| dict.get::<Dict<'_>>("Parent")).take(DEEPEST)
}

fn inherited<'a>(from: &Dict<'a>, key: &str) -> Option<Object<'a>> {
    above(from).find_map(|dict| dict.get::<Object<'_>>(key))
}

fn number(object: Option<Object<'_>>) -> Option<f64> {
    object?
        .into_number()
        .map(|number| number.as_f64())
        .filter(|number| number.is_finite())
}

fn text(object: Object<'_>, longest: usize) -> Option<String> {
    let text = object.into_string()?;
    let bytes = text.as_bytes();
    // A letter has at most four. Many fields can share one endless text.
    let text = decode(&bytes[..bytes.len().min(longest * 4)]);
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    Some(
        text.chars()
            .filter(|letter| !letter.is_control() || *letter == '\n')
            .take(longest)
            .collect(),
    )
}

fn name(object: Object<'_>) -> Option<String> {
    text(object, LONGEST_NAME)
}

fn value(object: Object<'_>) -> Option<String> {
    text(object, LONGEST_VALUE)
}

fn lossy(name: &Name<'_>) -> String {
    String::from_utf8_lossy(name.as_ref()).into_owned()
}

fn acro_form<'a>(pdf: &'a Pdf) -> Option<Dict<'a>> {
    pdf.xref()
        .get::<Dict<'_>>(pdf.xref().root_id())?
        .get::<Dict<'_>>("AcroForm")
}

/// Whether someone has signed the file. Filling in a field would make that worthless. Also for a file
/// with so many fields that it takes too long to find out.
fn is_signed(form: &Dict<'_>, is_stopped: &AtomicBool) -> bool {
    let started = Instant::now();
    let mut left: Vec<_> = form.get::<Array<'_>>("Fields").into_iter().collect();
    let mut seen = HashSet::new();
    while let Some(fields) = left.pop() {
        for field in fields.iter::<Object<'_>>() {
            if started.elapsed() > READ_TIME || is_stopped.load(Ordering::Relaxed) {
                return true;
            }
            let Some(field) = field.into_dict() else {
                continue;
            };
            if field.obj_id().is_some_and(|id| !seen.insert(id)) {
                continue;
            }
            if seen.len() > MOST_ENTRIES {
                return true;
            }
            let is_signature = (field.get::<Name<'_>>("FT")).is_some_and(|kind| &*kind == b"Sig");
            if is_signature && field.contains_key("V") {
                return true;
            }
            if let Some(kids) = field.get::<Array<'_>>("Kids")
                && field.obj_id().is_some()
            {
                left.push(kids);
            }
        }
    }
    false
}

/// Whether the fields of this file can be filled in.
pub(crate) fn can_fill(pdf: &Pdf, is_stopped: &AtomicBool) -> bool {
    acro_form(pdf).is_some_and(|form| !is_signed(&form, is_stopped))
}

fn widgets<'a>(page: &Page<'a>) -> impl Iterator<Item = Widget<'a>> + use<'a> {
    let notes = page.raw().get::<Array<'_>>("Annots");
    let notes: Vec<Dict<'_>> = notes.map_or_else(Vec::new, |notes| {
        notes.filter_iter().take(MOST_ENTRIES).collect()
    });
    notes.into_iter().filter_map(|note| {
        if &*note.get::<Name<'_>>("Subtype")? != b"Widget"
            || note.get::<u32>("F").unwrap_or(0) & UNSEEN != 0
        {
            return None;
        }
        let id = note.obj_id()?;
        let named = above(&note).find(|dict| dict.contains_key("T"))?;
        let field = named.obj_id()?;
        let mut names: Vec<_> = above(&named)
            .filter_map(|dict| name(dict.get::<Object<'_>>("T")?))
            .collect();
        names.reverse();
        let flags = number(inherited(&note, "Ff")).unwrap_or(0.0) as u32;
        let kind = match &*inherited(&note, "FT")?.into_name()? {
            b"Tx" if flags & (PASSWORD | FILE) == 0 => Kind::Text,
            b"Btn" if flags & BUTTON != 0 => return None,
            b"Btn" if flags & RADIO != 0 => Kind::Radio,
            b"Btn" => Kind::Check,
            b"Ch" => Kind::Choice,
            _ => return None,
        };
        let key = names.join(".").chars().take(LONGEST_NAME).collect();
        (flags & READ_ONLY == 0).then_some(Widget {
            note,
            id,
            field,
            key,
            kind,
            flags,
        })
    })
}

impl<'a> Widget<'a> {
    /// The names of the states that are not "Off". Mostly one.
    fn states(&self) -> Vec<Name<'a>> {
        let looks = self.note.get::<Dict<'_>>("AP");
        let looks = looks.filter(|looks| looks.get::<Stream<'_>>("N").is_none());
        let looks = looks.and_then(|looks| looks.get::<Dict<'_>>("N"));
        let names = looks
            .iter()
            .flat_map(|looks| looks.keys())
            .filter(|name| &**name != b"Off");
        names.take(MOST_CHOICES).collect()
    }

    fn value(&self) -> Value {
        let one = match (self.kind, inherited(&self.note, "V")) {
            (Kind::Check | Kind::Radio, Some(Object::Name(name))) => lossy(&name),
            (Kind::Check | Kind::Radio, _) => {
                let state = self.note.get::<Name<'_>>("AS");
                state.map_or_else(|| "Off".to_owned(), |state| lossy(&state))
            }
            (Kind::Choice, Some(Object::Array(values))) => {
                let values = values.iter::<Object<'_>>().take(MOST_CHOICES);
                return Value::Many(values.filter_map(name).collect());
            }
            (_, Some(given)) => value(given).unwrap_or_default(),
            (_, None) => String::new(),
        };
        Value::One(one)
    }

    fn choices(&self, until: Instant) -> Vec<(String, String)> {
        let Some(Object::Array(choices)) = inherited(&self.note, "Opt") else {
            return Vec::new();
        };
        let choice = |choice: Object<'_>| match choice {
            Object::Array(pair) => {
                let mut pair = pair.iter::<Object<'_>>().take(2).filter_map(name);
                let first = pair.next()?;
                let second = pair.next().unwrap_or_else(|| first.clone());
                Some((first, second))
            }
            one => name(one).map(|one| (one.clone(), one)),
        };
        choices
            .iter::<Object<'_>>()
            .take(MOST_CHOICES)
            .take_while(|_| Instant::now() < until)
            .filter_map(choice)
            .collect()
    }

    fn look(&self, form: &Dict<'a>) -> Look {
        let look = inherited(&self.note, "DA").or_else(|| form.get::<Object<'_>>("DA"));
        let look = look
            .and_then(|look| look.into_string())
            .map(|look| Look::read(look.as_bytes()));
        look.unwrap_or_else(|| Look::read(b""))
    }

    fn most(&self) -> usize {
        number(inherited(&self.note, "MaxLen")).map_or(0, |most| most.clamp(0.0, 1e6) as usize)
    }

    fn side(&self, form: &Dict<'a>) -> u32 {
        let side = inherited(&self.note, "Q").or_else(|| form.get::<Object<'_>>("Q"));
        number(side).map_or(0, |side| side.clamp(0.0, 2.0) as u32)
    }

    fn is_comb(&self) -> bool {
        let flags = self.flags & (MULTILINE | COMB);
        self.kind == Kind::Text && flags == COMB && (1..=1000).contains(&self.most())
    }
}

/// The fields of a page that can be filled in.
pub(crate) fn fields(pdf: &Pdf, page: &Page<'_>, placing: Affine) -> Vec<Field> {
    let Some(form) = acro_form(pdf) else {
        return Vec::new();
    };
    let started = Instant::now();
    let field = |widget: Widget<'_>| {
        let area = widget.note.get::<Rect>("Rect")?;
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
        if !area.iter().all(|side| side.is_finite()) || area[2] < 1.0 || area[3] < 1.0 {
            return None;
        }
        let states = widget.states();
        let is_box = matches!(widget.kind, Kind::Check | Kind::Radio);
        if is_box && states.is_empty() {
            return None;
        }
        let label = inherited(&widget.note, "TU")
            .and_then(name)
            .unwrap_or_default();
        Some(Field {
            kind: widget.kind,
            area,
            label: if label.is_empty() {
                widget.key.clone()
            } else {
                label
            },
            value: widget.value(),
            on: is_box.then(|| lossy(&states[0])),
            choices: if widget.kind == Kind::Choice {
                widget.choices(started + READ_TIME)
            } else {
                Vec::new()
            },
            lines: widget.kind == Kind::Text && widget.flags & MULTILINE != 0,
            many: widget.kind == Kind::Choice && widget.flags & MULTIPLE != 0,
            list: widget.kind == Kind::Choice && widget.flags & COMBO == 0,
            most: widget.most(),
            comb: widget.is_comb(),
            size: widget.look(&form).size * placing.determinant().abs().sqrt(),
            side: widget.side(&form),
            key: widget.key,
        })
    };
    let mut told = 0;
    let has_room = |field: &Field| {
        let choices = field
            .choices
            .iter()
            .map(|(value, shown)| value.len() + shown.len() + 8);
        let values = field.value.texts().iter().map(|text| text.len() + 8);
        told += 200 + field.key.len() + field.label.len() + choices.chain(values).sum::<usize>();
        told < MOST_TOLD
    };
    let widgets = widgets(page).take_while(|_| started.elapsed() < READ_TIME);
    widgets.filter_map(field).take_while(has_room).collect()
}

/// How the text of a field looks.
struct Look {
    /// 0 for as large as fits.
    size: f64,
    /// As it is written in the file.
    color: String,
}

impl Look {
    fn read(look: &[u8]) -> Self {
        let mut numbers: Vec<f64> = Vec::new();
        let (mut size, mut color) = (0.0, "0 g".to_owned());
        for word in look
            .split(|byte| byte.is_ascii_whitespace())
            .filter(|word| !word.is_empty())
        {
            let word = String::from_utf8_lossy(word);
            if let Ok(number) = word.parse::<f64>() {
                numbers.push(if number.is_finite() { number } else { 0.0 });
                continue;
            }
            match (&*word, numbers.len()) {
                ("Tf", 1..) => size = numbers[numbers.len() - 1].abs().min(500.0),
                ("g", 1) | ("rg", 3) | ("k", 4) => {
                    numbers
                        .iter_mut()
                        .for_each(|part| *part = part.clamp(0.0, 1.0));
                    color = operation(&numbers, &word);
                }
                _ => {}
            }
            numbers.clear();
        }
        Self { size, color }
    }
}

fn operation(numbers: &[f64], name: &str) -> String {
    let mut words: Vec<_> = numbers
        .iter()
        .map(|number| format!("{number:.4}"))
        .collect();
    words.push(name.to_owned());
    words.join(" ")
}

/// A colour of the frame or the ground of a field.
fn color(from: Option<Array<'_>>, names: [&str; 3]) -> Option<String> {
    let parts: Vec<_> = from?
        .iter::<Object<'_>>()
        .take(5)
        .map(|part| number(Some(part)).unwrap_or(0.0).clamp(0.0, 1.0))
        .collect();
    let name = match parts.len() {
        1 => names[0],
        3 => names[1],
        4 => names[2],
        _ => return None,
    };
    Some(operation(&parts, name))
}

/// How wide the letters of Helvetica are, in thousandths, from the space on, as Windows counts them.
#[rustfmt::skip]
const WIDTHS: [u16; 224] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584, 350,
    556, 350, 222, 556, 333, 1000, 556, 556, 333, 1000, 667, 333, 1000, 350, 611, 350,
    350, 222, 222, 333, 333, 350, 556, 1000, 333, 1000, 500, 333, 944, 350, 500, 667,
    278, 333, 556, 556, 556, 556, 260, 556, 333, 737, 370, 556, 584, 333, 737, 333,
    400, 584, 333, 333, 333, 556, 537, 278, 333, 333, 365, 556, 834, 834, 834, 611,
    667, 667, 667, 667, 667, 667, 1000, 722, 667, 667, 667, 667, 278, 278, 278, 278,
    722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667, 611,
    556, 556, 556, 556, 556, 556, 889, 500, 556, 556, 556, 556, 278, 278, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 584, 611, 556, 556, 556, 556, 500, 556, 500,
];

/// The letters from 0x80 to 0x9f.
const SPECIAL: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";

/// For the font that is in every program for PDF files. None if it lacks a letter.
fn encode(text: &str) -> Option<Vec<u8>> {
    text.chars()
        .map(|letter| match letter {
            ' '..='~' | '\u{a0}'..='ÿ' => Some(letter as u8),
            '\u{80}'..='\u{9f}' => None,
            _ => SPECIAL
                .chars()
                .position(|special| special == letter)
                .map(|index| index as u8 + 0x80),
        })
        .collect()
}

fn width(letters: &[u8]) -> f64 {
    let width = |letter: &u8| f64::from(WIDTHS[usize::from(letter.saturating_sub(32))]) / 1000.0;
    letters.iter().map(width).sum()
}

/// Breaks the text so that no line is wider than this.
fn wrap(text: &[Vec<u8>], most: f64) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    for paragraph in text {
        let mut line: Vec<u8> = Vec::new();
        let mut line_width = 0.0;
        for word in paragraph.split_inclusive(|&letter| letter == b' ') {
            let word_width = width(word);
            if !line.is_empty() && line_width + width(word.trim_ascii_end()) > most {
                lines.push(std::mem::take(&mut line));
                line_width = 0.0;
            }
            if word_width <= most {
                line.extend(word);
                line_width += word_width;
                continue;
            }
            for letter in word {
                let letter_width = width(&[*letter]);
                if !line.is_empty() && line_width + letter_width > most {
                    lines.push(std::mem::take(&mut line));
                    line_width = 0.0;
                }
                line.push(*letter);
                line_width += letter_width;
            }
        }
        lines.push(line);
    }
    lines
}

/// Draws a field with this text in it, as a stream of a PDF file. `font` is the number of an object.
fn draw(widget: &Widget<'_>, form: &Dict<'_>, lines: &[Vec<u8>], font: u32) -> Option<Vec<u8>> {
    let area = widget.note.get::<Rect>("Rect")?;
    let (mut w, mut h) = ((area.x1 - area.x0).abs(), (area.y1 - area.y0).abs());
    if !(w.is_finite() && h.is_finite()) || w.max(h) > 20_000.0 {
        return None;
    }
    let extra = widget.note.get::<Dict<'_>>("MK");
    let turned = number(
        extra
            .as_ref()
            .and_then(|extra| extra.get::<Object<'_>>("R")),
    )
    .unwrap_or(0.0);
    let matrix = match (turned as i64).rem_euclid(360) {
        90 => format!("0 1 -1 0 {w:.3} 0"),
        180 => format!("-1 0 0 -1 {w:.3} {h:.3}"),
        270 => format!("0 -1 1 0 0 {h:.3}"),
        _ => "1 0 0 1 0 0".to_owned(),
    };
    if matrix.starts_with('0') {
        (w, h) = (h, w);
    }

    let part = |name: &str| {
        extra
            .as_ref()
            .and_then(|extra| extra.get::<Array<'_>>(name))
    };
    let mut frame = 0.0;
    let mut drawing = String::new();
    if let Some(color) = color(part("BG"), ["g", "rg", "k"]) {
        drawing += &format!("q {color} 0 0 {w:.3} {h:.3} re f Q\n");
    }
    if let Some(color) = color(part("BC"), ["G", "RG", "K"]) {
        let style = widget
            .note
            .get::<Dict<'_>>("BS")
            .and_then(|style| style.get::<Object<'_>>("W"));
        frame = number(style).unwrap_or(1.0).clamp(0.0, 20.0);
        if frame > 0.0 {
            let (half, inner_w, inner_h) = (frame / 2.0, w - frame, h - frame);
            drawing += &format!(
                "q {color} {frame:.3} w {half:.3} {half:.3} {inner_w:.3} {inner_h:.3} re S Q\n"
            );
        }
    }

    const ROW: f64 = 1.15;
    let look = widget.look(form);
    let edge = frame.max(1.0) + 1.0;
    let (inner_w, inner_h) = ((w - 2.0 * edge).max(1.0), (h - 2.0 * edge).max(1.0));
    let is_long = widget.kind == Kind::Text && widget.flags & MULTILINE != 0;
    let is_list = widget.kind == Kind::Choice && widget.flags & COMBO == 0;
    let widest = lines.iter().map(|line| width(line)).fold(0.001, f64::max);
    let size = match look.size {
        size if size > 0.0 => size,
        _ if is_long => (4..=12)
            .rev()
            .map(f64::from)
            .find(|size| wrap(lines, inner_w / size).len() as f64 * size * ROW <= inner_h)
            .unwrap_or(4.0),
        _ if widget.is_comb() || is_list => (h * 0.7).clamp(4.0, 12.0),
        _ => (h * 0.7).min(inner_w / widest).clamp(4.0, 12.0),
    };
    let wrapped = if is_long {
        wrap(lines, inner_w / size)
    } else {
        lines.to_vec()
    };

    let color = look.color;
    drawing += &format!(
        "/Tx BMC q 1 1 {:.3} {:.3} re W n BT {color} /Helv {size:.3} Tf\n",
        (w - 2.0).max(0.0),
        (h - 2.0).max(0.0)
    );
    // Of the letters over and under the line that they stand on.
    const OVER: f64 = 0.718;
    const UNDER: f64 = 0.207;
    let top = if is_long || is_list {
        h - edge - OVER * size
    } else {
        (h - (OVER + UNDER) * size) / 2.0 + UNDER * size
    };
    let mut put = |x: f64, y: f64, letters: &[u8]| {
        let letters: String = letters
            .iter()
            .map(|letter| format!("{letter:02x}"))
            .collect();
        drawing += &format!("1 0 0 1 {x:.3} {y:.3} Tm <{letters}> Tj\n");
    };
    if widget.is_comb() {
        let cell = w / widget.most() as f64;
        for (index, letter) in lines.first()?.iter().enumerate().take(widget.most()) {
            let x = cell * (index as f64 + 0.5) - width(&[*letter]) * size / 2.0;
            put(x, top, &[*letter]);
        }
    } else {
        for (index, line) in wrapped.iter().enumerate() {
            let y = top - index as f64 * size * ROW;
            if y < -size {
                break;
            }
            let free = inner_w - width(line.trim_ascii_end()) * size;
            let x = edge + (free * f64::from(widget.side(form)) / 2.0).max(0.0);
            put(x, y, line);
        }
    }
    drawing += "ET Q EMC";
    let mut stream = format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 {w:.3} {h:.3}] /Matrix [{matrix}] \
         /Resources << /Font << /Helv {font} 0 R >> >> /Length {} >>\nstream\n",
        drawing.len()
    )
    .into_bytes();
    stream.extend(drawing.bytes());
    stream.extend(b"\nendstream");
    Some(stream)
}

/// A text as it is written in a file, outside of pages.
fn written(text: &str) -> Vec<u8> {
    let mut written = b"<".to_vec();
    let mut put = |byte: u8| written.extend(format!("{byte:02x}").bytes());
    if text.is_ascii() {
        text.bytes().for_each(&mut put);
    } else {
        [0xfe, 0xff].into_iter().for_each(&mut put);
        text.encode_utf16()
            .flat_map(u16::to_be_bytes)
            .for_each(&mut put);
    }
    written.push(b'>');
    written
}

fn write_name(name: &[u8], to: &mut Vec<u8>) {
    to.push(b'/');
    for &byte in name {
        if byte.is_ascii_alphanumeric() || b"_-.+*:".contains(&byte) {
            to.push(byte);
        } else {
            to.extend(format!("#{byte:02x}").bytes());
        }
    }
}

type Changes = BTreeMap<&'static str, Option<Vec<u8>>>;

/// Writes objects of a file into a new one.
struct Writer<'a> {
    pdf: &'a Pdf,
    /// Their numbers in the new file.
    numbers: HashMap<ObjectIdentifier, u32>,
    waiting: VecDeque<ObjectIdentifier>,
    /// Where each object of the new file begins.
    places: Vec<usize>,
    /// Entries that are different in the new file. None for those that are left out.
    changes: HashMap<ObjectIdentifier, Changes>,
    file: Vec<u8>,
    started: Instant,
    is_stopped: &'a AtomicBool,
}

impl<'a> Writer<'a> {
    fn number(&mut self, id: ObjectIdentifier) -> u32 {
        if let Some(number) = self.numbers.get(&id) {
            return *number;
        }
        let number = self.reserve();
        self.numbers.insert(id, number);
        self.waiting.push_back(id);
        number
    }

    fn check(&self) -> Result<(), Problem> {
        let is_enough = self.file.len() > MOST_BYTES
            || self.started.elapsed() > FILL_TIME
            || self.is_stopped.load(Ordering::Relaxed);
        if is_enough {
            Err(Problem::Page)
        } else {
            Ok(())
        }
    }

    fn change(&mut self, id: ObjectIdentifier, key: &'static str, to: Option<Vec<u8>>) {
        self.changes.entry(id).or_default().insert(key, to);
    }

    fn reserve(&mut self) -> u32 {
        self.places.push(0);
        self.places.len() as u32
    }

    /// An object that is not in the old file.
    fn add(&mut self, number: u32, object: &[u8]) {
        self.places[number as usize - 1] = self.file.len();
        self.file.extend(format!("{number} 0 obj\n").bytes());
        self.file.extend(object);
        self.file.extend(b"\nendobj\n");
    }

    fn write_dict(&mut self, dict: &Dict<'a>, changes: Changes, depth: usize, to: &mut Vec<u8>) {
        to.extend(b"<<");
        for (key, value) in dict.entries() {
            let is_changed = changes
                .keys()
                .any(|changed| changed.as_bytes() == key.as_ref());
            if !is_changed {
                write_name(key.as_ref(), to);
                to.push(b' ');
                self.write(value, depth, to);
            }
        }
        for (key, value) in changes {
            if let Some(value) = value {
                write_name(key.as_bytes(), to);
                to.push(b' ');
                to.extend(value);
            }
        }
        to.extend(b">>");
    }

    fn write(&mut self, object: MaybeRef<Object<'a>>, depth: usize, to: &mut Vec<u8>) {
        let object = match object {
            MaybeRef::Ref(target) => {
                let number = self.number(target.into());
                to.extend(format!("{number} 0 R").bytes());
                return;
            }
            MaybeRef::NotRef(object) => object,
        };
        match object {
            Object::Boolean(is_true) => to.extend(is_true.to_string().bytes()),
            Object::Number(number) => {
                let number = number.as_f64();
                let number = if number.is_finite() { number } else { 0.0 };
                to.extend(number.to_string().bytes());
            }
            Object::String(text) => {
                to.push(b'<');
                text.as_bytes()
                    .iter()
                    .for_each(|byte| to.extend(format!("{byte:02x}").bytes()));
                to.push(b'>');
            }
            Object::Name(name) => write_name(name.as_ref(), to),
            Object::Dict(dict) if depth < DEEPEST => {
                self.write_dict(&dict, BTreeMap::new(), depth + 1, to)
            }
            Object::Array(array) if depth < DEEPEST => {
                to.push(b'[');
                for item in array.raw_iter() {
                    self.write(item, depth + 1, to);
                    to.push(b' ');
                }
                to.push(b']');
            }
            _ => to.extend(b"null"),
        }
    }

    /// Writes all that is waiting, and what that leads to.
    fn write_all(&mut self) -> Result<(), Problem> {
        while let Some(id) = self.waiting.pop_front() {
            let number = self.numbers[&id];
            let changes = self.changes.remove(&id).unwrap_or_default();
            let mut object = Vec::new();
            match self.pdf.xref().get::<Object<'_>>(id) {
                Some(Object::Stream(stream)) => {
                    let data = stream.raw_data();
                    let mut changes = changes;
                    changes.insert("Length", Some(data.len().to_string().into_bytes()));
                    self.write_dict(stream.dict(), changes, 0, &mut object);
                    object.extend(b"\nstream\n");
                    object.extend(&*data);
                    object.extend(b"\nendstream");
                }
                Some(Object::Dict(dict)) => self.write_dict(&dict, changes, 0, &mut object),
                Some(other) => self.write(MaybeRef::NotRef(other), 0, &mut object),
                None => object.extend(b"null"),
            }
            self.add(number, &object);
            self.check()?;
        }
        Ok(())
    }
}

/// A copy of the file with these values in its fields, and the keys of those with letters that the
/// font of the copy does not have. These fields look empty in some other programs until someone
/// clicks on them.
pub(crate) fn fill(
    pdf: &Pdf,
    values: &str,
    is_stopped: &AtomicBool,
) -> Result<(Vec<u8>, Vec<String>), Problem> {
    let values: HashMap<String, Value> =
        serde_json::from_str(values).map_err(|_| Problem::Broken)?;
    let form = acro_form(pdf)
        .filter(|form| !is_signed(form, is_stopped))
        .ok_or(Problem::Broken)?;
    let mut writer = Writer {
        pdf,
        numbers: HashMap::new(),
        waiting: VecDeque::new(),
        places: Vec::new(),
        changes: HashMap::new(),
        file: b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec(),
        started: Instant::now(),
        is_stopped,
    };
    let root = pdf.xref().root_id();
    let root_number = writer.number(root);
    let font = writer.reserve();
    writer.add(
        font,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
    );

    let mut unknown = Vec::new();
    for page in pdf.pages().iter() {
        writer.check()?;
        for widget in widgets(page) {
            writer.check()?;
            let Some(value) = values.get(&widget.key) else {
                continue;
            };
            if let Kind::Check | Kind::Radio = widget.kind {
                let wanted = value.texts().first().map_or("Off", |wanted| wanted);
                let state = widget
                    .states()
                    .into_iter()
                    .find(|state| lossy(state) == wanted);
                let mut name = Vec::new();
                write_name(
                    state.as_ref().map_or(b"Off", |state| state.as_ref()),
                    &mut name,
                );
                writer.change(widget.id, "AS", Some(name.clone()));
                // Of several places of a field, one has the state.
                let has_value = (writer.changes.get(&widget.field))
                    .is_some_and(|changes| changes.contains_key("V"));
                if state.is_some() || !has_value {
                    writer.change(widget.field, "V", Some(name));
                }
                continue;
            }
            let texts = value.texts();
            let written_value = match texts {
                [one] => written(one),
                several => [
                    &b"["[..],
                    &several
                        .iter()
                        .flat_map(|one| written(one))
                        .collect::<Vec<_>>(),
                    b"]",
                ]
                .concat(),
            };
            writer.change(widget.field, "V", Some(written_value));
            // The same text with formats, and the places of what is chosen.
            writer.change(widget.field, "RV", None);
            writer.change(widget.field, "I", None);
            let shown: Vec<String> = if widget.kind == Kind::Choice {
                let choices = widget.choices(Instant::now() + READ_TIME);
                let show = |one: &String| {
                    choices
                        .iter()
                        .find(|(value, _)| value == one)
                        .map_or(one, |(_, shown)| shown)
                        .clone()
                };
                texts.iter().map(show).collect()
            } else if widget.flags & MULTILINE != 0 {
                texts
                    .iter()
                    .flat_map(|text| text.split('\n'))
                    .map(str::to_owned)
                    .collect()
            } else {
                texts.iter().map(|text| text.replace('\n', " ")).collect()
            };
            let lines = shown
                .iter()
                .map(|line| encode(line))
                .collect::<Option<Vec<_>>>();
            let lines = lines.unwrap_or_else(|| {
                unknown.push(widget.key.clone());
                vec![Vec::new()]
            });
            if let Some(look) = draw(&widget, &form, &lines, font) {
                let number = writer.reserve();
                writer.add(number, &look);
                writer.change(
                    widget.id,
                    "AP",
                    Some(format!("<< /N {number} 0 R >>").into_bytes()),
                );
            }
        }
    }

    // Forms of another kind (XFA) can lie over the fields, and would still have the old values.
    let mut looks = BTreeMap::from([("XFA", None)]);
    if !unknown.is_empty() {
        looks.insert("NeedAppearances", Some(b"true".to_vec()));
    }
    if let Some(id) = pdf
        .xref()
        .get::<Dict<'_>>(root)
        .and_then(|root| root.get_ref("AcroForm"))
    {
        writer.changes.entry(id.into()).or_default().extend(looks);
    } else {
        let mut object = Vec::new();
        writer.write_dict(&form, looks, 0, &mut object);
        writer
            .changes
            .entry(root)
            .or_default()
            .insert("AcroForm", Some(object));
    }
    writer.write_all()?;

    // What the file says about itself is not reachable from the start.
    let info = writer.reserve();
    let about = pdf.metadata();
    let mut object = b"<<".to_vec();
    for (key, text) in [
        ("Title", &about.title),
        ("Author", &about.author),
        ("Subject", &about.subject),
        ("Keywords", &about.keywords),
        ("Creator", &about.creator),
        ("Producer", &about.producer),
    ] {
        if let Some(text) = text {
            write_name(key.as_bytes(), &mut object);
            object.extend(written(&decode(text)));
        }
    }
    object.extend(b">>");
    writer.add(info, &object);

    let Writer {
        mut file, places, ..
    } = writer;
    let (start, count) = (file.len(), places.len() + 1);
    file.extend(format!("xref\n0 {count}\n0000000000 65535 f \n").bytes());
    for place in places {
        file.extend(format!("{place:010} 00000 n \n").bytes());
    }
    file.extend(
        format!("trailer\n<< /Size {count} /Root {root_number} 0 R /Info {info} 0 R >>\nstartxref\n{start}\n%%EOF\n").bytes(),
    );
    Ok((file, unknown))
}
