/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use layout_api::{LayoutElement, LayoutNode};
use style::counter_style::{
    CounterBound, CounterStyle, CounterStyleRule, Descriptors, Symbol, Symbols, SymbolsType, System,
};
use style::properties::longhands::list_style_type::computed_value::T as ListStyleType;
use style::values::computed::Image;
use style::shared_lock::SharedRwLockReadGuard;
use style::stylist::Stylist;
use style::values::generics::counters::Content;
use stylo_atoms::{Atom, atom};
use web_atoms::local_name;

use crate::context::LayoutContext;
use crate::dom_traversal::{
    NodeAndStyleInfo, PseudoElementContentItem, generate_pseudo_element_content,
};
use crate::replaced::ReplacedContents;

/// <https://drafts.csswg.org/css-lists/#content-property>
pub(crate) fn make_marker<'dom>(
    context: &LayoutContext,
    info: &NodeAndStyleInfo<'dom>,
) -> Option<(NodeAndStyleInfo<'dom>, Vec<PseudoElementContentItem>)> {
    let marker_info =
        info.with_pseudo_element(context, style::selector_parser::PseudoElement::Marker)?;
    let style = &marker_info.style;
    let list_style = style.get_list();

    // https://drafts.csswg.org/css-lists/#marker-image
    let marker_image = || match &list_style.list_style_image {
        Image::Url(url) => Some(vec![
            PseudoElementContentItem::Replaced(ReplacedContents::from_image_url(
                marker_info.node,
                context,
                url,
            )?),
            PseudoElementContentItem::Text(" ".into()),
        ]),
        // XXX: Non-None image types unimplemented.
        Image::ImageSet(..) |
        Image::Gradient(..) |
        Image::Image(..) |
        Image::CrossFade(..) |
        Image::PaintWorklet(..) |
        Image::None => None,
        Image::LightDark(..) => unreachable!("light-dark() should be disabled"),
    };

    let content = match &marker_info.style.get_counters().content {
        Content::Items(_) => generate_pseudo_element_content(&marker_info, context),
        Content::None => return None,
        Content::Normal => marker_image().or_else(|| {
            // Sanderling: the number was found before the boxes are made. Bullets have none, and
            // neither have items that were styled in the middle of a layout.
            let text = context
                .numbering
                .text(marker_info.node, 0)
                .or_else(|| {
                    let rules = CounterRules::new(context);
                    marker_string(&rules, &list_style.list_style_type, place_in_list(info))
                })?;
            Some(vec![PseudoElementContentItem::Text(text)])
        })?,
    };

    Some((marker_info, content))
}

#[expect(unsafe_code)]
/// How many list items there are among the siblings up to an element.
fn place_in_list(info: &NodeAndStyleInfo<'_>) -> i32 {
    let Some(parent) = (unsafe { info.node.dangerous_flat_tree_parent() }) else {
        return 1;
    };
    let mut place = 0;
    for sibling in parent.flat_tree_children() {
        if sibling
            .as_element()
            .is_some_and(|element| *element.local_name() == local_name!("li"))
        {
            place += 1;
        }
        if sibling == info.node {
            break;
        }
    }
    place.max(1)
}

fn symbol_to_string(symbol: &Symbol) -> &str {
    match symbol {
        Symbol::String(string) => string,
        Symbol::Ident(ident) => &ident.0,
    }
}

/// Digits that follow each other, by the first one.
fn digit_zero(name: &str) -> Option<char> {
    Some(match name {
        "arabic-indic" => '\u{660}',
        "bengali" => '\u{9E6}',
        "cambodian" | "khmer" => '\u{17E0}',
        "devanagari" => '\u{966}',
        "gujarati" => '\u{AE6}',
        "gurmukhi" => '\u{A66}',
        "kannada" => '\u{CE6}',
        "lao" => '\u{ED0}',
        "malayalam" => '\u{D66}',
        "mongolian" => '\u{1810}',
        "myanmar" => '\u{1040}',
        "oriya" => '\u{B66}',
        "persian" => '\u{6F0}',
        "tamil" => '\u{BE6}',
        "telugu" => '\u{C66}',
        "thai" => '\u{E50}',
        "tibetan" => '\u{F20}',
        _ => return None,
    })
}

