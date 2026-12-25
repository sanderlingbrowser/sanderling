/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::LazyLock;

use fontconfig_sys::constants::{
    FC_CHARSET, FC_COLOR, FC_FAMILY, FC_FILE, FC_FONTFORMAT, FC_INDEX, FC_LANG, FC_SCALABLE, FC_SLANT, FC_SLANT_ITALIC, FC_SLANT_OBLIQUE,
    FC_WEIGHT, FC_WEIGHT_BOLD, FC_WEIGHT_EXTRABLACK, FC_WEIGHT_REGULAR, FC_WIDTH,
    FC_WIDTH_CONDENSED, FC_WIDTH_EXPANDED, FC_WIDTH_EXTRACONDENSED, FC_WIDTH_EXTRAEXPANDED,
    FC_WIDTH_NORMAL, FC_WIDTH_SEMICONDENSED, FC_WIDTH_SEMIEXPANDED, FC_WIDTH_ULTRACONDENSED,
    FC_WIDTH_ULTRAEXPANDED,
};
use fontconfig_sys::{
    FcChar8, FcCharSet, FcCharSetAddChar, FcCharSetCreate, FcCharSetDestroy, FcCharSetHasChar,
    FcConfigGetCurrent, FcConfigGetFonts, FcConfigSubstitute, FcDefaultSubstitute,
    FcFontMatch, FcFontSetDestroy, FcFontSetList, FcMatchPattern, FcNameParse, FcObjectSetAdd,
    FcObjectSetCreate, FcObjectSetDestroy, FcPattern, FcPatternAddBool, FcPatternAddCharSet, FcPatternAddString, FcPatternCreate,
    FcPatternDestroy, FcPatternGetCharSet, FcPatternGetInteger, FcPatternGetString, FcResultMatch, FcSetSystem,
};
use fonts_traits::{FontTemplate, FontTemplateDescriptor, FontTemplateRef, LocalFontIdentifier};
use icu_locale_core::subtags::{Language, language};
use libc::{c_char, c_int};
use log::debug;
use parking_lot::Mutex;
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

pub(crate) fn for_each_available_family<F>(mut callback: F)
where
    F: FnMut(&str),
{
    unsafe {
        let config = FcConfigGetCurrent();
        let font_set = FcConfigGetFonts(config, FcSetSystem);
        for i in 0..((*font_set).nfont as isize) {
            let font = (*font_set).fonts.offset(i);
            let mut family: *mut FcChar8 = ptr::null_mut();
            let mut format: *mut FcChar8 = ptr::null_mut();
            let mut v: c_int = 0;
            if FcPatternGetString(*font, FC_FONTFORMAT.as_ptr() as *mut c_char, v, &mut format) !=
                FcResultMatch
            {
                continue;
            }

            // Skip bitmap fonts. They aren't supported by FreeType.
            let fontformat = CStr::from_ptr(format as *const c_char);
            if !matches!(fontformat.to_bytes(), b"TrueType" | b"CFF" | b"Type 1") {
                continue;
            }

            while FcPatternGetString(*font, FC_FAMILY.as_ptr() as *mut c_char, v, &mut family) ==
                FcResultMatch
            {
                let family_name = match CStr::from_ptr(family as *const c_char).to_str() {
                    Ok(family_name) => family_name,
                    Err(error) => {
                        log::error!(
                            "Ignoring font family because its name contains invalid UTF-8: {error:?}"
                        );
                        continue;
                    },
                };
                callback(family_name);
                v += 1;
            }
        }
    }
}

pub(crate) fn for_each_variation<F>(family_name: &str, mut callback: F)
where
    F: FnMut(FontTemplate),
{
    unsafe {
        let config = FcConfigGetCurrent();
        let mut font_set = FcConfigGetFonts(config, FcSetSystem);
        let font_set_array_ptr = &mut font_set;
        let pattern = FcPatternCreate();
        debug_assert!(!pattern.is_null());
        if pattern.is_null() {
            log::error!("Failed to create FcPattern");
            return;
        }

        let Ok(family_name_cstr) = CString::new(family_name) else {
            return;
        };
        let ok = FcPatternAddString(
            pattern,
            FC_FAMILY.as_ptr() as *mut c_char,
            family_name_cstr.as_ptr() as *const FcChar8,
        );
        debug_assert_ne!(ok, 0);
        if ok == 0 {
            log::error!("Failed to create FcPattern");
            return;
        }

        let object_set = FcObjectSetCreate();
        debug_assert!(!object_set.is_null());
        if object_set.is_null() {
            log::error!("Failed to create FcObjectSet");
            return;
        }

        FcObjectSetAdd(object_set, FC_FILE.as_ptr() as *mut c_char);
        FcObjectSetAdd(object_set, FC_INDEX.as_ptr() as *mut c_char);
        FcObjectSetAdd(object_set, FC_WEIGHT.as_ptr() as *mut c_char);
        FcObjectSetAdd(object_set, FC_SLANT.as_ptr() as *mut c_char);
        FcObjectSetAdd(object_set, FC_WIDTH.as_ptr() as *mut c_char);

        let matches = FcFontSetList(config, font_set_array_ptr, 1, pattern, object_set);
        debug!("Found {} variations for {}", (*matches).nfont, family_name);

        for variation_index in 0..((*matches).nfont as isize) {
            let font = (*matches).fonts.offset(variation_index);

            if let Some(template) = font_template_from_pattern(font.read()) {
                callback(template);
            }
        }

        FcFontSetDestroy(matches);
        FcPatternDestroy(pattern);
        FcObjectSetDestroy(object_set);
    }
}

