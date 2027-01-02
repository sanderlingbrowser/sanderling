/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::{Arc, Mutex};

use app_units::Au;
use fonts::{
    FallbackFontSelectionOptions, FontContext, FontDescriptor, FontFamilyDescriptor,
    FontIdentifier, FontSearchScope, FontTemplateRefMethods, fallback_font_families,
};
use icu_locale_core::subtags::Language;
use net_traits::image_cache::FontResolver;
use resvg::usvg::{Font, FontFamily, FontStretch, FontStyle, fontdb};
use rustc_hash::FxHashMap;
use style::computed_values::font_optical_sizing::T as FontOpticalSizing;
use style::properties::longhands::font_variant_caps::computed_value::T as FontVariantCaps;
use style::values::computed::font::{
    FamilyName, FontFamilyNameSyntax, GenericFontFamily, SingleFontFamily,
};
use style::values::computed::{
    FontStyle as ServoFontStyle, FontSynthesis, FontWeight, FontWidth as ServoFontWidth,
};
use webrender_api::FontVariation;

/// The data of a font, and the number of the font in it.
type FontFile = (Arc<dyn AsRef<[u8]> + Send + Sync>, usize);

/// Sanderling: cap cached `usvg::Font` lookup entries per document.
const MAX_FONT_CACHE_ENTRIES: usize = 1024;

/// Sanderling: persistent `fontdb::Database` and font-lookup caches shared across `usvg` parses
/// so font binaries are parsed with `ttf-parser` once per face and repeated frames skip
/// `FontContext` locking and template matching.
struct SvgFontCache {
    /// Persistent append-only font database. Each loaded binary is owned via
    /// `fontdb::Source::Binary(Arc)`, so `(data_ptr, data_len)` remains valid and unique for the
    /// lifetime of this cache.
    database: Arc<fontdb::Database>,
    /// Maps `(data_ptr, data_len, face_index)` to the `fontdb::ID` inside `database`.
    loaded_faces: FxHashMap<(usize, usize, usize), fontdb::ID>,
    /// Cached font lookups (`usvg::Font` -> `(FontFile, fontdb::ID)` or `None`). Cleared while
    /// web fonts are loading so late-arriving `@font-face` fonts replace initial fallbacks.
    font_cache: FxHashMap<Font, Option<(FontFile, fontdb::ID)>>,
    /// The version of the web fonts that `font_cache` is for.
    web_fonts_version: usize,
    /// The fonts that are known for characters which the font of a text does not have.
    fallback_cache: FxHashMap<char, Vec<FontFile>>,
}

impl SvgFontCache {
    fn new() -> Self {
        Self {
            database: Arc::new(fontdb::Database::new()),
            loaded_faces: FxHashMap::default(),
            font_cache: FxHashMap::default(),
            web_fonts_version: 0,
            fallback_cache: FxHashMap::default(),
        }
    }

    /// Returns whether `*database` is empty or an earlier snapshot of `self.database`, so replacing
    /// `*database` with `self.database` preserves all `fontdb::ID`s already returned for this parse.
    fn can_use_persistent(&self, database: &Arc<fontdb::Database>) -> bool {
        Arc::ptr_eq(database, &self.database) ||
            database.is_empty() ||
            database.faces().all(|face| {
                matches!(&face.source, fontdb::Source::Binary(other) if {
                    let bytes = (**other).as_ref();
                    self.loaded_faces.get(&(
                        bytes.as_ptr() as usize,
                        bytes.len(),
                        face.index as usize,
                    )) == Some(&face.id)
                })
            })
    }

    fn id_in_persistent(
        &mut self,
        file: &FontFile,
        database: &mut Arc<fontdb::Database>,
    ) -> Result<Option<fontdb::ID>, ()> {
        if !self.can_use_persistent(database) {
            return Err(());
        }
        Ok(id_in_persistent_parts(
            &mut self.database,
            &mut self.loaded_faces,
            file,
            database,
        ))
    }
}

