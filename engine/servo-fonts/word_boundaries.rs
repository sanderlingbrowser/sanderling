/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: finds out whether a font draws each word the same whatever the words around
//! it are, so that a word has to be shaped only once. What a font does with a letter may depend on
//! the letters near it, and that can reach beyond a space.
//!
//! A word is shaped together with the space before it and the space after it. So rules for two
//! neighbours, such as kerning between a space and a letter, do no harm. What does are rules which
//! look past a space, or which change a space because of what is before it. If anything is not
//! understood, the answer is no, and the text is shaped as a whole.

use read_fonts::types::Tag;

/// The features that the shaper uses without being asked, apart from those for fractions, which need
/// a character that is not shaped word by word.
const DEFAULT_FEATURES: [&[u8; 4]; 22] = [
    b"abvm", b"blwm", b"ccmp", b"locl", b"mark", b"mkmk", b"rlig", b"calt", b"clig", b"curs",
    b"dist", b"kern", b"liga", b"rclt", b"rvrn", b"ltra", b"ltrm", b"rand", b"Harf", b"HARF",
    b"Buzz", b"BUZZ",
];

/// The tables that are looked at.
pub(crate) const NEEDED_TABLES: [&[u8; 4]; 8] = [
    b"GSUB", b"GPOS", b"GDEF", b"kern", b"morx", b"mort", b"kerx", b"trak",
];

/// What the shaper takes, in this order, if a font has no rules for a script.
const OTHER_SCRIPTS: [&[u8; 4]; 3] = [b"DFLT", b"dflt", b"latn"];

/// Lookups that leave out certain glyphs, and the class that the font gives to those.
const IGNORES: [(u16, u16); 3] = [(0x2, 1), (0x4, 2), (0x8, 3)];

#[derive(Clone, Copy)]
struct Data<'a>(&'a [u8]);

