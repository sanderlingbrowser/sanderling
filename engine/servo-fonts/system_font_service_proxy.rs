/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use fonts_traits::{
    FontTemplate, LowercaseFontFamilyName, SystemFontServiceMessage, SystemFontServiceProxySender,
};
use hashlink::LruCache;
use icu_locale_core::subtags::Language;
use log::debug;
use malloc_size_of_derive::MallocSizeOf;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use servo_base::generic_channel::{self, GenericSender};
use servo_base::id::PainterId;
use style::values::computed::font::{
    FamilyName, FontFamilyNameSyntax, GenericFontFamily, SingleFontFamily,
};
use webrender_api::units::Au;
use webrender_api::{
    FontInstanceFlags, FontInstanceKey, FontInstancePlatformOptions, FontKey, FontVariation,
};

use crate::font_context::FontCacheKey;
use crate::font_store::FontTemplates;
#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
use crate::{EmojiPresentationPreference, FallbackFontSelectionOptions};
use crate::{FontDescriptor, FontIdentifier, FontRef, FontTemplateRef, SkrifaFont};

const SYSTEM_FONT_CACHE_CAPACITY: usize = 256;
/// Sanderling: upper bounds for local proxy caches so long-lived content processes stay bounded.
const SYSTEM_FONT_FAMILY_CACHE_CAPACITY: usize = 4096;
const SYSTEM_FONT_INSTANCE_CACHE_CAPACITY: usize = 4096;
/// Sanderling: number of WebRender font and font instance keys fetched per batch IPC.
const PROXY_FONT_KEYS_BATCH_SIZE: usize = 40;

/// Sanderling: normalized family key matching [`SystemFontService::family_name_for_single_font_family`]
/// so quoted, unquoted, and differently cased names share one cached family entry.
#[derive(Clone, Debug, Eq, Hash, MallocSizeOf, PartialEq)]
enum FontFamilyCacheKey {
    Generic(#[ignore_malloc_size_of = "Copy enum with no heap allocation"] GenericFontFamily),
    Named(LowercaseFontFamilyName),
}

impl From<&SingleFontFamily> for FontFamilyCacheKey {
    fn from(family: &SingleFontFamily) -> Self {
        match family {
            SingleFontFamily::Generic(generic) => Self::Generic(*generic),
            SingleFontFamily::FamilyName(family_name) => {
                Self::Named(family_name.name.clone().into())
            },
        }
    }
}

/// Sanderling: cache key for [`SystemFontServiceProxy::get_system_font_instance`].
#[derive(Clone, Eq, Hash, MallocSizeOf, PartialEq)]
struct SystemFontInstanceCacheKey {
    painter_id: PainterId,
    identifier: FontIdentifier,
    size: Au,
    flags: FontInstanceFlags,
    options: FontInstancePlatformOptions,
    variations: Vec<FontVariation>,
}

/// Sanderling: locally prefetched WebRender key pools per [`PainterId`].
#[derive(Default, MallocSizeOf)]
struct CachedFontKeys {
    font_keys: Vec<FontKey>,
    font_instance_keys: Vec<FontInstanceKey>,
}

fn common_font_families() -> Vec<SingleFontFamily> {
    let named = |name: &str| {
        SingleFontFamily::FamilyName(FamilyName {
            name: name.into(),
            syntax: FontFamilyNameSyntax::Quoted,
        })
    };
    vec![
        SingleFontFamily::Generic(GenericFontFamily::None),
        SingleFontFamily::Generic(GenericFontFamily::SansSerif),
        SingleFontFamily::Generic(GenericFontFamily::Serif),
        SingleFontFamily::Generic(GenericFontFamily::Monospace),
        SingleFontFamily::Generic(GenericFontFamily::SystemUi),
        named("Arial"),
        named("Segoe UI"),
        named("Roboto"),
    ]
}

#[derive(MallocSizeOf)]
enum SkrifaFontCacheEntry {
    /// A cache entry exists for a particular [`FontIdentifier`], but the `skrifa::Font`
    /// for it could not be created. This typically means the font data is corrupted.
    CouldNotCreate,
    /// A cache entry exists for a [`SkrifaFont`], which may or may not be upgradeable
    /// if there are any surviving references to it elsewhere in Servo.
    Font(Weak<SkrifaFont>),
}

impl SkrifaFontCacheEntry {
    /// Returns `Some(Some(...))` when this entry can be converted into a non-weak [`SkrifaFont`]
    /// reference, `Some(None)` when the font entry represents a font that could not be created
    /// properly, and `None` when the entry is for a dropped [`SkrifaFont`].
    fn get(&self) -> Option<Option<Arc<SkrifaFont>>> {
        match self {
            Self::CouldNotCreate => Some(None),
            Self::Font(weak) => weak.upgrade().map(Some),
        }
    }

