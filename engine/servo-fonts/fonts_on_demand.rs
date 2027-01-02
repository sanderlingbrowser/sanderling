/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: loads the fonts of `@font-face` rules, and those that scripts add to
//! `document.fonts`, only when there is text for them.
//!
//! Stylesheets often name dozens of fonts, one for each weight and alphabet, of which a page uses a
//! few. Loading all of them took more time than the text itself. The specification leaves this to
//! the browser: <https://drafts.csswg.org/css-fonts/#font-face-loading>.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fonts_traits::{
    CSSFontFaceDescriptors, FontDescriptor, FontFaceRuleInfo, FontIdentifier, FontTemplate,
    FontTemplateDescriptor, FontTemplateRef, FontTemplateRefMethods, LowercaseFontFamilyName,
};
use malloc_size_of_derive::MallocSizeOf;
use parking_lot::{Mutex, RwLock};
use servo_arc::Arc as ServoArc;
use servo_url::ServoUrl;
use style::computed_values::font_optical_sizing::T as FontOpticalSizing;
use style::computed_values::font_variant_caps::T as FontVariantCaps;
use style::font_face::Source;
use style::values::computed::{Au, FontStyle, FontSynthesis, FontWeight, FontWidth};

type StartLoading = Box<dyn FnOnce() + Send>;

/// The font of one `@font-face` rule. It stays here while it loads and afterwards, so that no other
/// font of the family looks like the best one meanwhile.
pub(crate) struct FontOnDemand {
    /// Not a font yet, only what the rule says about it.
    pub(crate) template: FontTemplateRef,
    rule: ServoArc<FontFaceRuleInfo>,
    urls: Vec<ServoUrl>,
    /// `None` once it has been called.
    start_loading: Mutex<Option<StartLoading>>,
    has_arrived: AtomicBool,
}

/// How far loading the font of a `@font-face` rule has come.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontOfRuleState {
    /// There was no text for it yet.
    Unloaded,
    Loading,
    Loaded,
    Failed,
}

#[derive(Default)]
struct Families {
    fonts: HashMap<LowercaseFontFamilyName, Vec<Arc<FontOnDemand>>>,
    /// All families that text has asked for, whether there are fonts for them or not.
    used: HashSet<LowercaseFontFamilyName>,
}

#[derive(Default, MallocSizeOf)]
pub(crate) struct FontsOnDemand {
    #[ignore_malloc_size_of = "Small"]
    families: RwLock<Families>,
}

fn family_name(rule: &FontFaceRuleInfo) -> Option<LowercaseFontFamilyName> {
    let family = rule.descriptors.font_family.as_ref()?;
    Some(family.name.clone().into())
}

/// Not a font, only what the rule says about it.
fn template_of_rule(rule: &ServoArc<FontFaceRuleInfo>) -> FontTemplateRef {
    let mut descriptor = FontTemplateDescriptor::default();
    descriptor.override_values_with_css_font_template_descriptors(&CSSFontFaceDescriptors::from(
        &rule.descriptors,
    ));
    // Nothing is ever loaded with this identifier.
    let identifier =
        FontIdentifier::Web(ServoUrl::parse("about:blank").expect("This is a valid address"));
    FontTemplateRef::new(FontTemplate::new(
        identifier,
        descriptor,
        Some(rule.clone()),
    ))
}

/// How badly the font of a rule fits text of this weight, width and style. The rule must have a
/// family name.
pub fn distance_of_font_face_rule(
    rule: &ServoArc<FontFaceRuleInfo>,
    weight: FontWeight,
    width: FontWidth,
    style: FontStyle,
) -> f32 {
    template_of_rule(rule).descriptor_distance(&FontDescriptor {
        weight,
        width,
        style,
        variant: FontVariantCaps::Normal,
        pt_size: Au::from_f32_px(16.0),
        variation_settings: vec![],
        synthesis_weight: FontSynthesis::Auto,
        optical_sizing: FontOpticalSizing::Auto,
        size_adjust: None,
    })
}