/// Sanderling: finds `file` in `persistent_db` (or parses and adds it once via `load_font_source`),
/// then ensures `*database` points to `persistent_db`.
fn id_in_persistent_parts(
    persistent_db: &mut Arc<fontdb::Database>,
    loaded_faces: &mut FxHashMap<(usize, usize, usize), fontdb::ID>,
    (data, index): &FontFile,
    database: &mut Arc<fontdb::Database>,
) -> Option<fontdb::ID> {
    let bytes = (**data).as_ref();
    let key = (bytes.as_ptr() as usize, bytes.len(), *index);
    let id = if let Some(&id) = loaded_faces.get(&key) {
        Some(id)
    } else {
        let ids = Arc::make_mut(persistent_db)
            .load_font_source(fontdb::Source::Binary(data.clone()));
        let mut matched = None;
        for &face_id in &ids {
            if let Some(info) = persistent_db.face(face_id) {
                let face_index = info.index as usize;
                loaded_faces.insert((bytes.as_ptr() as usize, bytes.len(), face_index), face_id);
                if face_index == *index {
                    matched = Some(face_id);
                }
            }
        }
        matched
    };
    if !Arc::ptr_eq(database, persistent_db) {
        *database = persistent_db.clone();
    }
    id
}

/// Fallback when a caller supplies an unrelated pre-populated `fontdb::Database`.
fn id_in_foreign_database(
    (data, index): &FontFile,
    database: &mut Arc<fontdb::Database>,
) -> Option<fontdb::ID> {
    let known = database.faces().find(|face| {
        face.index as usize == *index &&
            matches!(&face.source, fontdb::Source::Binary(other) if
                std::ptr::eq((**other).as_ref(), (**data).as_ref()))
    });
    if let Some(face) = known {
        return Some(face.id);
    }
    let ids = Arc::make_mut(database).load_font_source(fontdb::Source::Binary(data.clone()));
    ids.get(*index).copied()
}

/// Sanderling: which font this is, as long as it is in memory.
fn address(data: &(dyn AsRef<[u8]> + Send + Sync), index: usize) -> (usize, usize) {
    (data.as_ref().as_ptr() as usize, index)
}

/// Used to dynamically query fonts used in SVGs and insert them into the fontDB used when rasterizing.
#[derive(MallocSizeOf)]
pub struct SvgFontResolver {
    /// Sanderling: persistent `fontdb::Database` and font/fallback caches.
    #[ignore_malloc_size_of = "The fonts and fontdb are shared"]
    cache: Mutex<SvgFontCache>,
    /// Sanderling: what texts have asked for when they got a font of a family with several files for
    /// different characters. The other files have the characters that are missing in this one.
    #[ignore_malloc_size_of = "Small"]
    split_families: Mutex<FxHashMap<(usize, usize), (FontDescriptor, FontFamilyDescriptor)>>,
    #[conditional_malloc_size_of]
    context: Arc<FontContext>,
}

impl SvgFontResolver {
    pub(crate) fn new(context: Arc<FontContext>) -> Self {
        Self {
            cache: Mutex::new(SvgFontCache::new()),
            split_families: Mutex::new(FxHashMap::default()),
            context,
        }
    }

