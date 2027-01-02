/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: keeps the glyphs of words. Text consists of few different words, and pages
//! lay out the same text again and again with something added, so most of them have been shaped
//! before. This is only for fonts and text where the result is the same as for the whole text, see
//! `word_boundaries`.

use std::sync::Arc;

use app_units::Au;
use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use parking_lot::RwLock;
use read_fonts::types::Tag;
use rustc_hash::FxHashMap;
use style::Atom;
use unicode_script::Script;

use crate::font::FontTableMethods;
use crate::glyph::{GlyphEntry, ShapedText};
use crate::word_boundaries::{NEEDED_TABLES, are_words_independent};
use crate::{Font, ShapingFlags, ShapingOptions};

/// Longer ones are not kept: they hardly ever come back.
const LONGEST_WORD: usize = 48;

/// When there are more, all of them are forgotten.
const MOST_WORDS: usize = 8192;

/// The same for ways to shape text with one font.
const MOST_SETS: usize = 16;

/// What the glyphs of a word depend on, apart from the font.
#[derive(Eq, PartialEq)]
struct Key {
    letter_spacing: Au,
    word_spacing: Au,
    script: Script,
    language: Atom,
    language_override: Option<Tag>,
    font_features: Box<[(Tag, u32)]>,
    flags: ShapingFlags,
}

impl Key {
    fn matches(&self, options: &ShapingOptions, font_features: &[(Tag, u32)]) -> bool {
        self.letter_spacing == options.letter_spacing &&
            self.word_spacing == options.word_spacing &&
            self.script == options.script &&
            self.language == options.language &&
            self.language_override == options.language_override &&
            *self.font_features == *font_features &&
            self.flags == options.flags
    }
}

enum Word {
    /// One glyph for each character, which are `length` entries from `start` on in `Words::glyphs`.
    Simple {
        start: u32,
        length: u32,
        advance: Au,
    },
    Other(Box<ShapedText>),
}

#[derive(Default)]
struct Words {
    /// The words, with the spaces around them.
    places: FxHashMap<Box<str>, Word>,
    glyphs: Vec<GlyphEntry>,
}

struct WordSet {
    key: Key,
    /// Whether the font draws words the same wherever they are.
    is_usable: bool,
    words: RwLock<Words>,
}

/// The words that were shaped with a font.
#[derive(Default)]
pub(crate) struct ShapedWords {
    sets: RwLock<Vec<Arc<WordSet>>>,
}

impl MallocSizeOf for ShapedWords {
    fn size_of(&self, ops: &mut MallocSizeOfOps) -> usize {
        let sets = self.sets.read();
        sets.iter()
            .map(|set| {
                let words = set.words.read();
                let others = words.places.values().map(|word| match word {
                    Word::Simple { .. } => 0,
                    Word::Other(text) => size_of::<ShapedText>() + text.size_of(ops),
                });
                let others = others.sum::<usize>();
                let names = words.places.keys().map(|name| name.len()).sum::<usize>();
                others +
                    names +
                    words.places.capacity() * size_of::<(Box<str>, Word)>() +
                    words.glyphs.capacity() * size_of::<GlyphEntry>()
            })
            .sum()
    }
}

/// Whether text with this character can be shaped word by word: letters, digits and punctuation that
/// don't join, don't combine with what is before them and are not left out.
fn is_plain(character: char) -> bool {
    matches!(character,
        ' '..='~' |
        '\u{A0}'..='\u{AC}' |
        '\u{AE}'..='\u{2AF}' |
        '\u{370}'..='\u{482}' |
        '\u{48A}'..='\u{52F}' |
        '\u{1E00}'..='\u{1FFF}' |
        '\u{2010}'..='\u{2027}' |
        '\u{2030}'..='\u{2043}' |
        '\u{20A0}'..='\u{20BF}' |
        '\u{2122}')
}

fn is_plain_text(text: &str) -> bool {
    // Written like this, it looks at many bytes at once.
    let is_plain_ascii = text
        .as_bytes()
        .iter()
        .fold(true, |all, byte| all & (byte.wrapping_sub(b' ') < 0x5F));
    is_plain_ascii || text.chars().all(is_plain)
}