impl FontsOnDemand {
    /// Adds the font of a new rule. Returns whether there has been text in this family already.
    pub(crate) fn add(
        &self,
        rule: &ServoArc<FontFaceRuleInfo>,
        start_loading: StartLoading,
    ) -> bool {
        let (Some(family_name), Some(sources)) = (family_name(rule), &rule.descriptors.src) else {
            return false;
        };
        let urls: Vec<ServoUrl> = sources
            .0
            .iter()
            .filter_map(|source| match source {
                Source::Url(source) => source.url.url().cloned().map(ServoUrl::from),
                Source::Local(_) => None,
            })
            .collect();
        let mut families = self.families.write();
        let is_used = families.used.contains(&family_name);
        families
            .fonts
            .entry(family_name)
            .or_default()
            .push(Arc::new(FontOnDemand {
                template: template_of_rule(rule),
                rule: rule.clone(),
                urls,
                start_loading: Mutex::new(Some(start_loading)),
                has_arrived: Default::default(),
            }));
        is_used
    }

    /// Forgets the font of a rule that was removed, or that could not be loaded.
    pub(crate) fn remove(&self, rule: &ServoArc<FontFaceRuleInfo>) {
        let Some(family_name) = family_name(rule) else {
            return;
        };
        let mut families = self.families.write();
        if let Some(fonts) = families.fonts.get_mut(&family_name) {
            fonts.retain(|font| !ServoArc::ptr_eq(&font.rule, rule));
            if fonts.is_empty() {
                families.fonts.remove(&family_name);
            }
        }
    }

    pub(crate) fn has_family(&self, family_name: &LowercaseFontFamilyName) -> bool {
        self.families.read().fonts.contains_key(family_name)
    }

    pub(crate) fn for_rule(&self, rule: &ServoArc<FontFaceRuleInfo>) -> Option<Arc<FontOnDemand>> {
        let families = self.families.read();
        let fonts = families.fonts.get(&family_name(rule)?)?;
        fonts
            .iter()
            .find(|font| ServoArc::ptr_eq(&font.rule, rule))
            .cloned()
    }

    /// Remembers that the font of this rule can be used now.
    pub(crate) fn set_arrived(&self, rule: &ServoArc<FontFaceRuleInfo>) {
        if let Some(font) = self.for_rule(rule) {
            font.has_arrived.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn state(&self, rule: &ServoArc<FontFaceRuleInfo>) -> FontOfRuleState {
        match self.for_rule(rule) {
            None => FontOfRuleState::Failed,
            Some(font) if font.has_arrived.load(Ordering::Relaxed) => FontOfRuleState::Loaded,
            Some(font) if font.start_loading.lock().is_some() => FontOfRuleState::Unloaded,
            Some(_) => FontOfRuleState::Loading,
        }
    }

    /// The fonts of the family that match the descriptor best, all equally well.
    pub(crate) fn matching(
        &self,
        family_name: &LowercaseFontFamilyName,
        descriptor: &FontDescriptor,
    ) -> Vec<Arc<FontOnDemand>> {
        if !self.families.read().used.contains(family_name) {
            self.families.write().used.insert(family_name.clone());
        }
        let families = self.families.read();
        let mut best = vec![];
        let mut best_distance = f32::MAX;
        for font in families.fonts.get(family_name).into_iter().flatten() {
            let distance = font.template.descriptor_distance(descriptor);
            if distance < best_distance {
                best.clear();
                best_distance = distance;
            }
            if distance == best_distance {
                best.push(font.clone());
            }
        }
        best
    }

    /// Starts to load a font, if that has not happened yet.
    pub(crate) fn load(&self, font: &FontOnDemand) {
        let Some(start_loading) = font.start_loading.lock().take() else {
            return;
        };
        // One file is often used for several weights. It is fetched once for all rules that begin to
        // load at the same time.
        let same_file: Vec<StartLoading> = family_name(&font.rule)
            .and_then(|family_name| self.families.read().fonts.get(&family_name).cloned())
            .into_iter()
            .flatten()
            .filter(|other| other.urls.iter().any(|url| font.urls.contains(url)))
            .filter_map(|other| other.start_loading.lock().take())
            .collect();
        start_loading();
        for start_loading in same_file {
            start_loading();
        }
    }
}