    /// Insert the font into the database.
    fn insert_into_database(
        &self,
        font: &Font,
        database: &mut Arc<fontdb::Database>,
    ) -> Option<fontdb::ID> {
        let web_fonts_loading = self.context.web_fonts_still_loading() != 0;
        {
            let mut cache = self.cache.lock().unwrap();
            // A web font that has arrived takes the place of what was shown until then.
            let version = self.context.web_fonts_version();
            if std::mem::replace(&mut cache.web_fonts_version, version) != version {
                cache.font_cache.clear();
            }
            if web_fonts_loading {
                cache.font_cache.clear();
            } else if let Some(cached) = cache.font_cache.get(font) {
                return match cached {
                    Some((file, id)) => {
                        if cache.can_use_persistent(database) {
                            if !Arc::ptr_eq(database, &cache.database) {
                                *database = cache.database.clone();
                            }
                            Some(*id)
                        } else {
                            let file = file.clone();
                            drop(cache);
                            id_in_foreign_database(&file, database)
                        }
                    },
                    None => None,
                };
            }
        }

        let font_descriptor = font_to_fontdescriptor(font);

        let families = font.families().iter().map(|family| {
            FontFamilyDescriptor::new(fontfamily_to_singlefontfamily(family), FontSearchScope::Any)
        });
        // Sanderling: without any of its fonts, text shows in the browser's own font. The drawing
        // library would leave it out.
        // It can't read some fonts of the system either, so others follow.
        let named = |name: &str| {
            SingleFontFamily::FamilyName(FamilyName {
                name: name.into(),
                syntax: FontFamilyNameSyntax::Quoted,
            })
        };
        let last_families = [
            SingleFontFamily::Generic(GenericFontFamily::None),
            named("Times New Roman"),
            SingleFontFamily::Generic(GenericFontFamily::SansSerif),
            named("Arial"),
        ]
        .into_iter()
        .chain(
            fallback_font_families(FallbackFontSelectionOptions::new(
                'a',
                None,
                Language::UNKNOWN,
            ))
            .into_iter()
            .map(named),
        )
        .map(|family| FontFamilyDescriptor::new(family, FontSearchScope::Local));
        for family_descriptor in families.chain(last_families) {
            let templates = self
                .context
                .matching_templates(&font_descriptor, &family_descriptor);
            let is_split = templates.len() > 1;
            // Sanderling: of several files for different characters, the one with the usual letters.
            let Some(font_template) = templates
                .iter()
                .find(|template| template.char_in_unicode_range('a'))
                .or(templates.first())
                .cloned()
            else {
                log::debug!(
                    "Cannot find matching font_template from font {font:?}, font-descriptor {font_descriptor:?}, family_descriptor: {family_descriptor:?}"
                );
                continue;
            };

            let Some(font_ref) = self.context.font(font_template, &font_descriptor) else {
                continue;
            };

            let Ok(data_and_index) = font_ref.font_data_and_index() else {
                log::warn!("Cannot read a font for a drawing: {family_descriptor:?}");
                continue;
            };
            // The drawing library needs outlines. The system can also draw letters without them.
            if matches!(*font_ref.identifier(), FontIdentifier::Local(_)) &&
                font_ref
                    .glyph_index('a')
                    .is_some_and(|glyph| !font_ref.has_outline(glyph))
            {
                log::warn!("A font for a drawing has no outlines: {family_descriptor:?}");
                continue;
            }
            let file: FontFile = (
                Arc::new(data_and_index.data.clone()),
                data_and_index.index as usize,
            );

            if is_split {
                self.split_families.lock().unwrap().insert(
                    address(&*file.0, file.1),
                    (font_descriptor.clone(), family_descriptor.clone()),
                );
            }
            let mut cache = self.cache.lock().unwrap();
            let id = match cache.id_in_persistent(&file, database) {
                Ok(Some(id)) => {
                    if !web_fonts_loading && self.context.web_fonts_still_loading() == 0 {
                        if cache.font_cache.len() >= MAX_FONT_CACHE_ENTRIES {
                            cache.font_cache.clear();
                        }
                        cache.font_cache.insert(font.clone(), Some((file, id)));
                    }
                    return Some(id);
                },
                Ok(None) => {
                    log::warn!("Cannot use a font for a drawing: {family_descriptor:?}");
                    continue;
                },
                Err(()) => {
                    drop(cache);
                    id_in_foreign_database(&file, database)
                },
            };
            if let Some(id) = id {
                return Some(id);
            }
        }

        if !web_fonts_loading && self.context.web_fonts_still_loading() == 0 {
            let mut cache = self.cache.lock().unwrap();
            if cache.font_cache.len() >= MAX_FONT_CACHE_ENTRIES {
                cache.font_cache.clear();
            }
            cache.font_cache.insert(font.clone(), None);
        }
        None
    }