// Based on gfxPlatformGtk::GetCommonFallbackFonts() in Gecko
/// SAFETY: the pattern must exist.
unsafe fn font_template_from_pattern(font: *mut FcPattern) -> Option<FontTemplate> {
    unsafe {
        let mut path: *mut FcChar8 = ptr::null_mut();
        let result = FcPatternGetString(font, FC_FILE.as_ptr() as *mut c_char, 0, &mut path);
        if result != FcResultMatch {
            return None;
        }
        let mut index: c_int = 0;
        let result = FcPatternGetInteger(font, FC_INDEX.as_ptr() as *mut c_char, 0, &mut index);
        if result != FcResultMatch {
            return None;
        }

        let weight = font_weight_from_fontconfig_pattern(font)?;
        let width = font_width_from_fontconfig_pattern(font)?;
        let style = font_style_from_fontconfig_pattern(font)?;

        let path = match CStr::from_ptr(path as *const c_char).to_str() {
            Ok(path) => path,
            Err(error) => {
                log::error!("Ignoring font because its path contains invalid UTF-8: {error:?}");
                return None;
            },
        };
        let local_font_identifier = LocalFontIdentifier {
            path: Atom::from(path),
            face_index: (index & 0xFFFF) as u16,
            named_instance_index: (index >> 16) as u16,
        };
        Some(FontTemplate::new(
            FontIdentifier::Local(local_font_identifier),
            FontTemplateDescriptor::new(weight, width, style),
            None,
        ))
    }
}

/// Asks Fontconfig for a font with this character. The families above are those of a few
/// distributions, and others have different ones.
fn font_with_character(options: &FallbackFontSelectionOptions) -> Option<FontTemplate> {
    let language = CString::new(options.language.as_str()).ok()?;
    // SAFETY: Fontconfig copies what is added to a pattern, and nothing is used after it is freed.
    unsafe {
        let pattern = FcNameParse(c"sans-serif".as_ptr() as *mut FcChar8);
        let characters = FcCharSetCreate();
        if pattern.is_null() || characters.is_null() {
            return None;
        }
        FcCharSetAddChar(characters, options.character as u32);
        FcPatternAddCharSet(pattern, FC_CHARSET.as_ptr(), characters);
        FcPatternAddBool(pattern, FC_SCALABLE.as_ptr(), 1);
        if options.presentation_preference == EmojiPresentationPreference::Emoji {
            FcPatternAddBool(pattern, FC_COLOR.as_ptr(), 1);
        }
        if !options.language.is_unknown() {
            FcPatternAddString(
                pattern,
                FC_LANG.as_ptr(),
                language.as_ptr() as *const FcChar8,
            );
        }
        FcConfigSubstitute(ptr::null_mut(), pattern, FcMatchPattern);
        FcDefaultSubstitute(pattern);

        let mut result = 0;
        let font = FcFontMatch(ptr::null_mut(), pattern, &mut result);
        FcPatternDestroy(pattern);
        FcCharSetDestroy(characters);
        if font.is_null() {
            return None;
        }
        // It is only the closest one, which may not have the character.
        let mut found: *mut FcCharSet = ptr::null_mut();
        let has_character = FcPatternGetCharSet(font, FC_CHARSET.as_ptr(), 0, &mut found) ==
            FcResultMatch &&
            FcCharSetHasChar(found, options.character as u32) != 0;
        let template = has_character
            .then(|| font_template_from_pattern(font))
            .flatten();
        FcPatternDestroy(font);
        template
    }
}

/// Like [`font_with_character`], but remembers the answers, also for characters that no font has.
/// Each takes about a millisecond to find, and text in a script has many of them.
pub(crate) fn cached_font_with_character(
    options: &FallbackFontSelectionOptions,
) -> Option<FontTemplateRef> {
    type Key = (char, bool, Language);
    static ANSWERS: LazyLock<Mutex<HashMap<Key, Option<FontTemplate>>>> =
        LazyLock::new(Default::default);

    let is_emoji = options.presentation_preference == EmojiPresentationPreference::Emoji;
    let key = (options.character, is_emoji, options.language);
    let mut answers = ANSWERS.lock();
    if answers.len() > 10_000 {
        answers.clear();
    }
    answers
        .entry(key)
        .or_insert_with(|| font_with_character(options))
        .clone()
        .map(FontTemplateRef::new)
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

    // Fontconfig is asked after these, and knows better which fonts there are.
    families.push("DejaVu Sans");
    families.push("FreeSans");

    families
}

