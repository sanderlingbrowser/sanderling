/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::borrow::ToOwned;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::thread;

use app_units::Au;
use fonts_traits::local_fonts::LocalFontData;
use fonts_traits::{
    FontDescriptor, FontIdentifier, FontTemplate, FontTemplateRef, FontTemplateRefMethods,
    LocalFontIdentifier, LowercaseFontFamilyName, SystemFontServiceMessage, SystemFontServiceProxySender,
};
use malloc_size_of::MallocSizeOf as MallocSizeOfTrait;
use malloc_size_of_derive::MallocSizeOf;
use paint_api::CrossProcessPaintApi;
use profile_traits::mem::{
    ProcessReports, ProfilerChan, Report, ReportKind, ReportsChan, perform_memory_report,
};
use profile_traits::path;
use rustc_hash::FxHashMap;
use servo_base::generic_channel::{self, GenericReceiver};
use servo_base::id::PainterId;
use servo_config::pref;
use style::values::computed::font::{GenericFontFamily, SingleFontFamily};
use webrender_api::{
    FontInstanceFlags, FontInstanceKey, FontInstancePlatformOptions, FontKey, FontVariation,
};

use crate::font_store::FontStore;
use crate::platform::font_list::{
    default_system_generic_font_family, for_each_available_family, for_each_variation,
};

const FREE_FONT_KEYS_BATCH_SIZE: usize = 40;
const FREE_FONT_INSTANCE_KEYS_BATCH_SIZE: usize = 40;
/// Sanderling: upper bound on families fetched in a single [`SystemFontServiceMessage::GetFontTemplatesBatch`].
const MAX_FONT_TEMPLATES_BATCH_SIZE: usize = 64;

#[derive(Default, MallocSizeOf)]
struct ResolvedGenericFontFamilies {
    default: OnceCell<LowercaseFontFamilyName>,
    serif: OnceCell<LowercaseFontFamilyName>,
    sans_serif: OnceCell<LowercaseFontFamilyName>,
    monospace: OnceCell<LowercaseFontFamilyName>,
    fantasy: OnceCell<LowercaseFontFamilyName>,
    cursive: OnceCell<LowercaseFontFamilyName>,
    system_ui: OnceCell<LowercaseFontFamilyName>,
    math: OnceCell<LowercaseFontFamilyName>,
}

#[derive(Eq, Hash, MallocSizeOf, PartialEq)]
struct FontInstancesMapKey {
    font_key: FontKey,
    pt_size: Au,
    variations: Vec<FontVariation>,
    painter_id: PainterId,
    flags: FontInstanceFlags,
    options: FontInstancePlatformOptions,
}

/// The system font service. There is one of these for every Servo instance. This is a thread,
/// responsible for reading the list of system fonts, handling requests to match against
/// them, and ensuring that only one copy of system font data is loaded at a time.
#[derive(MallocSizeOf)]
pub struct SystemFontService {
    port: GenericReceiver<SystemFontServiceMessage>,
    local_families: FontStore,
    paint_api: CrossProcessPaintApi,
    // keys already have the IdNamespace for webrender
    webrender_fonts: HashMap<(FontIdentifier, PainterId), FontKey>,
    font_instances: HashMap<FontInstancesMapKey, FontInstanceKey>,
    generic_fonts: ResolvedGenericFontFamilies,

    /// Sanderling: the files of fonts that other processes use.
    #[ignore_malloc_size_of = "Not on the heap"]
    font_data: HashMap<LocalFontIdentifier, LocalFontData>,

    /// Sanderling: fonts that were offered for one character. They may not be in `local_families`.
    fonts_with_characters: HashSet<LocalFontIdentifier>,

    /// This is an optimization that allows the [`SystemFontService`] to send font data to
    /// `Paint` asynchronously for creating WebRender fonts, while immediately
    /// returning a font key for that data. Once the free keys are exhausted, the
    /// [`SystemFontService`] will fetch a new batch.
    /// TODO: We currently do not delete the free keys if a `WebView` is removed.
    free_font_keys: FxHashMap<PainterId, Vec<FontKey>>,

    /// This is an optimization that allows the [`SystemFontService`] to create WebRender font
    /// instances in `Paint` asynchronously, while immediately returning a font
    /// instance key for the instance. Once the free keys are exhausted, the
    /// [`SystemFontService`] will fetch a new batch.
    free_font_instance_keys: FxHashMap<PainterId, Vec<FontInstanceKey>>,
}