    /// Sanderling: the font for this character that belongs to the same family as one of `others`.
    fn font_of_same_family(
        &self,
        character: char,
        others: &[fontdb::ID],
        database: &mut Arc<fontdb::Database>,
    ) -> Option<fontdb::ID> {
        let (descriptor, family) = others.iter().find_map(|id| {
            let face = database.face(*id)?;
            let fontdb::Source::Binary(data) = &face.source else {
                return None;
            };
            let address = address(&**data, face.index as usize);
            self.split_families.lock().unwrap().get(&address).cloned()
        })?;
        for template in self.context.matching_templates(&descriptor, &family) {
            if !template.char_in_unicode_range(character) {
                continue;
            }
            let Some(font) = self.context.font(template, &descriptor) else {
                continue;
            };
            if !font.has_glyph_for(character) {
                continue;
            }
            let Ok(data_and_index) = font.font_data_and_index() else {
                continue;
            };
            let file: FontFile = (
                Arc::new(data_and_index.data.clone()),
                data_and_index.index as usize,
            );
            let known = self.cache.lock().unwrap().id_in_persistent(&file, database);
            let id = known.unwrap_or_else(|()| id_in_foreign_database(&file, database));
            if id.is_some_and(|id| !others.contains(&id)) {
                return id;
            }
        }
        None
    }
}

fn font_to_fontdescriptor(font: &Font) -> FontDescriptor {
    let style = match font.style() {
        FontStyle::Normal => ServoFontStyle::normal(),
        FontStyle::Italic => ServoFontStyle::ITALIC,
        FontStyle::Oblique => ServoFontStyle::OBLIQUE,
    };

    let width = match font.stretch() {
        FontStretch::UltraCondensed => ServoFontWidth::ULTRA_CONDENSED,
        FontStretch::ExtraCondensed => ServoFontWidth::EXTRA_CONDENSED,
        FontStretch::Condensed => ServoFontWidth::CONDENSED,
        FontStretch::SemiCondensed => ServoFontWidth::SEMI_CONDENSED,
        FontStretch::Normal => ServoFontWidth::NORMAL,
        FontStretch::SemiExpanded => ServoFontWidth::SEMI_EXPANDED,
        FontStretch::Expanded => ServoFontWidth::EXPANDED,
        FontStretch::ExtraExpanded => ServoFontWidth::EXTRA_EXPANDED,
        FontStretch::UltraExpanded => ServoFontWidth::ULTRA_EXPANDED,
    };

    let variation_settings = font
        .variations()
        .iter()
        .map(|variation| FontVariation {
            tag: u32::from_be_bytes(variation.tag),
            value: variation.value,
        })
        .collect();

    FontDescriptor {
        weight: FontWeight::from_float(font.weight() as f32),
        width,
        style,
        variant: FontVariantCaps::Normal,
        pt_size: Au::from_px(16),
        variation_settings,
        synthesis_weight: FontSynthesis::Auto,
        optical_sizing: FontOpticalSizing::Auto,
        size_adjust: None,
    }
}

fn fallback_descriptor() -> FontDescriptor {
    FontDescriptor {
        weight: FontWeight::normal(),
        width: ServoFontWidth::hundred(),
        style: ServoFontStyle::normal(),
        variant: FontVariantCaps::Normal,
        pt_size: Au::from_px(16),
        variation_settings: vec![],
        synthesis_weight: FontSynthesis::Auto,
        optical_sizing: FontOpticalSizing::Auto,
        size_adjust: None,
    }
}