impl ShapedWords {
    fn set(
        &self,
        font: &Font,
        options: &ShapingOptions,
        font_features: &[(Tag, u32)],
    ) -> Arc<WordSet> {
        let find = |sets: &[Arc<WordSet>]| {
            sets.iter()
                .find(|set| set.key.matches(options, font_features))
                .cloned()
        };
        if let Some(set) = find(&self.sets.read()) {
            return set;
        }
        let set = Arc::new(WordSet {
            key: Key {
                letter_spacing: options.letter_spacing,
                word_spacing: options.word_spacing,
                script: options.script,
                language: options.language.clone(),
                language_override: options.language_override,
                font_features: font_features.into(),
                flags: options.flags,
            },
            is_usable: is_usable(font, options, font_features),
            words: Default::default(),
        });
        let mut sets = self.sets.write();
        if let Some(set) = find(&sets) {
            return set;
        }
        if sets.len() >= MOST_SETS {
            sets.clear();
        }
        sets.push(set.clone());
        set
    }

    /// Shapes text from the words in it, or returns `None` if it has to be shaped as a whole.
    pub(crate) fn shape(
        &self,
        font: &Font,
        text: &str,
        options: &ShapingOptions,
        font_features: &[(Tag, u32)],
        shape: impl Fn(&str) -> ShapedText,
    ) -> Option<ShapedText> {
        if !text.contains(' ') || !is_plain_text(text) {
            return None;
        }
        let set = self.set(font, options, font_features);
        if !set.is_usable {
            return None;
        }

        let mut shaped_text = ShapedText::new(text.len(), false);
        let mut words = set.words.read();
        let mut start = 0;
        while start < text.len() {
            // A word has the space before it, and is shaped with the one after it.
            let end = text.as_bytes()[start + 1..]
                .iter()
                .position(|byte| *byte == b' ')
                .map_or(text.len(), |length| start + 1 + length);
            let has_space_after = end < text.len();
            let name = &text[start..end + usize::from(has_space_after)];
            match words.places.get(name) {
                Some(Word::Simple {
                    start,
                    length,
                    advance,
                }) => {
                    let start = *start as usize;
                    let glyphs = &words.glyphs[start..start + *length as usize];
                    shaped_text.append_simple(glyphs, *advance, name.starts_with(' '));
                },
                Some(Word::Other(word)) => shaped_text.append(word),
                None => {
                    drop(words);
                    let mut word = shape(name);
                    if has_space_after && !word.remove_last_character() {
                        return None;
                    }
                    shaped_text.append(&word);
                    if name.len() <= LONGEST_WORD {
                        set.words.write().insert(name, word);
                    }
                    words = set.words.read();
                },
            }
            start = end;
        }
        Some(shaped_text)
    }
}

impl Words {
    fn insert(&mut self, name: &str, word: ShapedText) {
        if self.places.len() >= MOST_WORDS {
            self.places.clear();
            self.glyphs.clear();
        }
        let word = match word.simple_glyphs(name.starts_with(' ')) {
            Some((glyphs, advance)) => {
                let start = self.glyphs.len() as u32;
                self.glyphs.extend_from_slice(glyphs);
                Word::Simple {
                    start,
                    length: glyphs.len() as u32,
                    advance,
                }
            },
            None => Word::Other(Box::new(word)),
        };
        self.places.insert(name.into(), word);
    }
}

fn is_usable(font: &Font, options: &ShapingOptions, font_features: &[(Tag, u32)]) -> bool {
    // A language can name a script for the shaper, as in `x-hbsc-6c61746e`.
    if options
        .flags
        .intersects(ShapingFlags::RTL_FLAG | ShapingFlags::UPRIGHT_FLAG) ||
        options.language.contains("-hb")
    {
        return false;
    }
    let script = match options.script {
        Script::Latin => b"latn",
        Script::Greek => b"grek",
        Script::Cyrillic => b"cyrl",
        Script::Common => b"DFLT",
        _ => return false,
    };
    let Some(space) = font
        .glyph_index(' ')
        .and_then(|glyph| u16::try_from(glyph).ok())
    else {
        return false;
    };
    let extra_features = font_features
        .iter()
        .filter(|(_, value)| *value != 0)
        .map(|(tag, _)| *tag)
        .collect::<Vec<_>>();
    let tables = NEEDED_TABLES.map(|tag| font.table_for_tag(Tag::new(tag)));
    are_words_independent(
        |tag| {
            let index = NEEDED_TABLES.iter().position(|needed| *needed == tag)?;
            Some(tables[index].as_ref()?.buffer())
        },
        space,
        script,
        &extra_features,
    )
}

#[cfg(test)]
mod tests {
    use app_units::Au;
    use fonts_traits::{
        FontData, FontDescriptor, FontIdentifier, FontTemplate, FontTemplateDescriptor,
        FontTemplateRef,
    };
    use read_fonts::types::Tag;
    use servo_url::ServoUrl;
    use style::properties::ComputedValues;
    use style::properties::style_structs::Font as FontStyleStruct;
    use style::values::computed::{
        FontVariantEastAsian, FontVariantLigatures, FontVariantNumeric,
    };
    use unicode_script::Script;