impl SystemFontService {
    pub fn spawn(
        paint_api: CrossProcessPaintApi,
        memory_profiler_sender: ProfilerChan,
    ) -> SystemFontServiceProxySender {
        let (sender, receiver) = generic_channel::channel().unwrap();
        let memory_reporter_sender = sender.clone();

        thread::Builder::new()
            .name("SystemFontService".to_owned())
            .spawn(move || {
                let mut cache = SystemFontService {
                    port: receiver,
                    local_families: Default::default(),
                    paint_api,
                    webrender_fonts: HashMap::new(),
                    font_instances: HashMap::new(),
                    generic_fonts: Default::default(),
                    font_data: HashMap::new(),
                    fonts_with_characters: HashSet::new(),
                    free_font_keys: Default::default(),
                    free_font_instance_keys: Default::default(),
                };

                cache.refresh_local_families();

                memory_profiler_sender.run_with_memory_reporting(
                    || cache.run(),
                    "system-fonts".to_owned(),
                    memory_reporter_sender,
                    SystemFontServiceMessage::CollectMemoryReport,
                );
            })
            .expect("Thread spawning failed");

        SystemFontServiceProxySender(sender)
    }

    fn run(&mut self) {
        loop {
            let msg = self.port.recv().unwrap();

            let _span = profile_traits::trace_span!("SystemFontServiceMessage").entered();
            match msg {
                SystemFontServiceMessage::GetFontTemplates(
                    font_descriptor,
                    font_family,
                    result_sender,
                ) => {
                    let _ =
                        result_sender.send(self.get_font_templates(font_descriptor, font_family));
                },
                SystemFontServiceMessage::GetFontTemplatesBatch(font_families, result_sender) => {
                    let templates = font_families
                        .into_iter()
                        .take(MAX_FONT_TEMPLATES_BATCH_SIZE)
                        .map(|font_family| self.get_font_templates(None, font_family))
                        .collect();
                    let _ = result_sender.send(templates);
                },
                SystemFontServiceMessage::GetFontInstance(
                    painter_id,
                    identifier,
                    pt_size,
                    flags,
                    options,
                    variations,
                    result,
                ) => {
                    let _ = result.send(self.get_font_instance(
                        painter_id, identifier, pt_size, flags, options, variations,
                    ));
                },
                SystemFontServiceMessage::GetFontKey(painter_id, result_sender) => {
                    self.fetch_font_keys_if_needed(painter_id);

                    let _ = result_sender.send(
                        self.free_font_keys
                            .get_mut(&painter_id)
                            .expect("We just filled the keys")
                            .pop()
                            .unwrap(),
                    );
                },
                SystemFontServiceMessage::GetFontInstanceKey(painter_id, result_sender) => {
                    self.fetch_font_keys_if_needed(painter_id);
                    let _ = result_sender.send(
                        self.free_font_instance_keys
                            .get_mut(&painter_id)
                            .expect("We just filled the keys")
                            .pop()
                            .unwrap(),
                    );
                },
                SystemFontServiceMessage::GetFontKeysBatch(
                    painter_id,
                    font_key_count,
                    font_instance_key_count,
                    result_sender,
                ) => {
                    // Sanderling: cap batch sizes so an untrusted process cannot force unbounded allocations.
                    let font_key_count = font_key_count.min(FREE_FONT_KEYS_BATCH_SIZE);
                    let font_instance_key_count =
                        font_instance_key_count.min(FREE_FONT_INSTANCE_KEYS_BATCH_SIZE);
                    let keys = self.take_font_keys_batch(
                        painter_id,
                        font_key_count,
                        font_instance_key_count,
                    );
                    let _ = result_sender.send(keys);
                },
                SystemFontServiceMessage::GetFontData(identifier, result_sender) => {
                    let _ = result_sender.send(self.get_font_data(identifier));
                },
                SystemFontServiceMessage::GetFontWithCharacter(
                    character,
                    is_emoji,
                    language,
                    result_sender,
                ) => {
                    let _ = result_sender.send(self.get_font_with_character(
                        character, is_emoji, &language,
                    ));
                },
                SystemFontServiceMessage::PrefetchFontKeys(painter_id) => {
                    self.fetch_font_keys_if_needed(painter_id);
                },
                SystemFontServiceMessage::CollectMemoryReport(report_sender) => {
                    self.collect_memory_report(report_sender);
                },
                SystemFontServiceMessage::Ping => (),
                SystemFontServiceMessage::Exit(result) => {
                    let _ = result.send(());
                    break;
                },
            }
        }
    }

    fn collect_memory_report(&self, report_sender: ReportsChan) {
        perform_memory_report(|ops| {
            let reports = vec![Report {
                path: path!["system-fonts"],
                kind: ReportKind::ExplicitSystemHeapSize,
                size: self.size_of(ops),
            }];
            report_sender.send(ProcessReports::new(reports));
        });
    }

