/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::HashMap;
use std::sync::LazyLock;

use fonts_traits::{FontTemplate, FontTemplateDescriptor, LocalFontIdentifier};
use icu_locale_core::subtags::language;
use parking_lot::Mutex;
use sanderling_installed_fonts::{Font, Installed, Wish};
use servo_base::text::{UnicodeBlock, UnicodeBlockMethod};
use style::Atom;
use style::values::computed::font::GenericFontFamily;
use style::values::computed::{FontStyle, FontWeight, FontWidth};
use unicode_script::Script;

use crate::font::map_platform_values_to_style_values;
use crate::platform::add_noto_fallback_families;
use crate::{
    EmojiPresentationPreference, FallbackFontSelectionOptions, FontIdentifier,
    LowercaseFontFamilyName,
};

pub(crate) fn for_each_available_family<F>(callback: F)
where
    F: FnMut(&str),
{
    Installed::get()
        .fonts()
        .flat_map(|font| font.families())
        .for_each(callback);
}

pub(crate) fn for_each_variation<F>(family_name: &str, callback: F)
where
    F: FnMut(FontTemplate),
{
    Installed::get()
        .family(family_name)
        .filter_map(template)
        .for_each(callback);
}

/// The family that the system has in place of one that is not installed, such as Liberation Sans
/// for Arial.
pub(crate) fn replacement(family_name: &str) -> Option<LowercaseFontFamilyName> {
    static ANSWERS: LazyLock<Mutex<HashMap<String, Option<&'static str>>>> =
        LazyLock::new(Default::default);

    let mut answers = ANSWERS.lock();
    // Pages can ask for any name.
    if answers.len() > 1_000 {
        answers.clear();
    }
    answers
        .entry(family_name.to_owned())
        .or_insert_with(|| Installed::get().replacement(family_name))
        .map(Into::into)
}

/// None for a variable font as a whole. Its named styles are there as well.
fn template(font: Font) -> Option<FontTemplate> {
    if font.is_variable() {
        return None;
    }
    let identifier = LocalFontIdentifier {
        path: Atom::from(font.path()),
        face_index: font.face(),
        named_instance_index: font.named_instance(),
    };
    let style = match font.slant() {
        100 => FontStyle::ITALIC,
        110 => FontStyle::OBLIQUE,
        _ => FontStyle::NORMAL,
    };
    Some(FontTemplate::new(
        FontIdentifier::Local(identifier),
        FontTemplateDescriptor::new(style_weight(font.weight()?), style_width(font.width()?), style),
        None,
    ))
}

/// Asks for an installed font with this character. The families above are those of a few
/// distributions, and others have different ones.
pub(crate) fn font_with_character(
    character: char,
    is_emoji: bool,
    language: &str,
) -> Option<FontTemplate> {
    let font = Installed::get().best(Wish {
        families: &["sans-serif"],
        character: Some(character),
        language: (language != "und").then_some(language),
        color: is_emoji,
    })?;
    // It is only the closest one, which may not have the character.
    font.has_character(character)
        .then(|| template(font))
        .flatten()
}

pub fn fallback_font_families(options: FallbackFontSelectionOptions) -> Vec<&'static str> {
    let mut families = Vec::new();
    if options.presentation_preference == EmojiPresentationPreference::Emoji {
        families.push("Noto Color Emoji");
    }

    add_noto_fallback_families(options.clone(), &mut families);

    if let Some(block) = options.character.block() {
        match block {
            // In Japanese typography, it is not common to use different fonts
            // for Kanji(Han), Hiragana, and Katakana within the same document.
            // We uniformly fallback to Japanese fonts when the document language is Japanese.
            _ if options.language == language!("ja") => {
                families.push("TakaoPGothic");
            },
            _ if matches!(
                Script::from(options.character),
                Script::Bopomofo | Script::Han
            ) && options.language != language!("ja") =>
            {
                families.push("WenQuanYi Micro Hei");
            },
            UnicodeBlock::HalfwidthandFullwidthForms |
            UnicodeBlock::EnclosedIdeographicSupplement => families.push("WenQuanYi Micro Hei"),
            UnicodeBlock::Hiragana |
            UnicodeBlock::Katakana |
            UnicodeBlock::KatakanaPhoneticExtensions => {
                families.push("TakaoPGothic");
            },
            _ => {},
        }
    }

    // All installed fonts are looked at after these.
    families.push("DejaVu Sans");
    families.push("FreeSans");

    families
}

const MATH_FAMILIES: [&str; 10] = [
    "Latin Modern Math",
    "STIX Two Math",
    "XITS Math",
    "STIX Math",
    "Libertinus Math",
    "Cambria Math",
    "TeX Gyre Termes Math",
    "Asana Math",
    "DejaVu Math TeX Gyre",
    "Noto Sans Math",
];

pub(crate) fn default_system_generic_font_family(
    generic: GenericFontFamily,
) -> LowercaseFontFamilyName {
    // Sanderling: fonts with a `MATH` table. Without one of them, formulas look like other text.
    if generic == GenericFontFamily::Math {
        let installed = MATH_FAMILIES
            .iter()
            .find(|name| Installed::get().family(name).next().is_some());
        return match installed {
            Some(name) => (*name).into(),
            None => default_system_generic_font_family(GenericFontFamily::Serif),
        };
    }
    let name = match generic {
        GenericFontFamily::None | GenericFontFamily::Serif | GenericFontFamily::Math => "serif",
        GenericFontFamily::SansSerif | GenericFontFamily::SystemUi => "sans-serif",
        GenericFontFamily::Monospace => "monospace",
        GenericFontFamily::Cursive => "cursive",
        GenericFontFamily::Fantasy => "fantasy",
    };
    let wish = Wish {
        families: &[name],
        ..Wish::default()
    };
    if let Some(family) = Installed::get()
        .best(wish)
        .and_then(|font| font.families().next())
    {
        return family.into();
    }

    match generic {
        GenericFontFamily::None | GenericFontFamily::Serif | GenericFontFamily::Math => "Noto Serif",
        GenericFontFamily::SansSerif => "Noto Sans",
        GenericFontFamily::Monospace => "Deja Vu Sans Mono",
        GenericFontFamily::Cursive => "Comic Sans MS",
        GenericFontFamily::Fantasy => "Impact",
        GenericFontFamily::SystemUi => "Noto Sans",
    }
    .into()
}

/// From Fontconfig's scale, which the settings of a system use.
fn style_width(width: i32) -> FontWidth {
    let mapping = [
        (50., 0.5),
        (63., 0.625),
        (75., 0.75),
        (87., 0.875),
        (100., 1.0),
        (113., 1.125),
        (125., 1.25),
        (150., 1.50),
        (200., 2.00),
    ];
    let width = map_platform_values_to_style_values(&mapping, width as f64);
    FontWidth::from_percentage(width as f32)
}

/// Also from its scale.
fn style_weight(weight: i32) -> FontWeight {
    let mapping = [(0., 0.), (80., 400.), (200., 700.), (215., 1000.)];
    let weight = map_platform_values_to_style_values(&mapping, weight as f64);
    FontWeight::from_float(weight as f32)
}