fn fontfamily_to_singlefontfamily(family: &FontFamily) -> SingleFontFamily {
    match family {
        FontFamily::Serif => SingleFontFamily::Generic(GenericFontFamily::Serif),
        FontFamily::SansSerif => SingleFontFamily::Generic(GenericFontFamily::SansSerif),
        FontFamily::Cursive => SingleFontFamily::Generic(GenericFontFamily::Cursive),
        FontFamily::Fantasy => SingleFontFamily::Generic(GenericFontFamily::Fantasy),
        FontFamily::Monospace => SingleFontFamily::Generic(GenericFontFamily::Monospace),
        FontFamily::Named(name) => SingleFontFamily::FamilyName(FamilyName {
            name: name.as_str().into(),
            syntax: FontFamilyNameSyntax::Quoted,
        }),
    }
}

impl FontResolver for SvgFontResolver {
    fn resolve(&self, font: &Font, database: &mut Arc<fontdb::Database>) -> Option<fontdb::ID> {
        self.insert_into_database(font, database)
    }

    fn resolve_fallback(
        &self,
        character: char,
        excluded: &[fontdb::ID],
        database: &mut Arc<fontdb::Database>,
    ) -> Option<fontdb::ID> {
        if let Some(id) = self.font_of_same_family(character, excluded, database) {
            return Some(id);
        }
        {
            let mut cache = self.cache.lock().unwrap();
            if cache.can_use_persistent(database) {
                let SvgFontCache {
                    database: persistent_db,
                    loaded_faces,
                    fallback_cache,
                    ..
                } = &mut *cache;
                if let Some(files) = fallback_cache.get(&character) {
                    for file in files {
                        if let Some(id) =
                            id_in_persistent_parts(persistent_db, loaded_faces, file, database) &&
                            !excluded.contains(&id)
                        {
                            return Some(id);
                        }
                    }
                }
            } else {
                let files = cache
                    .fallback_cache
                    .get(&character)
                    .cloned()
                    .unwrap_or_default();
                drop(cache);
                for file in &files {
                    if let Some(id) = id_in_foreign_database(file, database) &&
                        !excluded.contains(&id)
                    {
                        return Some(id);
                    }
                }
            }
        }
        let fallback_options =
            FallbackFontSelectionOptions::new(character, None, Language::UNKNOWN);

        for family in fallback_font_families(fallback_options) {
            let family = FontFamilyDescriptor::new(
                SingleFontFamily::FamilyName(FamilyName {
                    name: family.into(),
                    syntax: FontFamilyNameSyntax::Quoted,
                }),
                FontSearchScope::Any,
            );
            let fallback_descriptor = fallback_descriptor();

            let font_templates = self
                .context
                .matching_templates(&fallback_descriptor, &family);

            for font_template in font_templates {
                let Some(font_ref) = self.context.font(font_template, &fallback_descriptor) else {
                    continue;
                };
                if !font_ref.has_glyph_for(character) {
                    continue;
                }

                let Ok(data_and_index) = font_ref.font_data_and_index() else {
                    continue;
                };

                let file: FontFile = (
                    Arc::new(data_and_index.data.clone()),
                    data_and_index.index as usize,
                );
                let mut cache = self.cache.lock().unwrap();
                match cache.id_in_persistent(&file, database) {
                    Ok(Some(id)) if !excluded.contains(&id) => {
                        cache.fallback_cache.entry(character).or_default().push(file);
                        return Some(id);
                    },
                    Ok(_) => continue,
                    Err(()) => {
                        drop(cache);
                        let Some(id) = id_in_foreign_database(&file, database) else {
                            continue;
                        };
                        if excluded.contains(&id) {
                            continue;
                        }
                        self.cache
                            .lock()
                            .unwrap()
                            .fallback_cache
                            .entry(character)
                            .or_default()
                            .push(file);
                        return Some(id);
                    },
                }
            }
        }
        None
    }
}