    #[servo_tracing::instrument(skip_all)]
    fn fetch_font_keys_if_needed(&mut self, painter_id: PainterId) {
        let free_font_keys = self.free_font_keys.entry(painter_id).or_default();
        let free_font_instance_keys = self.free_font_instance_keys.entry(painter_id).or_default();
        if !free_font_keys.is_empty() && !free_font_instance_keys.is_empty() {
            return;
        }

        let (mut new_font_keys, mut new_font_instance_keys) = self.paint_api.fetch_font_keys(
            FREE_FONT_KEYS_BATCH_SIZE.saturating_sub(free_font_keys.len()),
            FREE_FONT_INSTANCE_KEYS_BATCH_SIZE.saturating_sub(free_font_instance_keys.len()),
            painter_id,
        );

        free_font_keys.append(&mut new_font_keys);
        free_font_instance_keys.append(&mut new_font_instance_keys);
    }

    /// Sanderling: hands out a batch of WebRender font and font instance keys to a content-process
    /// proxy, refilling from Paint only when our local pool cannot cover the request.
    #[servo_tracing::instrument(skip_all)]
    fn take_font_keys_batch(
        &mut self,
        painter_id: PainterId,
        font_key_count: usize,
        font_instance_key_count: usize,
    ) -> (Vec<FontKey>, Vec<FontInstanceKey>) {
        let free_font_keys = self.free_font_keys.entry(painter_id).or_default();
        let free_font_instance_keys = self.free_font_instance_keys.entry(painter_id).or_default();

        let missing_font_keys = font_key_count.saturating_sub(free_font_keys.len());
        let missing_instance_keys =
            font_instance_key_count.saturating_sub(free_font_instance_keys.len());
        if missing_font_keys > 0 || missing_instance_keys > 0 {
            let fetch_font_keys = if missing_font_keys > 0 {
                missing_font_keys + FREE_FONT_KEYS_BATCH_SIZE
            } else {
                0
            };
            let fetch_instance_keys = if missing_instance_keys > 0 {
                missing_instance_keys + FREE_FONT_INSTANCE_KEYS_BATCH_SIZE
            } else {
                0
            };
            let (mut new_font_keys, mut new_font_instance_keys) = self
                .paint_api
                .fetch_font_keys(fetch_font_keys, fetch_instance_keys, painter_id);
            free_font_keys.append(&mut new_font_keys);
            free_font_instance_keys.append(&mut new_font_instance_keys);
        }

        let font_keys_start = free_font_keys.len().saturating_sub(font_key_count);
        let font_keys = free_font_keys.drain(font_keys_start..).collect();
        let instance_keys_start = free_font_instance_keys
            .len()
            .saturating_sub(font_instance_key_count);
        let font_instance_keys = free_font_instance_keys
            .drain(instance_keys_start..)
            .collect();
        (font_keys, font_instance_keys)
    }

    #[servo_tracing::instrument(skip_all)]
    fn get_font_templates(
        &mut self,
        font_descriptor: Option<FontDescriptor>,
        font_family: SingleFontFamily,
    ) -> Vec<FontTemplate> {
        let templates = self.find_font_templates(font_descriptor.as_ref(), &font_family);
        templates
            .into_iter()
            .map(|template| template.borrow().clone())
            .collect()
    }

    /// Sanderling: only for fonts that the service has offered. The identifier can come from a page
    /// that has taken over its process, and on some systems it is a path.
    fn get_font_data(&mut self, identifier: LocalFontIdentifier) -> Option<LocalFontData> {
        if let Some(data) = self.font_data.get(&identifier) {
            return Some(data.clone());
        }
        let is_known = self.fonts_with_characters.contains(&identifier) || self.local_families.families.values().any(|family| {
            family.templates.iter().any(|template| {
                matches!(&*template.identifier(), FontIdentifier::Local(known) if *known == identifier)
            })
        });
        if !is_known {
            return None;
        }
        #[cfg(target_os = "windows")]
        let data = identifier.load()?;
        #[cfg(not(target_os = "windows"))]
        let data = LocalFontData {
            font: identifier.font_data_and_index()?,
            variations: vec![],
        };
        self.font_data.insert(identifier, data.clone());
        Some(data)
    }

    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    fn get_font_with_character(
        &mut self,
        character: char,
        is_emoji: bool,
        language: &str,
    ) -> Option<FontTemplate> {
        let template =
            crate::platform::font_list::font_with_character(character, is_emoji, language)?;
        if let FontIdentifier::Local(identifier) = &template.identifier {
            self.fonts_with_characters.insert(identifier.clone());
        }
        Some(template)
    }

    /// The other systems do not ask.
    #[cfg(not(all(target_os = "linux", not(target_env = "ohos"))))]
    fn get_font_with_character(&mut self, _: char, _: bool, _: &str) -> Option<FontTemplate> {
        None
    }