    fn is_stale(&self) -> bool {
        matches!(self, Self::Font(weak_font) if weak_font.strong_count() == 0)
    }
}

impl From<Option<&Arc<SkrifaFont>>> for SkrifaFontCacheEntry {
    fn from(maybe_font: Option<&Arc<SkrifaFont>>) -> Self {
        match maybe_font {
            Some(font) => Self::Font(Arc::downgrade(font)),
            None => Self::CouldNotCreate,
        }
    }
}

/// The public interface to the [`SystemFontService`], used by per-Document
/// `FontContext` instances.
#[derive(MallocSizeOf)]
pub struct SystemFontServiceProxy {
    sender: GenericSender<SystemFontServiceMessage>,
    /// Sanderling: caches full family [`FontTemplates`] so all descriptor matches for a family run
    /// locally with zero IPC after the first fetch (or initial common-family batch prefetch).
    family_templates: RwLock<FxHashMap<FontFamilyCacheKey, FontTemplates>>,
    #[ignore_malloc_size_of = "Does not own heap memory"]
    prefetched_common_families: Mutex<bool>,
    /// Sanderling: caches [`FontInstanceKey`]s for system fonts to eliminate repeat sync IPCs.
    system_font_instances: RwLock<FxHashMap<SystemFontInstanceCacheKey, FontInstanceKey>>,
    /// Sanderling: batch-allocated WebRender font and font instance keys per painter.
    cached_font_keys: Mutex<FxHashMap<PainterId, CachedFontKeys>>,
    system_font_cache: Mutex<LruCache<FontCacheKey, Option<FontRef>>>,
    skrifa_fonts: RwLock<HashMap<FontIdentifier, SkrifaFontCacheEntry>>,
    /// Sanderling: the answers of [`Self::font_with_character`], also for characters that no font
    /// has. Each takes about a millisecond to find, and text in a script has many of them.
    #[ignore_malloc_size_of = "Small"]
    fonts_with_characters: Mutex<HashMap<(char, bool, Language), Option<FontTemplate>>>,
}

impl SystemFontServiceProxy {
    pub fn new(sender: &SystemFontServiceProxySender) -> Arc<Self> {
        Self {
            sender: sender.0.clone(),
            family_templates: Default::default(),
            prefetched_common_families: Mutex::new(false),
            system_font_instances: Default::default(),
            cached_font_keys: Default::default(),
            system_font_cache: Mutex::new(LruCache::new(SYSTEM_FONT_CACHE_CAPACITY)),
            skrifa_fonts: Default::default(),
            fonts_with_characters: Default::default(),
        }
        .into()
    }

    pub fn exit(&self) {
        let (response_chan, response_port) = generic_channel::channel().unwrap();
        self.sender
            .send(SystemFontServiceMessage::Exit(response_chan))
            .expect("Couldn't send SystemFontService exit message");
        response_port
            .recv()
            .expect("Couldn't receive SystemFontService reply");
        self.family_templates.write().clear();
        self.system_font_instances.write().clear();
        self.cached_font_keys.lock().clear();
    }

    pub fn to_sender(&self) -> SystemFontServiceProxySender {
        SystemFontServiceProxySender(self.sender.clone())
    }

    pub fn get_system_font_instance(
        &self,
        identifier: FontIdentifier,
        size: Au,
        flags: FontInstanceFlags,
        options: FontInstancePlatformOptions,
        variations: Vec<FontVariation>,
        painter_id: PainterId,
    ) -> FontInstanceKey {
        let cache_key = SystemFontInstanceCacheKey {
            painter_id,
            identifier,
            size,
            flags,
            options,
            variations,
        };
        if let Some(&instance_key) = self.system_font_instances.read().get(&cache_key) {
            return instance_key;
        }

        let (response_chan, response_port) =
            generic_channel::channel().expect("failed to create IPC channel");
        self.sender
            .send(SystemFontServiceMessage::GetFontInstance(
                cache_key.painter_id,
                cache_key.identifier.clone(),
                cache_key.size,
                cache_key.flags,
                cache_key.options,
                cache_key.variations.clone(),
                response_chan,
            ))
            .expect("failed to send message to system font service");

        let instance_key = response_port.recv();
        if instance_key.is_err() {
            let font_thread_has_closed = self.sender.send(SystemFontServiceMessage::Ping).is_err();
            assert!(
                font_thread_has_closed,
                "Failed to receive a response from live font cache"
            );
            panic!("SystemFontService has already exited.");
        }
        let instance_key = instance_key.unwrap();

        let mut cache = self.system_font_instances.write();
        if cache.len() >= SYSTEM_FONT_INSTANCE_CACHE_CAPACITY {
            cache.clear();
        }
        cache.insert(cache_key, instance_key);
        instance_key
    }