/// The letters of the alphabetic styles.
fn letters(name: &str) -> Option<&'static str> {
    Some(match name {
        "lower-alpha" | "lower-latin" => "abcdefghijklmnopqrstuvwxyz",
        "upper-alpha" | "upper-latin" => "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "lower-greek" => "αβγδεζηθικλμνξοπρστυφχψω",
        "hiragana" => "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわゐゑをん",
        "hiragana-iroha" => "いろはにほへとちりぬるをわかよたれそつねならむうゐのおくやまけふこえてあさきゆめみしゑひもせす",
        "katakana" => "アイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワヰヱヲン",
        "katakana-iroha" => "イロハニホヘトチリヌルヲワカヨタレソツネナラムウヰノオクヤマケフコエテアサキユメミシヱヒモセス",
        _ => return None,
    })
}

/// The symbols of the additive styles, with the largest number that they are used for.
fn additive_symbols(name: &str) -> Option<(u32, &'static [(u32, &'static str)])> {
    const LOWER_ROMAN: &[(u32, &str)] = &[
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    const UPPER_ROMAN: &[(u32, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    const HEBREW: &[(u32, &str)] = &[
        (400, "ת"),
        (300, "ש"),
        (200, "ר"),
        (100, "ק"),
        (90, "צ"),
        (80, "פ"),
        (70, "ע"),
        (60, "ס"),
        (50, "נ"),
        (40, "מ"),
        (30, "ל"),
        (20, "כ"),
        (19, "יט"),
        (18, "יח"),
        (17, "יז"),
        (16, "טז"),
        (15, "טו"),
        (10, "י"),
        (9, "ט"),
        (8, "ח"),
        (7, "ז"),
        (6, "ו"),
        (5, "ה"),
        (4, "ד"),
        (3, "ג"),
        (2, "ב"),
        (1, "א"),
    ];
    Some(match name {
        "lower-roman" => (3999, LOWER_ROMAN),
        "upper-roman" => (3999, UPPER_ROMAN),
        "hebrew" => (999, HEBREW),
        _ => return None,
    })
}

/// The letters for 1 to 9, 10 to 90 and so on, of styles that write one for each decimal place.
fn letters_by_place(name: &str) -> Option<&'static str> {
    Some(match name {
        "armenian" | "upper-armenian" => "ԱԲԳԴԵԶԷԸԹԺԻԼԽԾԿՀՁՂՃՄՅՆՇՈՉՊՋՌՍՎՏՐՑՒՓՔ",
        "lower-armenian" => "աբգդեզէըթժիլխծկհձղճմյնշոչպջռսվտրցւփք",
        "georgian" => "აბგდევზჱთიკლმნჲოპჟრსტჳფქღყშჩცძწჭხჴჯჰ",
        _ => return None,
    })
}

struct CjkStyle {
    digits: &'static str,
    /// Those for 10, 100 and 1000.
    places: [&'static str; 3],
    negative: &'static str,
    /// Whether a digit one is left out before the places.
    drops_one: DropsOne,
    /// Whether places without a digit are shown as a zero.
    shows_zero: bool,
}

#[derive(PartialEq)]
enum DropsOne {
    Never,
    /// Only for the numbers from 10 to 19.
    InTens,
    Always,
}

fn cjk_style(name: &str) -> Option<CjkStyle> {
    let (digits, places, negative, drops_one, shows_zero) = match name {
        "simp-chinese-informal" => (
            "零一二三四五六七八九",
            ["十", "百", "千"],
            "负",
            DropsOne::InTens,
            true,
        ),
        "simp-chinese-formal" => (
            "零壹贰叁肆伍陆柒捌玖",
            ["拾", "佰", "仟"],
            "负",
            DropsOne::Never,
            true,
        ),
        "trad-chinese-informal" | "cjk-ideographic" => (
            "零一二三四五六七八九",
            ["十", "百", "千"],
            "負",
            DropsOne::InTens,
            true,
        ),
        "trad-chinese-formal" => (
            "零壹貳參肆伍陸柒捌玖",
            ["拾", "佰", "仟"],
            "負",
            DropsOne::Never,
            true,
        ),
        "japanese-informal" => (
            "〇一二三四五六七八九",
            ["十", "百", "千"],
            "マイナス",
            DropsOne::Always,
            false,
        ),
        "japanese-formal" => (
            "零壱弐参四伍六七八九",
            ["拾", "百", "阡"],
            "マイナス",
            DropsOne::Never,
            false,
        ),
        "korean-hangul-formal" => (
            "영일이삼사오육칠팔구",
            ["십", "백", "천"],
            "마이너스 ",
            DropsOne::Never,
            false,
        ),
        "korean-hanja-informal" => (
            "零一二三四五六七八九",
            ["十", "百", "千"],
            "마이너스 ",
            DropsOne::Always,
            false,
        ),
        "korean-hanja-formal" => (
            "零壹貳參四五六七八九",
            ["拾", "百", "仟"],
            "마이너스 ",
            DropsOne::Never,
            false,
        ),
        _ => return None,
    };
    Some(CjkStyle {
        digits,
        places,
        negative,
        drops_one,
        shows_zero,
    })
}

impl CjkStyle {
    fn text(&self, value: i32) -> Option<String> {
        let number = value.unsigned_abs();
        if number > 9999 {
            return None;
        }
        let digit = |digit: u32| self.digits.chars().nth(digit as usize);
        let mut text = String::new();
        if value < 0 {
            text.push_str(self.negative);
        }
        if number == 0 {
            text.extend(digit(0));
            return Some(text);
        }
        let mut has_started = false;
        let mut has_gap = false;
        for place in (0..4usize).rev() {
            let current = number / 10u32.pow(place as u32) % 10;
            if current == 0 {
                has_gap = has_started;
                continue;
            }
            if has_gap && self.shows_zero {
                text.extend(digit(0));
            }
            has_gap = false;
            has_started = true;
            let is_dropped = current == 1 &&
                place > 0 &&
                match self.drops_one {
                    DropsOne::Never => false,
                    DropsOne::InTens => place == 1 && number < 20,
                    DropsOne::Always => true,
                };
            if !is_dropped {
                text.extend(digit(current));
            }
            if place > 0 {
                text.push_str(self.places[place - 1]);
            }
        }
        Some(text)
    }
}

/// Writes a positive number with symbols that go on like the columns of a spreadsheet.
fn alphabetic<T: Copy>(mut value: u32, symbols: &[T]) -> Vec<T> {
    let mut result = Vec::new();
    let length = symbols.len() as u32;
    while value > 0 {
        value -= 1;
        result.push(symbols[(value % length) as usize]);
        value /= length;
    }
    result.reverse();
    result
}

fn numeric<T: Copy>(mut value: u32, symbols: &[T]) -> Vec<T> {
    let mut result = Vec::new();
    let length = symbols.len() as u32;
    loop {
        result.push(symbols[(value % length) as usize]);
        value /= length;
        if value == 0 {
            break;
        }
    }
    result.reverse();
    result
}

/// What a named style makes of a number, if the number is in its range.
fn named_counter_text(name: &str, value: i32) -> Option<String> {
    let sign = if value < 0 { "-" } else { "" };
    let number = value.unsigned_abs();
    match name {
        "disc" => return Some("\u{2022}".into()),
        "circle" => return Some("\u{25E6}".into()),
        "square" => return Some("\u{25AA}".into()),
        "disclosure-open" => return Some("\u{25BE}".into()),
        // TODO: Use U+25C2 "◂" depending on the direction.
        "disclosure-closed" => return Some("\u{25B8}".into()),
        "decimal-leading-zero" => return Some(format!("{sign}{number:02}")),
        "cjk-decimal" => {
            let digits: Vec<_> = "〇一二三四五六七八九".chars().collect();
            return (value >= 0).then(|| numeric(number, &digits).into_iter().collect());
        },
        _ => {},
    }
    if let Some(zero) = digit_zero(name) {
        let digit = |digit: char| {
            char::from_u32(zero as u32 + digit.to_digit(10).unwrap_or_default()).unwrap_or(digit)
        };
        let digits: String = number.to_string().chars().map(digit).collect();
        return Some(format!("{sign}{digits}"));
    }
    if let Some(style) = cjk_style(name) {
        return style.text(value);
    }

    // The others begin with one.
    if value < 1 {
        return None;
    }
    if let Some(letters) = letters(name) {
        let letters: Vec<_> = letters.chars().collect();
        return Some(alphabetic(number, &letters).into_iter().collect());
    }
    if let Some((largest, symbols)) = additive_symbols(name) {
        let mut rest = number;
        let mut text = String::new();
        for (weight, symbol) in symbols {
            while rest >= *weight {
                text.push_str(symbol);
                rest -= weight;
            }
        }
        return (number <= largest).then_some(text);
    }
    if let Some(letters) = letters_by_place(name) {
        // Georgian has a letter for ten thousand too.
        let ten_thousand = match (number / 10000, name) {
            (0, _) => None,
            (1, "georgian") => Some('ჵ'),
            _ => return None,
        };
        let letters: Vec<_> = letters.chars().collect();
        let digits = (0..4usize).rev().filter_map(|place| {
            let digit = number / 10u32.pow(place as u32) % 10;
            (digit > 0).then(|| letters.get(place * 9 + digit as usize - 1).copied())?
        });
        return Some(ten_thousand.into_iter().chain(digits).collect());
    }
    let fixed = match name {
        "cjk-earthly-branch" => "子丑寅卯辰巳午未申酉戌亥",
        "cjk-heavenly-stem" => "甲乙丙丁戊己庚辛壬癸",
        _ => return None,
    };
    fixed.chars().nth(number as usize - 1).map(String::from)
}

/// Longer texts help nobody, and take memory. Browsers may give up from 60 characters on.
const LONGEST_TEXT: usize = 200;

/// What a system makes of a positive number, or of any for those that count around.
fn text_from_symbols(system: SymbolsType, symbols: &[&str], value: i32) -> Option<String> {
    let length = symbols.len() as u32;
    let number = value.unsigned_abs();
    match system {
        SymbolsType::Cyclic if length > 0 => {
            let index = (i64::from(value) - 1).rem_euclid(i64::from(length));
            Some(symbols[index as usize].to_owned())
        },
        SymbolsType::Numeric if length > 1 => Some(numeric(number, symbols).concat()),
        SymbolsType::Alphabetic if length > 1 && number > 0 => {
            Some(alphabetic(number, symbols).concat())
        },
        SymbolsType::Symbolic if length > 0 && number > 0 => {
            let symbol = symbols[((number - 1) % length) as usize];
            let times = (number - 1) / length + 1;
            (times as usize <= LONGEST_TEXT).then(|| symbol.repeat(times as usize))
        },
        SymbolsType::Fixed if value > 0 => symbols
            .get(number as usize - 1)
            .map(|symbol| (*symbol).to_owned()),
        _ => None,
    }
}

fn strings(symbols: &Symbols) -> Vec<&str> {
    symbols.0.iter().map(symbol_to_string).collect()
}

/// The `@counter-style` rules of a document.
pub(crate) struct CounterRules<'a> {
    stylist: &'a Stylist,
    guard: &'a SharedRwLockReadGuard<'a>,
}

/// A style with those that it extends.
struct Extended<'a> {
    /// The style itself first.
    rules: Vec<&'a CounterStyleRule>,
    /// If the last one extends a style that is built in.
    built_in: Option<Atom>,
}

impl<'a> CounterRules<'a> {
    pub(crate) fn new(context: &'a LayoutContext<'_>) -> Self {
        Self {
            stylist: context.style_context.stylist,
            guard: context.style_context.guards.author,
        }
    }

    fn rule(&self, name: &Atom) -> Option<&'a CounterStyleRule> {
        Some(self.stylist.lookup_counter_style(name)?.read_with(self.guard))
    }

    fn find(&self, name: &Atom) -> Option<Extended<'a>> {
        let mut rules = vec![self.rule(name)?];
        let mut built_in = None;
        while let System::Extends(name) = rules.last()?.resolved_system() {
            match self.rule(&name.0) {
                // > If a @counter-style uses the extends system ... in a cycle, all of the
                // > counter styles participating in the cycle must be treated as if they were
                // > extending the decimal counter style instead.
                Some(rule) if rules.iter().any(|other| std::ptr::eq(*other, rule)) => {
                    let start = rules.iter().position(|other| std::ptr::eq(*other, rule))?;
                    rules.truncate(start.max(1));
                    built_in = Some(atom!("decimal"));
                    break;
                },
                Some(rule) => rules.push(rule),
                None => {
                    built_in = Some(name.0.clone());
                    break;
                },
            }
        }
        Some(Extended { rules, built_in })
    }

    /// What a style with a name makes of a number.
    ///
    /// <https://drafts.csswg.org/css-counter-styles-3/#generate-a-counter>
    fn text(&self, name: &Atom, value: i32) -> Option<String> {
        let mut name = name.clone();
        let mut tried: Vec<Atom> = Vec::new();
        while !tried.contains(&name) {
            let Some(style) = self.find(&name) else {
                return named_counter_text(&name, value);
            };
            if let Some(text) = style.text(value) {
                return Some(text);
            }
            let fallback = style.get(|descriptors| descriptors.fallback.as_ref())?;
            tried.push(std::mem::replace(&mut name, fallback.0.0.clone()));
        }
        None
    }
}