    #[servo_tracing::instrument(skip_all)]
    fn refresh_local_families(&mut self) {
        self.local_families.clear();
        for_each_available_family(|family_name| {
            self.local_families
                .families
                .entry(family_name.into())
                .or_default();
        });
    }

    #[servo_tracing::instrument(skip_all)]
    fn find_font_templates(
        &mut self,
        descriptor_to_match: Option<&FontDescriptor>,
        family: &SingleFontFamily,
    ) -> Vec<FontTemplateRef> {
        #[allow(unused_mut)]
        let mut family_name = self.family_name_for_single_font_family(family);
        // Sanderling: Linux has fonts of the same size in place of Arial and others.
        #[cfg(all(
            any(target_os = "linux", target_os = "freebsd"),
            not(target_env = "ohos")
        ))]
        if !self.local_families.families.contains_key(&family_name) &&
            let Some(replacement) = crate::platform::font_list::replacement(&family_name)
        {
            family_name = replacement;
        }
        // Sanderling: a font has several names on Windows, and only one of them is in the list.
        #[cfg(target_os = "windows")]
        if !self.local_families.families.contains_key(&family_name) &&
            let Some(name) = crate::platform::font_list::listed_name(&family_name)
        {
            family_name = name.into();
        }
        self.local_families
            .families
            .get_mut(&family_name)
            .map(|font_templates| {
                if font_templates.templates.is_empty() {
                    for_each_variation(&family_name, |font_template| {
                        font_templates.add_template(font_template);
                    });
                }

                font_templates.find_for_descriptor(descriptor_to_match)
            })
            .unwrap_or_default()
    }

    #[servo_tracing::instrument(skip_all)]
    fn get_font_instance(
        &mut self,
        painter_id: PainterId,
        identifier: FontIdentifier,
        pt_size: Au,
        flags: FontInstanceFlags,
        options: FontInstancePlatformOptions,
        variations: Vec<FontVariation>,
    ) -> FontInstanceKey {
        self.fetch_font_keys_if_needed(painter_id);

        let paint_api = &self.paint_api;
        let webrender_fonts = &mut self.webrender_fonts;

        let font_key = *webrender_fonts
            .entry((identifier.clone(), painter_id))
            .or_insert_with(|| {
                let font_key = self
                    .free_font_keys
                    .get_mut(&painter_id)
                    .expect("We just filled the keys")
                    .pop()
                    .unwrap();
                // Changed for Sanderling: the fonts of pages are not here. Nobody should ask for
                // one, but that must not end the browser. It has no letters then.
                if let FontIdentifier::Local(font) = identifier {
                    paint_api.add_system_font(font_key, font.native_font_handle());
                }
                font_key
            });

        let entry_key = FontInstancesMapKey {
            font_key,
            pt_size,
            variations: variations.clone(),
            painter_id,
            flags,
            options,
        };
        *self.font_instances.entry(entry_key).or_insert_with(|| {
            let font_instance_key = self
                .free_font_instance_keys
                .get_mut(&painter_id)
                .expect("We just filled the keys")
                .pop()
                .unwrap();
            paint_api.add_font_instance(
                font_instance_key,
                font_key,
                pt_size.to_f32_px(),
                flags,
                options,
                variations,
            );
            font_instance_key
        })
    }

    pub(crate) fn family_name_for_single_font_family(
        &mut self,
        family: &SingleFontFamily,
    ) -> LowercaseFontFamilyName {
        let generic = match family {
            SingleFontFamily::FamilyName(family_name) => return family_name.name.clone().into(),
            SingleFontFamily::Generic(generic) => generic,
        };

        let resolved_font = match generic {
            GenericFontFamily::None => &self.generic_fonts.default,
            GenericFontFamily::Serif => &self.generic_fonts.serif,
            GenericFontFamily::SansSerif => &self.generic_fonts.sans_serif,
            GenericFontFamily::Monospace => &self.generic_fonts.monospace,
            GenericFontFamily::Cursive => &self.generic_fonts.cursive,
            GenericFontFamily::Fantasy => &self.generic_fonts.fantasy,
            GenericFontFamily::SystemUi => &self.generic_fonts.system_ui,
            GenericFontFamily::Math => &self.generic_fonts.math,
        };

        resolved_font
            .get_or_init(|| {
                // First check whether the font is set in the preferences.
                let family_name = match generic {
                    GenericFontFamily::None => pref!(fonts_default),
                    GenericFontFamily::Serif => pref!(fonts_serif),
                    GenericFontFamily::SansSerif => pref!(fonts_sans_serif),
                    GenericFontFamily::Monospace => pref!(fonts_monospace),
                    _ => String::new(),
                };

                if !family_name.is_empty() {
                    return family_name.into();
                }

                // Otherwise ask the platform for the default family for the generic font.
                default_system_generic_font_family(*generic)
            })
            .clone()
    }
}