pub(crate) fn default_system_generic_font_family(
    generic: GenericFontFamily,
) -> LowercaseFontFamilyName {
    let generic_string = match generic {
        GenericFontFamily::None | GenericFontFamily::Serif => c"serif",
        GenericFontFamily::SansSerif => c"sans-serif",
        GenericFontFamily::Monospace => c"monospace",
        GenericFontFamily::Cursive => c"cursive",
        GenericFontFamily::Fantasy => c"fantasy",
        GenericFontFamily::SystemUi => c"sans-serif",
    };

    let generic_name_ptr = generic_string.as_ptr();
    unsafe {
        let pattern = FcNameParse(generic_name_ptr as *mut FcChar8);
        FcConfigSubstitute(ptr::null_mut(), pattern, FcMatchPattern);
        FcDefaultSubstitute(pattern);

        let mut result = 0;
        let family_match = FcFontMatch(ptr::null_mut(), pattern, &mut result);

        if result == FcResultMatch {
            let mut match_string: *mut FcChar8 = ptr::null_mut();
            FcPatternGetString(
                family_match,
                FC_FAMILY.as_ptr() as *mut c_char,
                0,
                &mut match_string,
            );
            let family_name = CStr::from_ptr(match_string as *const c_char)
                .to_str()
                .expect("Font family name contains invalid UTF-8")
                .to_owned();

            FcPatternDestroy(family_match);
            FcPatternDestroy(pattern);

            return family_name.into();
        }

        FcPatternDestroy(family_match);
        FcPatternDestroy(pattern);
    }

    match generic {
        GenericFontFamily::None | GenericFontFamily::Serif => "Noto Serif",
        GenericFontFamily::SansSerif => "Noto Sans",
        GenericFontFamily::Monospace => "Deja Vu Sans Mono",
        GenericFontFamily::Cursive => "Comic Sans MS",
        GenericFontFamily::Fantasy => "Impact",
        GenericFontFamily::SystemUi => "Noto Sans",
    }
    .into()
}

fn font_style_from_fontconfig_pattern(pattern: *mut FcPattern) -> Option<FontStyle> {
    let mut slant: c_int = 0;
    unsafe {
        if FcResultMatch != FcPatternGetInteger(pattern, FC_SLANT.as_ptr(), 0, &mut slant) {
            return None;
        }
    }
    Some(match slant {
        FC_SLANT_ITALIC => FontStyle::ITALIC,
        FC_SLANT_OBLIQUE => FontStyle::OBLIQUE,
        _ => FontStyle::NORMAL,
    })
}

fn font_width_from_fontconfig_pattern(pattern: *mut FcPattern) -> Option<FontWidth> {
    let mut width: c_int = 0;
    unsafe {
        if FcResultMatch != FcPatternGetInteger(pattern, FC_WIDTH.as_ptr(), 0, &mut width) {
            return None;
        }
    }
    let mapping = [
        (FC_WIDTH_ULTRACONDENSED as f64, 0.5),
        (FC_WIDTH_EXTRACONDENSED as f64, 0.625),
        (FC_WIDTH_CONDENSED as f64, 0.75),
        (FC_WIDTH_SEMICONDENSED as f64, 0.875),
        (FC_WIDTH_NORMAL as f64, 1.0),
        (FC_WIDTH_SEMIEXPANDED as f64, 1.125),
        (FC_WIDTH_EXPANDED as f64, 1.25),
        (FC_WIDTH_EXTRAEXPANDED as f64, 1.50),
        (FC_WIDTH_ULTRAEXPANDED as f64, 2.00),
    ];

    let mapped_width = map_platform_values_to_style_values(&mapping, width as f64);
    Some(FontWidth::from_percentage(mapped_width as f32))
}

fn font_weight_from_fontconfig_pattern(pattern: *mut FcPattern) -> Option<FontWeight> {
    let mut weight: c_int = 0;
    unsafe {
        let result = FcPatternGetInteger(pattern, FC_WEIGHT.as_ptr(), 0, &mut weight);
        if result != FcResultMatch {
            return None;
        }
    }

    let mapping = [
        (0., 0.),
        (FC_WEIGHT_REGULAR as f64, 400_f64),
        (FC_WEIGHT_BOLD as f64, 700_f64),
        (FC_WEIGHT_EXTRABLACK as f64, 1000_f64),
    ];

    let mapped_weight = map_platform_values_to_style_values(&mapping, weight as f64);
    Some(FontWeight::from_float(mapped_weight as f32))
}