impl<'a> Data<'a> {
    fn u16(self, at: usize) -> Option<u16> {
        let bytes = self.0.get(at..at.checked_add(2)?)?;
        Some(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn size(self, at: usize) -> Option<usize> {
        self.u16(at).map(usize::from)
    }

    fn u32(self, at: usize) -> Option<usize> {
        Some((self.size(at)? << 16) | self.size(at + 2)?)
    }

    fn tag(self, at: usize) -> Option<&'a [u8]> {
        self.0.get(at..at.checked_add(4)?)
    }

    fn from(self, at: usize) -> Option<Self> {
        self.0.get(at..).map(Data)
    }

    /// The part that the offset at this place leads to, which has to be there.
    fn follow(self, at: usize) -> Option<Self> {
        match self.size(at)? {
            0 => None,
            offset => self.from(offset),
        }
    }

    /// Finds the last of `count` sorted records whose first number is not above `glyph`.
    fn find(self, at: usize, count: usize, size: usize, glyph: u16) -> Option<Option<usize>> {
        let (mut low, mut high) = (0, count);
        while low < high {
            let middle = (low + high) / 2;
            if self.u16(at + middle * size)? <= glyph {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        Some(low.checked_sub(1).map(|index| at + index * size))
    }

    /// The place of the glyph in a coverage table, if it is in there.
    fn coverage(self, glyph: u16) -> Option<Option<usize>> {
        let count = self.size(2)?;
        match self.u16(0)? {
            1 => Some(match self.find(4, count, 2, glyph)? {
                Some(at) if self.u16(at)? == glyph => Some((at - 4) / 2),
                _ => None,
            }),
            2 => Some(match self.find(4, count, 6, glyph)? {
                Some(at) if self.u16(at + 2)? >= glyph => {
                    Some(self.size(at + 4)? + usize::from(glyph - self.u16(at)?))
                },
                _ => None,
            }),
            _ => None,
        }
    }

    fn class(self, glyph: u16) -> Option<u16> {
        match self.u16(0)? {
            1 => match glyph.checked_sub(self.u16(2)?) {
                Some(index) if index < self.u16(4)? => self.u16(6 + usize::from(index) * 2),
                _ => Some(0),
            },
            2 => match self.find(4, self.size(2)?, 6, glyph)? {
                Some(at) if self.u16(at + 2)? >= glyph => self.u16(at + 4),
                _ => Some(0),
            },
            _ => None,
        }
    }

    /// The class of a glyph in the table that the offset at this place leads to, if there is one.
    fn class_by_offset(self, at: usize, glyph: u16) -> Option<u16> {
        match self.size(at)? {
            0 => Some(0),
            offset => self.from(offset)?.class(glyph),
        }
    }
}

/// What a lookup looks for, one entry for each glyph: whether that can be a space.
struct Sequence {
    backtrack: Vec<bool>,
    input: Vec<bool>,
    lookahead: Vec<bool>,
}

impl Sequence {
    /// Whether all that this can match is between two spaces. A space at the end must not be one
    /// of those that are changed.
    fn stays_between_spaces(&self) -> bool {
        let count = self.backtrack.len() + self.input.len() + self.lookahead.len();
        (self.backtrack.iter().rev())
            .chain(&self.input)
            .chain(&self.lookahead)
            .enumerate()
            .all(|(index, is_space)| {
                !is_space || index == 0 || (index + 1 == count && !self.lookahead.is_empty())
            })
    }
}

/// One of the tables `GSUB` and `GPOS`.
struct Rules<'a> {
    table: Data<'a>,
    is_positioning: bool,
    space: u16,
    /// The script of the text.
    script: &'static [u8; 4],
    /// The class of the space in `GDEF`.
    space_class: u16,
    /// Lookups that have to be checked, and which are in there already.
    queue: Vec<usize>,
    is_queued: Vec<bool>,
}

impl Rules<'_> {
    fn enqueue(&mut self, lookup: usize) -> Option<()> {
        // A lookup that does not exist is left out by the shaper, too.
        if let Some(is_queued) = self.is_queued.get_mut(lookup) &&
            !std::mem::replace(is_queued, true)
        {
            self.queue.push(lookup);
        }
        Some(())
    }

    /// Adds the lookups of the features that count. Says whether kerning is among them in each
    /// language.
    fn enqueue_features(&mut self, is_used: &dyn Fn(&[u8]) -> bool) -> Option<bool> {
        let table = self.table;
        let (scripts, features) = (table.follow(4)?, table.follow(6)?);
        let mut wanted = Vec::new();
        let count = scripts.size(0)?;
        // The shaper searches in them as if they were sorted.
        if !(1..count).all(|index| scripts.tag(index * 6 - 4) < scripts.tag(index * 6 + 2)) {
            return None;
        }
        let script = std::iter::once(self.script)
            .chain(OTHER_SCRIPTS)
            .find_map(|tag| {
                (0..count)
                    .map(|index| 2 + index * 6)
                    .find(|at| scripts.tag(*at) == Some(&tag[..]))
            });
        let mut has_kerning = script.is_some();
        if let Some(at) = script {
            let script = scripts.follow(at + 4)?;
            let mut languages = Vec::new();
            if script.u16(0)? != 0 {
                languages.push(script.follow(0)?);
            } else {
                has_kerning = false;
            }
            for index in 0..script.size(2)? {
                languages.push(script.follow(4 + index * 6 + 4)?);
            }
            for language in languages {
                let mut has_own_kerning = false;
                let required = language.size(2)?;
                if required != 0xFFFF {
                    wanted.push(required);
                }
                for index in 0..language.size(4)? {
                    let feature = language.size(6 + index * 2)?;
                    let tag = features.tag(2 + feature * 6)?;
                    has_own_kerning |= tag == b"kern";
                    if is_used(tag) {
                        wanted.push(feature);
                    }
                }
                has_kerning &= has_own_kerning;
            }
        }
        wanted.sort_unstable();
        wanted.dedup();
        for feature in wanted {
            let feature = features.follow(2 + feature * 6 + 4)?;
            for index in 0..feature.size(2)? {
                self.enqueue(feature.size(4 + index * 2)?);
            }
        }
        Some(has_kerning)
    }

    fn check(&mut self, is_used: &dyn Fn(&[u8]) -> bool) -> Option<bool> {
        if self.table.u16(0)? != 1 {
            return None;
        }
        let has_variations = match self.table.u16(2)? {
            0 => false,
            1 => self.table.u32(10)? != 0,
            _ => return None,
        };
        let lookups = self.table.follow(8)?;
        self.is_queued = vec![false; lookups.size(0)?];
        let has_kerning = self.enqueue_features(is_used)?;
        if has_variations {
            // Other lookups may take their place.
            for lookup in 0..self.is_queued.len() {
                self.enqueue(lookup);
            }
        }
        while let Some(lookup) = self.queue.pop() {
            self.check_lookup(lookups.follow(2 + lookup * 2)?)?;
        }
        Some(has_kerning)
    }

    fn check_lookup(&mut self, lookup: Data<'_>) -> Option<()> {
        let flags = lookup.u16(2)?;
        let leaves_out_spaces = IGNORES
            .iter()
            .any(|(flag, class)| flags & flag != 0 && *class == self.space_class);
        for index in 0..lookup.size(4)? {
            let mut kind = lookup.u16(0)?;
            let mut subtable = lookup.follow(6 + index * 2)?;
            let extension = if self.is_positioning { 9 } else { 7 };
            if kind == extension {
                kind = subtable.u16(2)?;
                subtable = subtable.from(subtable.u32(4)?)?;
            }
            let (is_fine, looks_around) = if self.is_positioning {
                match kind {
                    1 => (true, false),
                    2 => (self.check_pairs(subtable)?, true),
                    3 => (!self.covers_space(subtable, 2)?, true),
                    // These are for marks, and none are among the characters that are shaped by words.
                    4..=6 => (true, false),
                    7 => (self.check_context(subtable)?, true),
                    8 => (self.check_chained_context(subtable)?, true),
                    _ => return None,
                }
            } else {
                match kind {
                    1..=3 => (!self.covers_space(subtable, 2)?, false),
                    4 => (self.check_ligatures(subtable)?, true),
                    5 => (self.check_context(subtable)?, true),
                    6 => (self.check_chained_context(subtable)?, true),
                    8 => (self.check_reverse_context(subtable)?, true),
                    _ => return None,
                }
            };
            if !is_fine || (looks_around && leaves_out_spaces) {
                return None;
            }
        }
        Some(())
    }

    fn covers_space(&self, table: Data<'_>, at: usize) -> Option<bool> {
        Some(table.follow(at)?.coverage(self.space)?.is_some())
    }

    fn check_pairs(&self, subtable: Data<'_>) -> Option<bool> {
        // Only then, the second glyph changes, and is not the first one of the next pair.
        if subtable.u16(6)? == 0 {
            return matches!(subtable.u16(0)?, 1 | 2).then_some(true);
        }
        if subtable.u16(0)? != 1 {
            return Some(false);
        }
        let size = 2 + 2 * (subtable.u16(4)?.count_ones() + subtable.u16(6)?.count_ones()) as usize;
        for set in 0..subtable.size(8)? {
            let set = subtable.follow(10 + set * 2)?;
            for pair in 0..set.size(0)? {
                if set.u16(2 + pair * size)? == self.space {
                    return Some(false);
                }
            }
        }
        Some(true)
    }

    fn check_ligatures(&self, subtable: Data<'_>) -> Option<bool> {
        if self.covers_space(subtable, 2)? {
            return Some(false);
        }
        for set in 0..subtable.size(4)? {
            let set = subtable.follow(6 + set * 2)?;
            for ligature in 0..set.size(0)? {
                let ligature = set.follow(2 + ligature * 2)?;
                for component in 0..ligature.size(2)?.saturating_sub(1) {
                    if ligature.u16(4 + component * 2)? == self.space {
                        return Some(false);
                    }
                }
            }
        }
        Some(true)
    }

    /// Reads numbers from `at` on, and says for each whether it stands for the space.
    fn read(table: Data<'_>, at: &mut usize, count: usize, space: u16) -> Option<Vec<bool>> {
        let numbers = (0..count)
            .map(|index| Some(table.u16(*at + index * 2)? == space))
            .collect();
        *at += count * 2;
        numbers
    }

    fn read_coverages(&self, table: Data<'_>, at: &mut usize, count: usize) -> Option<Vec<bool>> {
        let coverages = (0..count)
            .map(|index| self.covers_space(table, *at + index * 2))
            .collect();
        *at += count * 2;
        coverages
    }

    /// Adds the lookups that are used at places in a sequence.
    fn enqueue_nested(&mut self, table: Data<'_>, at: usize, count: usize) -> Option<()> {
        for index in 0..count {
            self.enqueue(table.size(at + index * 4 + 2)?);
        }
        Some(())
    }

    fn check_context(&mut self, subtable: Data<'_>) -> Option<bool> {
        let format = subtable.u16(0)?;
        if format == 3 {
            let mut at = 6;
            let input = self.read_coverages(subtable, &mut at, subtable.size(2)?)?;
            self.enqueue_nested(subtable, at, subtable.size(4)?)?;
            return Some(Self::is_sequence_fine(Vec::new(), input, Vec::new()));
        }
        let covered = subtable.follow(2)?.coverage(self.space)?;
        let (space, space_set, mut at) = match format {
            1 => (self.space, covered, 4),
            2 => {
                let class = subtable.class_by_offset(4, self.space)?;
                (class, covered.map(|_| class.into()), 6)
            },
            _ => return None,
        };
        let sets = subtable.size(at)?;
        at += 2;
        for index in 0..sets {
            if subtable.u16(at + index * 2)? == 0 {
                continue;
            }
            let set = subtable.follow(at + index * 2)?;
            for rule in 0..set.size(0)? {
                let rule = set.follow(2 + rule * 2)?;
                let mut at = 4;
                let mut input = vec![space_set == Some(index)];
                input.extend(Self::read(
                    rule,
                    &mut at,
                    rule.size(0)?.saturating_sub(1),
                    space,
                )?);
                self.enqueue_nested(rule, at, rule.size(2)?)?;
                if !Self::is_sequence_fine(Vec::new(), input, Vec::new()) {
                    return Some(false);
                }
            }
        }
        Some(true)
    }

    fn is_sequence_fine(backtrack: Vec<bool>, input: Vec<bool>, lookahead: Vec<bool>) -> bool {
        Sequence {
            backtrack,
            input,
            lookahead,
        }
        .stays_between_spaces()
    }

    fn check_chained_context(&mut self, subtable: Data<'_>) -> Option<bool> {
        let format = subtable.u16(0)?;
        if format == 3 {
            let mut at = 2;
            let mut parts = [Vec::new(), Vec::new(), Vec::new()];
            for part in &mut parts {
                let count = subtable.size(at)?;
                at += 2;
                *part = self.read_coverages(subtable, &mut at, count)?;
            }
            self.enqueue_nested(subtable, at + 2, subtable.size(at)?)?;
            let [backtrack, input, lookahead] = parts;
            return Some(Self::is_sequence_fine(backtrack, input, lookahead));
        }
        let covered = subtable.follow(2)?.coverage(self.space)?;
        let (spaces, space_set, mut at) = match format {
            1 => ([self.space; 3], covered, 4),
            2 => {
                let classes = [
                    subtable.class_by_offset(4, self.space)?,
                    subtable.class_by_offset(6, self.space)?,
                    subtable.class_by_offset(8, self.space)?,
                ];
                (classes, covered.map(|_| classes[1].into()), 10)
            },
            _ => return None,
        };
        let sets = subtable.size(at)?;
        at += 2;
        for index in 0..sets {
            if subtable.u16(at + index * 2)? == 0 {
                continue;
            }
            let set = subtable.follow(at + index * 2)?;
            for rule in 0..set.size(0)? {
                let rule = set.follow(2 + rule * 2)?;
                let mut at = 2;
                let backtrack = Self::read(rule, &mut at, rule.size(0)?, spaces[0])?;
                let count = rule.size(at)?.saturating_sub(1);
                at += 2;
                let mut input = vec![space_set == Some(index)];
                input.extend(Self::read(rule, &mut at, count, spaces[1])?);
                let count = rule.size(at)?;
                at += 2;
                let lookahead = Self::read(rule, &mut at, count, spaces[2])?;
                self.enqueue_nested(rule, at + 2, rule.size(at)?)?;
                if !Self::is_sequence_fine(backtrack, input, lookahead) {
                    return Some(false);
                }
            }
        }
        Some(true)
    }

    fn check_reverse_context(&self, subtable: Data<'_>) -> Option<bool> {
        if subtable.u16(0)? != 1 || self.covers_space(subtable, 2)? {
            return Some(false);
        }
        let mut at = 6;
        let backtrack = self.read_coverages(subtable, &mut at, subtable.size(4)?)?;
        let count = subtable.size(at)?;
        at += 2;
        let lookahead = self.read_coverages(subtable, &mut at, count)?;
        Some(Self::is_sequence_fine(backtrack, vec![false], lookahead))
    }
}

/// Whether the old table `kern` leaves the space alone if it is the second one of a pair. The shaper
/// gives each of the two a half of the kerning.
fn is_old_kerning_fine(table: Data<'_>, space: u16) -> Option<bool> {
    if table.u16(0)? != 0 {
        return Some(false);
    }
    let mut at = 4;
    for _ in 0..table.size(2)? {
        // Only horizontal kerning in the format 0, which is a list of pairs.
        if table.u16(at + 4)? & 0xFFF5 != 1 {
            return Some(false);
        }
        let count = table.size(at + 6)?;
        for pair in 0..count {
            if table.u16(at + 14 + pair * 6 + 2)? == space {
                return Some(false);
            }
        }
        // The length in the table is too small for many pairs.
        at += 14 + count * 6;
    }
    Some(true)
}

/// Whether a word looks the same in this font whatever comes before the space in front of it, and
/// after the one behind it. `extra_features` are those that are on besides the usual ones.
pub(crate) fn are_words_independent<'a>(
    table: impl Fn(&[u8; 4]) -> Option<&'a [u8]>,
    space: u16,
    script: &'static [u8; 4],
    extra_features: &[Tag],
) -> bool {
    let table = |tag| table(tag).map(Data);
    // Rules for Apple's own shaping.
    if [b"morx", b"mort", b"kerx", b"trak"]
        .into_iter()
        .any(|tag| table(tag).is_some())
    {
        return false;
    }
    let is_used = |tag: &[u8]| {
        DEFAULT_FEATURES.iter().any(|default| default[..] == *tag) ||
            extra_features
                .iter()
                .any(|extra| extra.to_be_bytes()[..] == *tag)
    };
    let check = || {
        let space_class = match table(b"GDEF") {
            Some(definitions) if definitions.u16(4)? != 0 => {
                definitions.class_by_offset(4, space)?
            },
            _ => 1,
        };
        if space_class == 3 {
            return None;
        }
        let mut has_kerning = false;
        for (tag, is_positioning) in [(b"GSUB", false), (b"GPOS", true)] {
            let Some(data) = table(tag) else {
                continue;
            };
            let has_own_kerning = Rules {
                table: data,
                is_positioning,
                space,
                script,
                space_class,
                queue: Vec::new(),
                is_queued: Vec::new(),
            }
            .check(&is_used)?;
            has_kerning = is_positioning && has_own_kerning;
        }
        match table(b"kern") {
            Some(kerning) if !has_kerning => is_old_kerning_fine(kerning, space),
            _ => Some(true),
        }
    };
    check().unwrap_or(false)
}