    pub fn find_matching_font_templates(
        &self,
        descriptor_to_match: Option<&FontDescriptor>,
        family_descriptor: &SingleFontFamily,
    ) -> Vec<FontTemplateRef> {
        let family_key = FontFamilyCacheKey::from(family_descriptor);
        if let Some(templates) = self
            .family_templates
            .read()
            .get(&family_key)
            .map(|family| family.find_for_descriptor(descriptor_to_match))
        {
            return templates;
        }

        // Sanderling: on first lookup, fetch common system families together with the requested
        // family in one batch IPC so subsequent weight/style/family lookups stay process-local.
        let mut prefetched = self.prefetched_common_families.lock();
        if !*prefetched {
            let mut families = common_font_families();
            let mut keys: Vec<FontFamilyCacheKey> =
                families.iter().map(FontFamilyCacheKey::from).collect();
            if !keys.contains(&family_key) {
                families.push(family_descriptor.clone());
                keys.push(family_key.clone());
            }

            let (response_chan, response_port) =
                generic_channel::channel().expect("failed to create IPC channel");
            self.sender
                .send(SystemFontServiceMessage::GetFontTemplatesBatch(
                    families,
                    response_chan,
                ))
                .expect("failed to send message to system font service");

            let Ok(batch_templates) = response_port.recv() else {
                let font_thread_has_closed =
                    self.sender.send(SystemFontServiceMessage::Ping).is_err();
                assert!(
                    font_thread_has_closed,
                    "Failed to receive a response from live font cache"
                );
                panic!("SystemFontService has already exited.");
            };

            let mut cache = self.family_templates.write();
            for (key, templates) in keys.into_iter().zip(batch_templates) {
                let mut font_templates = FontTemplates::default();
                for template in templates {
                    font_templates.add_template(template);
                }
                cache.insert(key, font_templates);
            }
            *prefetched = true;
            return cache
                .get(&family_key)
                .map(|family| family.find_for_descriptor(descriptor_to_match))
                .unwrap_or_default();
        }
        drop(prefetched);

        // Re-check in case another thread populated the cache while waiting on initial prefetch.
        if let Some(templates) = self
            .family_templates
            .read()
            .get(&family_key)
            .map(|family| family.find_for_descriptor(descriptor_to_match))
        {
            return templates;
        }

        debug!(
            "SystemFontServiceProxy: cache miss for family_descriptor={:?}",
            family_descriptor
        );

        let (response_chan, response_port) =
            generic_channel::channel().expect("failed to create IPC channel");
        self.sender
            .send(SystemFontServiceMessage::GetFontTemplates(
                None,
                family_descriptor.clone(),
                response_chan,
            ))
            .expect("failed to send message to system font service");

        let Ok(templates) = response_port.recv() else {
            let font_thread_has_closed = self.sender.send(SystemFontServiceMessage::Ping).is_err();
            assert!(
                font_thread_has_closed,
                "Failed to receive a response from live font cache"
            );
            panic!("SystemFontService has already exited.");
        };

        let mut font_templates = FontTemplates::default();
        for template in templates {
            font_templates.add_template(template);
        }
        let matching = font_templates.find_for_descriptor(descriptor_to_match);

        let mut cache = self.family_templates.write();
        if cache.len() >= SYSTEM_FONT_FAMILY_CACHE_CAPACITY {
            cache.clear();
        }
        cache.insert(family_key, font_templates);

        matching
    }