impl<'a> Extended<'a> {
    fn get<T: ?Sized>(&self, find: impl Fn(&'a Descriptors) -> Option<&'a T>) -> Option<&'a T> {
        self.rules.iter().find_map(|rule| find(rule.descriptors()))
    }

    fn is_in_range(&self, value: i32) -> bool {
        // `auto` counts as something that has been said.
        let ranges = self.get(|descriptors| descriptors.range.as_ref());
        if let Some(ranges) = ranges.filter(|ranges| !ranges.0.is_empty()) {
            let bound = |bound: &CounterBound| match bound {
                CounterBound::Integer(integer) => integer.resolve(),
                CounterBound::Infinite => None,
            };
            return ranges.0.iter().any(|range| {
                bound(&range.start).is_none_or(|start| start <= value) &&
                    bound(&range.end).is_none_or(|end| value <= end)
            });
        }
        if self.built_in.is_some() {
            // Those know themselves.
            return true;
        }
        match self.system() {
            System::Alphabetic | System::Symbolic => value > 0,
            System::Additive => value >= 0,
            _ => true,
        }
    }

    fn system(&self) -> &'a System {
        self.rules
            .last()
            .expect("There is always one")
            .resolved_system()
    }

    /// `None` if the style has no text for the number.
    fn text(&self, value: i32) -> Option<String> {
        if !self.is_in_range(value) {
            return None;
        }
        let system = self.system();
        let is_negative = value < 0 &&
            match &self.built_in {
                Some(name) => !matches!(
                    &**name,
                    "disc" | "circle" | "square" | "disclosure-open" | "disclosure-closed"
                ),
                None => !matches!(system, System::Cyclic | System::Fixed { .. }),
            };
        let rest = match is_negative {
            true => value.checked_abs().unwrap_or(i32::MAX),
            false => value,
        };
        let descriptors = self.rules.last()?.descriptors();
        let symbols = descriptors.symbols.as_ref().map(strings).unwrap_or_default();
        let text = match (&self.built_in, system) {
            (Some(name), _) => match named_counter_text(name, rest) {
                Some(text) => text,
                // Styles that are not known count as decimal ones.
                None if !is_built_in(name) => rest.to_string(),
                None => return None,
            },
            (None, System::Cyclic) => text_from_symbols(SymbolsType::Cyclic, &symbols, rest)?,
            (None, System::Numeric) => text_from_symbols(SymbolsType::Numeric, &symbols, rest)?,
            (None, System::Alphabetic) => {
                text_from_symbols(SymbolsType::Alphabetic, &symbols, rest)?
            },
            (None, System::Symbolic) => text_from_symbols(SymbolsType::Symbolic, &symbols, rest)?,
            (None, System::Fixed { first_symbol_value }) => {
                let first = first_symbol_value
                    .as_ref()
                    .and_then(|first| first.resolve())
                    .unwrap_or(1);
                let place = i64::from(rest) - i64::from(first);
                (*symbols.get(usize::try_from(place).ok()?)?).to_owned()
            },
            (None, System::Additive) => {
                let mut text = String::new();
                let mut rest = rest;
                for tuple in descriptors.additive_symbols.as_ref()?.0.iter() {
                    let symbol = symbol_to_string(&tuple.symbol);
                    match tuple.weight.resolve()? {
                        0 if rest == 0 && text.is_empty() => text.push_str(symbol),
                        weight if weight > 0 && rest >= weight => {
                            let times = (rest / weight) as usize;
                            if times > LONGEST_TEXT {
                                return None;
                            }
                            text.push_str(&symbol.repeat(times));
                            rest %= weight;
                        },
                        _ => {},
                    }
                }
                if rest != 0 || text.is_empty() {
                    return None;
                }
                text
            },
            (None, System::Extends(_)) => return None,
        };

        let sign = self.get(|descriptors| descriptors.negative.as_ref());
        let (before, after) = match sign.filter(|_| is_negative) {
            Some(sign) => (
                symbol_to_string(&sign.0),
                sign.1.as_ref().map(symbol_to_string).unwrap_or_default(),
            ),
            None if is_negative => ("-", ""),
            None => ("", ""),
        };
        let mut filling = String::new();
        if let Some(pad) = self.get(|descriptors| descriptors.pad.as_ref()) {
            let length = [&text, before, after]
                .iter()
                .map(|part| part.chars().count())
                .sum::<usize>();
            let missing = (pad.0.resolve()?.max(0) as usize).saturating_sub(length);
            if missing > LONGEST_TEXT {
                return None;
            }
            filling = symbol_to_string(&pad.1).repeat(missing);
        }
        Some(format!("{before}{filling}{text}{after}"))
    }
}