    use super::*;

    fn options() -> ShapingOptions {
        ShapingOptions {
            letter_spacing: Au(0),
            word_spacing: Au(0),
            script: Script::Latin,
            language: Atom::from("en"),
            language_override: None,
            ligatures: FontVariantLigatures::NORMAL,
            numeric: FontVariantNumeric::NORMAL,
            east_asian: FontVariantEastAsian::NORMAL,
            feature_settings: style::values::computed::FontFeatureSettings::normal(),
            position: style::computed_values::font_variant_position::T::Normal,
            alternates: Default::default(),
            flags: ShapingFlags::empty(),
        }
    }

    const TEXTS: [&str; 5] = [
        "AVATAR To Ty. P. A V. fi ffi office waffle  two  spaces f f i Te \"Quoted,\" text. L' T- 11 1/2 ",
        " -> <- => != www :: a -- b ... x * y 3 x 4 10:30 a:b [x] (Y) {V} /A/ \\V W. Y, F, r, r. 'A' A",
        "AV To We Yo Wa P, A Y T A W V A T Y L T L Y f A r A 1 1 7 A A 7",
        "\u{c4}rger \u{201c}Zo\u{eb}\u{201d} na\u{ef}ve \u{2013} caf\u{e9} \u{2014} T\u{e9} \u{2026} V\u{e5} \u{a0}\u{a0} x\u{a0}V \u{20ac} 5 \u{2122}",
        "\u{413}\u{430}\u{437}\u{435}\u{442}\u{430} \u{423} \u{422}\u{430}\u{43c} \u{393}\u{3ac}\u{3bb}\u{3b1} \u{3a4}\u{3bf} \u{1e9e} \u{1eb6}n",
    ];

    /// With the fonts of this computer, or those in `SANDERLING_TEST_FONTS`.
    #[test]
    fn words_look_as_in_the_whole_text() {
        let folder =
            std::env::var("SANDERLING_TEST_FONTS").unwrap_or_else(|_| "/usr/share/fonts".into());
        let mut folders = vec![std::path::PathBuf::from(folder)];
        let (mut usable, mut all) = (0, 0);
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                if !path
                    .extension()
                    .is_some_and(|end| end == "ttf" || end == "otf")
                {
                    continue;
                }
                let data = FontData::from_bytes(&std::fs::read(&path).unwrap());
                let template = FontTemplateRef::new(FontTemplate::new(
                    FontIdentifier::Web(ServoUrl::from_file_path(&path).unwrap()),
                    FontTemplateDescriptor::default(),
                    None,
                ));
                let style = ComputedValues::initial_values_with_font_override(
                    FontStyleStruct::initial_values(),
                );
                let descriptor = FontDescriptor::from(style.get_font());
                let Ok(font) =
                    Font::new(template, descriptor, Some(data), None, &Default::default())
                else {
                    continue;
                };
                all += 1;
                let shaper = crate::shapers::Shaper::new(&font);
                let mut is_usable = false;
                for features in [
                    &[(Tag::new(b"liga"), 1), (Tag::new(b"clig"), 1)][..],
                    &[(Tag::new(b"kern"), 0), (Tag::new(b"liga"), 0)],
                    &[(Tag::new(b"tnum"), 1), (Tag::new(b"smcp"), 1)],
                ] {
                    for letter_spacing in [Au(0), Au(70), Au(-31)] {
                        let mut options = options();
                        options.letter_spacing = letter_spacing;
                        options.word_spacing = letter_spacing;
                        for text in TEXTS.iter().chain(&TEXTS) {
                            let shape = |text: &str| {
                                shaper.shape_text(&font, text, &options, features)
                            };
                            let words = ShapedWords::default();
                            // The second time, the words are there.
                            for _ in 0..2 {
                                if let Some(shaped) =
                                    words.shape(&font, text, &options, features, shape)
                                {
                                    is_usable = true;
                                    assert!(
                                        shaped.is_same(&shape(text)),
                                        "{path:?} {features:?} {text}\n{shaped:?}\n{:?}",
                                        shape(text)
                                    );
                                }
                            }
                        }
                    }
                }
                usable += usize::from(is_usable);
                if !is_usable {
                    eprintln!("as a whole: {path:?}");
                }
            }
        }
        eprintln!("{usable} of {all} fonts shaped by words");
    }
}