    /// Sanderling: asks the system for a font with this character. The fallback families that Servo
    /// knows are those of a few Linux distributions, and others have different ones.
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    pub(crate) fn font_with_character(
        &self,
        options: &FallbackFontSelectionOptions,
    ) -> Option<FontTemplateRef> {
        let is_emoji = options.presentation_preference == EmojiPresentationPreference::Emoji;
        let key = (options.character, is_emoji, options.language);
        let known = self.fonts_with_characters.lock().get(&key).cloned();
        if let Some(answer) = known {
            return answer.map(FontTemplateRef::new);
        }

        let (sender, receiver) = generic_channel::channel()?;
        self.sender
            .send(SystemFontServiceMessage::GetFontWithCharacter(
                options.character,
                is_emoji,
                options.language.as_str().to_owned(),
                sender,
            ))
            .ok()?;
        let answer = receiver.recv().ok()?;

        let mut answers = self.fonts_with_characters.lock();
        if answers.len() > 10_000 {
            answers.clear();
        }
        answers.insert(key, answer.clone());
        answer.map(FontTemplateRef::new)
    }

    fn fetch_font_keys_batch(
        &self,
        painter_id: PainterId,
        font_key_count: usize,
        font_instance_key_count: usize,
    ) -> (Vec<FontKey>, Vec<FontInstanceKey>) {
        let (result_sender, result_receiver) =
            generic_channel::channel().expect("failed to create IPC channel");
        self.sender
            .send(SystemFontServiceMessage::GetFontKeysBatch(
                painter_id,
                font_key_count,
                font_instance_key_count,
                result_sender,
            ))
            .expect("failed to send message to system font service");
        result_receiver
            .recv()
            .expect("Failed to communicate with system font service.")
    }

    pub fn generate_font_key(&self, painter_id: PainterId) -> FontKey {
        let (needed_font_keys, needed_instance_keys) = {
            let mut cache = self.cached_font_keys.lock();
            let entry = cache.entry(painter_id).or_default();
            if let Some(key) = entry.font_keys.pop() {
                return key;
            }
            (
                PROXY_FONT_KEYS_BATCH_SIZE,
                PROXY_FONT_KEYS_BATCH_SIZE.saturating_sub(entry.font_instance_keys.len()),
            )
        };

        let (mut new_font_keys, mut new_instance_keys) =
            self.fetch_font_keys_batch(painter_id, needed_font_keys, needed_instance_keys);

        let mut cache = self.cached_font_keys.lock();
        let entry = cache.entry(painter_id).or_default();
        entry.font_keys.append(&mut new_font_keys);
        entry.font_instance_keys.append(&mut new_instance_keys);
        entry
            .font_keys
            .pop()
            .expect("SystemFontService returned an empty font key batch")
    }

    pub fn generate_font_instance_key(&self, painter_id: PainterId) -> FontInstanceKey {
        let (needed_font_keys, needed_instance_keys) = {
            let mut cache = self.cached_font_keys.lock();
            let entry = cache.entry(painter_id).or_default();
            if let Some(key) = entry.font_instance_keys.pop() {
                return key;
            }
            (
                PROXY_FONT_KEYS_BATCH_SIZE.saturating_sub(entry.font_keys.len()),
                PROXY_FONT_KEYS_BATCH_SIZE,
            )
        };

        let (mut new_font_keys, mut new_instance_keys) =
            self.fetch_font_keys_batch(painter_id, needed_font_keys, needed_instance_keys);

        let mut cache = self.cached_font_keys.lock();
        let entry = cache.entry(painter_id).or_default();
        entry.font_keys.append(&mut new_font_keys);
        entry.font_instance_keys.append(&mut new_instance_keys);
        entry
            .font_instance_keys
            .pop()
            .expect("SystemFontService returned an empty font instance key batch")
    }

    pub fn prefetch_font_keys_for_painter(&self, painter_id: PainterId) {
        let _ = self
            .sender
            .send(SystemFontServiceMessage::PrefetchFontKeys(painter_id));
    }

    pub fn skrifa_font(
        &self,
        font_identifier: &FontIdentifier,
        create_function: impl FnOnce() -> Option<Arc<SkrifaFont>>,
    ) -> Option<Arc<SkrifaFont>> {
        if let Some(font) = self
            .skrifa_fonts
            .read()
            .get(font_identifier)
            .and_then(SkrifaFontCacheEntry::get)
        {
            return font;
        }

        let mut cache = self.skrifa_fonts.write();
        if let Some(font) = cache
            .get(font_identifier)
            .and_then(SkrifaFontCacheEntry::get)
        {
            return font;
        }

        let font = create_function();
        cache.retain(|_, entry| !entry.is_stale());
        cache.insert(font_identifier.clone(), font.as_ref().into());
        font
    }

    pub(crate) fn system_font_cache(&self) -> &Mutex<LruCache<FontCacheKey, Option<FontRef>>> {
        &self.system_font_cache
    }
}