fn is_built_in(name: &str) -> bool {
    name != "decimal" && named_counter_text(name, 1).is_some()
}

/// Changed for Sanderling: this writes any number, not only zero, and knows `@counter-style`.
///
/// <https://drafts.csswg.org/css-counter-styles-3/#generate-a-counter>
pub(crate) fn counter_text(
    rules: &CounterRules<'_>,
    counter_style: &CounterStyle,
    value: i32,
) -> String {
    let text = match counter_style {
        CounterStyle::None => Some(String::new()),
        CounterStyle::String(string) => Some(string.to_string()),
        CounterStyle::Name(name) => rules.text(&name.0, value),
        CounterStyle::Symbols { ty, symbols } => {
            let symbols = strings(symbols);
            match ty {
                SymbolsType::Numeric if value < 0 => {
                    text_from_symbols(SymbolsType::Numeric, &symbols, value)
                        .map(|text| format!("-{text}"))
                },
                SymbolsType::Alphabetic | SymbolsType::Symbolic if value < 1 => None,
                _ => text_from_symbols(*ty, &symbols, value),
            }
        },
    };
    text.unwrap_or_else(|| value.to_string())
}

/// What stands behind the number in a list whose style is built in.
fn suffix_of(name: &Atom) -> &'static str {
    match *name {
        atom!("disc") |
        atom!("circle") |
        atom!("square") |
        atom!("disclosure-open") |
        atom!("disclosure-closed") => " ",
        atom!("hiragana") |
        atom!("hiragana-iroha") |
        atom!("katakana") |
        atom!("katakana-iroha") |
        atom!("cjk-decimal") |
        atom!("cjk-earthly-branch") |
        atom!("cjk-heavenly-stem") |
        atom!("japanese-informal") |
        atom!("japanese-formal") |
        atom!("simp-chinese-informal") |
        atom!("simp-chinese-formal") |
        atom!("trad-chinese-informal") |
        atom!("trad-chinese-formal") |
        atom!("cjk-ideographic") => "\u{3001}", /* "、" */
        atom!("korean-hangul-formal") |
        atom!("korean-hanja-informal") |
        atom!("korean-hanja-formal") => ", ",
        atom!("ethiopic-numeric") => "/ ",
        _ => ". ",
    }
}

/// <https://drafts.csswg.org/css-lists/#marker-string>
pub(crate) fn marker_string(
    rules: &CounterRules<'_>,
    list_style_type: &ListStyleType,
    value: i32,
) -> Option<String> {
    if let CounterStyle::Name(name) = &list_style_type.0 &&
        let Some(style) = rules.find(&name.0)
    {
        let prefix = style
            .get(|descriptors| descriptors.prefix.as_ref())
            .map(symbol_to_string)
            .unwrap_or_default();
        let suffix = style
            .get(|descriptors| descriptors.suffix.as_ref())
            .map(symbol_to_string)
            .unwrap_or_else(|| suffix_of(style.built_in.as_ref().unwrap_or(&atom!("decimal"))));
        let text = counter_text(rules, &list_style_type.0, value);
        return Some(format!("{prefix}{text}{suffix}"));
    }

    let suffix = match &list_style_type.0 {
        CounterStyle::None => return None,
        CounterStyle::String(string) => return Some(string.to_string()),
        CounterStyle::Name(name) => suffix_of(&name.0),
        CounterStyle::Symbols { .. } => " ",
    };
    Some(format!(
        "{}{}",
        counter_text(rules, &list_style_type.0, value),
        suffix
    ))
}
