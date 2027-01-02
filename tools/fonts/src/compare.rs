//! Whether our numbers for the fonts of this computer are those of DirectWrite.
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

use dwrote::*;
use harfrust::font::Variation;
use skrifa::{Font as Ours, font::Blob};

use crate::design::{self, DesignMetrics};

#[derive(Default)]
struct Count {
    all: usize,
    wrong: usize,
    examples: Vec<String>,
}

#[derive(Default)]
struct Counts(BTreeMap<&'static str, Count>);

impl Counts {
    fn note(&mut self, what: &'static str, is_right: bool, example: impl FnOnce() -> String) {
        let count = self.0.entry(what).or_default();
        count.all += 1;
        if !is_right {
            count.wrong += 1;
            let example = example();
            let font = example.split(':').next().unwrap();
            if count.examples.len() < 40
                && count
                    .examples
                    .iter()
                    .filter(|other| other.starts_with(font))
                    .count()
                    < 2
            {
                count.examples.push(example);
            }
        }
    }
}

fn theirs(face: &FontFace) -> DesignMetrics {
    let it = face.metrics().metrics0();
    DesignMetrics {
        units_per_em: it.designUnitsPerEm.into(),
        ascent: it.ascent.into(),
        descent: it.descent.into(),
        line_gap: it.lineGap.into(),
        x_height: it.xHeight.into(),
        underline_position: it.underlinePosition.into(),
        underline_thickness: it.underlineThickness.into(),
        strikethrough_position: it.strikethroughPosition.into(),
        strikethrough_thickness: it.strikethroughThickness.into(),
    }
}

fn compare(name: &str, face: &FontFace, ours: &Ours, counts: &mut Counts) {
    let (a, b) = (theirs(face), DesignMetrics::of(ours));
    counts.note(
        "lines",
        (a.ascent, a.descent, a.line_gap) == (b.ascent, b.descent, b.line_gap),
        || format!("{name}: {a:?}, ours {b:?}, {}", raw(ours)),
    );
    counts.note("x height", a.x_height == b.x_height, || {
        format!("{name}: {} ours {}", a.x_height, b.x_height)
    });
    counts.note(
        "underline",
        (a.underline_position, a.underline_thickness)
            == (b.underline_position, b.underline_thickness),
        || format!("{name}: {a:?}, ours {b:?}"),
    );
    counts.note(
        "strikethrough",
        (a.strikethrough_position, a.strikethrough_thickness)
            == (b.strikethrough_position, b.strikethrough_thickness),
        || format!("{name}: {a:?}, ours {b:?}"),
    );
    counts.note("units", a.units_per_em == b.units_per_em, || {
        format!("{name}: {} {}", a.units_per_em, b.units_per_em)
    });

    let characters: Vec<char> = (0u32..0x3000)
        .chain(0x4e00..0x4f00)
        .chain(0xf000..0xf100)
        .chain(0xfb00..0xfb10)
        .chain(0x1f600..0x1f650)
        .filter_map(char::from_u32)
        .collect();
    let glyphs = face
        .glyph_indices(&characters.iter().map(|c| *c as u32).collect::<Vec<_>>())
        .unwrap();
    for (character, glyph) in characters.iter().zip(&glyphs) {
        let our = design::glyph_index(ours, *character).unwrap_or(0);
        counts.note("characters", our == u32::from(*glyph), || {
            format!("{name}: U+{:04X} {glyph} ours {our}", *character as u32)
        });
    }
    let glyphs: Vec<u16> = (0..face.get_glyph_count().min(1500)).collect();
    let bold = face.create_font_face_with_simulations(DWRITE_FONT_SIMULATIONS_BOLD);
    let bold = bold.design_glyph_metrics(&glyphs, false).unwrap();
    for ((glyph, a), bold) in glyphs
        .iter()
        .zip(face.design_glyph_metrics(&glyphs, false).unwrap())
        .zip(bold)
    {
        let our = design::advance(ours, (*glyph).into());
        counts.note("advances", our == Some(a.advanceWidth as i32), || {
            format!("{name}: glyph {glyph} {} ours {our:?}", a.advanceWidth)
        });
        let their = [
            a.leftSideBearing,
            a.verticalOriginY + a.bottomSideBearing - a.advanceHeight as i32,
            a.advanceWidth as i32 - a.leftSideBearing - a.rightSideBearing,
            a.advanceHeight as i32 - a.topSideBearing - a.bottomSideBearing,
        ];
        let our = design::bounds(ours, (*glyph).into());
        let is_near = our.is_some_and(|our| {
            (their[2] == 0 && our[2] == 0.0)
                || their
                    .iter()
                    .zip(our)
                    .all(|(a, b)| (*a as f32 - b).abs() <= 1.0)
        });
        counts.note("bounds within a unit", is_near, || {
            format!("{name}: glyph {glyph} {their:?} ours {our:?}")
        });
        // Variable fonts have their own bold, and the simulated face has lost its variations.
        if ours.axes().iter().next().is_some() {
            continue;
        }
        let our = a.advanceWidth as i32 + design::bold_strength(ours, (*glyph).into());
        counts.note("bold advances", our == bold.advanceWidth as i32, || {
            format!(
                "{name}: glyph {glyph} {} bold {} ours {our}",
                a.advanceWidth, bold.advanceWidth
            )
        });
    }
}

fn raw(font: &Ours) -> String {
    use read_fonts::TableProvider;
    let tables = font.tables();
    let hhea = tables.hhea().map(|t| {
        (
            t.ascender().to_i16(),
            t.descender().to_i16(),
            t.line_gap().to_i16(),
        )
    });
    let os2 = tables.os2().map(|t| {
        (
            t.version(),
            t.fs_selection().bits(),
            t.s_typo_ascender(),
            t.s_typo_descender(),
            t.s_typo_line_gap(),
            t.us_win_ascent(),
            t.us_win_descent(),
        )
    });
    format!("hhea {hhea:?} os2 {os2:?}")
}

pub fn all() {
    let mut counts = Counts::default();
    let mut seen = HashSet::new();
    let mut a_font = None;
    for family in FontCollection::system().families_iter() {
        for i in 0..family.get_font_count() {
            let font = family.font(i).unwrap();
            if font.simulations() as u32 != 0 {
                continue;
            }
            let face = font.create_font_face();
            let path = face.files().unwrap()[0].font_file_path().unwrap();
            let index = face.get_index();
            let name = format!("{} {}", family.family_name().unwrap(), font.face_name());
            let data = std::fs::read(&path).unwrap();
            let Some(ours) = Ours::new(Blob::Shared(Arc::new(data.clone())), index) else {
                counts.note("opens", false, || name.clone());
                continue;
            };
            let variations = face.variations().unwrap_or_default();
            if !variations.is_empty() {
                counts.note("variable", true, String::new);
                let settings = |values: &[DWRITE_FONT_AXIS_VALUE]| {
                    let values = values.iter().map(|v| Variation {
                        tag: skrifa::Tag::from_u32(v.axisTag.swap_bytes()),
                        value: v.value,
                    });
                    ours.instance_builder()
                        .variations(values.collect::<Vec<_>>())
                        .build()
                };
                compare(&name, &face, &settings(&variations), &mut counts);
                let others: Vec<_> = variations
                    .iter()
                    .map(|v| DWRITE_FONT_AXIS_VALUE {
                        axisTag: v.axisTag,
                        value: v.value * 1.13,
                    })
                    .collect();
                if let Some(other) = face.create_font_face_with_variations(0, &others) {
                    let used = other.variations().unwrap();
                    let text = |v: &[DWRITE_FONT_AXIS_VALUE]| {
                        v.iter()
                            .map(|v| format!("{:x} {}", v.axisTag, v.value))
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    if name.contains("Banner") {
                        println!("{name} asked {} got {}", text(&others), text(&used));
                    }
                    compare(
                        &format!("{name} moved"),
                        &other,
                        &settings(&others),
                        &mut counts,
                    );
                }
            } else if seen.insert((path.clone(), index)) {
                compare(&name, &face, &ours, &mut counts);
            }
            if name == "Arial Regular" {
                a_font = Some(data)
            }
        }
    }
    for (what, count) in &counts.0 {
        println!("{what}: {} of {} differ", count.wrong, count.all);
        for example in &count.examples {
            println!("    {example}");
        }
    }

    // Which tables a font has to have.
    let data = a_font.unwrap();
    let tables = u16::from_be_bytes([data[4], data[5]]) as usize;
    for i in 0..tables {
        let at = 12 + 16 * i;
        let tag = String::from_utf8_lossy(&data[at..at + 4]).into_owned();
        let mut data = data.clone();
        data[at + 3] = b'~';
        let ours = Ours::new(Blob::Shared(Arc::new(data.clone())), 0).is_some();
        let theirs = FontFile::new_from_buffer(Arc::new(data))
            .and_then(|file| file.create_face(0, 0).ok())
            .is_some();
        println!("without {tag}: DirectWrite opens it {theirs}, we {ours}");
    }
}
