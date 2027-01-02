/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use script_bindings::reflector::reflect_dom_object;
use style::font_face::DescriptorId;

use crate::dom::GlobalScope;
use crate::dom::bindings::codegen::Bindings::CSSFontFaceDescriptorsBinding::CSSFontFaceDescriptorsMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::css::cssfontfacerule::CSSFontFaceRule;
use crate::dom::css::cssstyledeclaration::CSSStyleDeclaration;
use crate::dom::cssstyledeclaration::{CSSModificationAccess, CSSStyleOwner};

#[dom_struct]
pub(crate) struct CSSFontFaceDescriptors {
    style_declaration: CSSStyleDeclaration,
    font_face_rule: Dom<CSSFontFaceRule>,
}

impl CSSFontFaceDescriptors {
    pub(crate) fn new_inherited(font_face_rule: &CSSFontFaceRule) -> CSSFontFaceDescriptors {
        CSSFontFaceDescriptors {
            // The descriptors are in the rule: all methods that use them ask for this type.
            style_declaration: CSSStyleDeclaration::new_inherited(
                CSSStyleOwner::Null,
                None,
                CSSModificationAccess::Readonly,
            ),
            font_face_rule: Dom::from_ref(font_face_rule),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        font_face_rule: &CSSFontFaceRule,
    ) -> DomRoot<CSSFontFaceDescriptors> {
        reflect_dom_object(
            cx,
            Box::new(CSSFontFaceDescriptors::new_inherited(font_face_rule)),
            global,
        )
    }

    /// <https://drafts.csswg.org/cssom/#dom-cssstyledeclaration-getpropertyvalue>
    pub(crate) fn get_property_value(&self, property: &str) -> DOMString {
        let Ok(descriptor_id) = DescriptorId::from_ident(property) else {
            return Default::default();
        };
        self.font_face_rule.get_descriptor(descriptor_id)
    }

    /// Sanderling: sets a descriptor, or takes it away if `value` is empty. Values that are not
    /// valid change nothing.
    pub(crate) fn set_property_value(&self, no_gc: &NoGC, property: &str, value: &str) {
        if let Ok(descriptor_id) = DescriptorId::from_ident(property) {
            self.font_face_rule
                .set_descriptor(no_gc, descriptor_id, value);
        }
    }

    pub(crate) fn rule(&self) -> &CSSFontFaceRule {
        &self.font_face_rule
    }
}

/// Attributes in camel case and with dashes, and the descriptor that both are for.
macro_rules! descriptors(
    ( $([$getter:ident, $setter:ident, $descriptor:ident],)* ) => (
        $(
            /// <https://drafts.csswg.org/css-fonts/#cssfontfacedescriptors>
            fn $getter(&self) -> DOMString {
                self.font_face_rule.get_descriptor(DescriptorId::$descriptor)
            }
            /// <https://drafts.csswg.org/css-fonts/#cssfontfacedescriptors>
            fn $setter(&self, cx: &mut JSContext, value: DOMString) {
                self.font_face_rule
                    .set_descriptor(cx.no_gc(), DescriptorId::$descriptor, &value.str());
            }
        )*
    );
);

impl CSSFontFaceDescriptorsMethods<crate::DomTypeHolder> for CSSFontFaceDescriptors {
    descriptors!(
        [Src, SetSrc, Src],
        [FontFamily, SetFontFamily, FontFamily],
        [Font_family, SetFont_family, FontFamily],
        [FontStyle, SetFontStyle, FontStyle],
        [Font_style, SetFont_style, FontStyle],
        [FontWeight, SetFontWeight, FontWeight],
        [Font_weight, SetFont_weight, FontWeight],
        [FontStretch, SetFontStretch, FontWidth],
        [Font_stretch, SetFont_stretch, FontWidth],
        [FontWidth, SetFontWidth, FontWidth],
        [Font_width, SetFont_width, FontWidth],
        [SizeAdjust, SetSizeAdjust, SizeAdjust],
        [Size_adjust, SetSize_adjust, SizeAdjust],
        [UnicodeRange, SetUnicodeRange, UnicodeRange],
        [Unicode_range, SetUnicode_range, UnicodeRange],
        [FontFeatureSettings, SetFontFeatureSettings, FontFeatureSettings],
        [Font_feature_settings, SetFont_feature_settings, FontFeatureSettings],
        [FontVariationSettings, SetFontVariationSettings, FontVariationSettings],
        [Font_variation_settings, SetFont_variation_settings, FontVariationSettings],
        [FontDisplay, SetFontDisplay, FontDisplay],
        [Font_display, SetFont_display, FontDisplay],
        [FontLanguageOverride, SetFontLanguageOverride, FontLanguageOverride],
        [Font_language_override, SetFont_language_override, FontLanguageOverride],
        [AscentOverride, SetAscentOverride, AscentOverride],
        [Ascent_override, SetAscent_override, AscentOverride],
        [DescentOverride, SetDescentOverride, DescentOverride],
        [Descent_override, SetDescent_override, DescentOverride],
        [LineGapOverride, SetLineGapOverride, LineGapOverride],
        [Line_gap_override, SetLine_gap_override, LineGapOverride],
    );

    fn IndexedGetter(&self, index: u32) -> Option<DOMString> {
        self.font_face_rule.get_descriptor_by_index(index)
    }
    fn Length(&self, _cx: &JSContext) -> u32 {
        self.font_face_rule.descriptor_length() as u32
    }
}
