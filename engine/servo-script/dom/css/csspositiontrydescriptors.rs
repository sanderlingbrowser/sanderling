/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use script_bindings::reflector::reflect_dom_object;
use servo_arc::Arc;
use style::properties::PropertyDeclarationBlock;
use style::shared_lock::Locked;

use super::cssrule::CSSRule;
use super::cssstyledeclaration::{CSSModificationAccess, CSSStyleDeclaration, CSSStyleOwner};
use crate::dom::GlobalScope;
use crate::dom::bindings::codegen::Bindings::CSSPositionTryDescriptorsBinding::CSSPositionTryDescriptorsMethods;
use crate::dom::bindings::codegen::Bindings::CSSStyleDeclarationBinding::CSSStyleDeclarationMethods;
use crate::dom::bindings::error::ErrorResult;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;

/// Added for Sanderling: the properties in a `@position-try` rule. All of them are attributes of [`CSSStyleDeclaration`].
#[dom_struct]
pub(crate) struct CSSPositionTryDescriptors {
    style_declaration: CSSStyleDeclaration,
}

impl CSSPositionTryDescriptors {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        rule: &CSSRule,
        block: Arc<Locked<PropertyDeclarationBlock>>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                style_declaration: CSSStyleDeclaration::new_inherited(
                    CSSStyleOwner::CSSRule(Dom::from_ref(rule), RefCell::new(block)),
                    None,
                    CSSModificationAccess::ReadWrite,
                ),
            }),
            global,
        )
    }
}

/// Attributes in camel case and with dashes, and the property that both are for.
macro_rules! descriptors(
    ( $([$getter:ident, $setter:ident, $property:literal],)* ) => (
        $(
            fn $getter(&self, no_gc: &NoGC) -> DOMString {
                self.style_declaration
                    .GetPropertyValue(no_gc, DOMString::from($property))
            }
            fn $setter(&self, cx: &mut JSContext, value: DOMString) -> ErrorResult {
                self.style_declaration.SetProperty(
                    cx,
                    DOMString::from($property),
                    value,
                    DOMString::new(),
                )
            }
        )*
    );
);

impl CSSPositionTryDescriptorsMethods<crate::DomTypeHolder> for CSSPositionTryDescriptors {
    descriptors!(
        [Margin, SetMargin, "margin"],
        [MarginTop, SetMarginTop, "margin-top"],
        [MarginRight, SetMarginRight, "margin-right"],
        [MarginBottom, SetMarginBottom, "margin-bottom"],
        [MarginLeft, SetMarginLeft, "margin-left"],
        [MarginBlock, SetMarginBlock, "margin-block"],
        [MarginBlockStart, SetMarginBlockStart, "margin-block-start"],
        [MarginBlockEnd, SetMarginBlockEnd, "margin-block-end"],
        [MarginInline, SetMarginInline, "margin-inline"],
        [
            MarginInlineStart,
            SetMarginInlineStart,
            "margin-inline-start"
        ],
        [MarginInlineEnd, SetMarginInlineEnd, "margin-inline-end"],
        [Margin_top, SetMargin_top, "margin-top"],
        [Margin_right, SetMargin_right, "margin-right"],
        [Margin_bottom, SetMargin_bottom, "margin-bottom"],
        [Margin_left, SetMargin_left, "margin-left"],
        [Margin_block, SetMargin_block, "margin-block"],
        [
            Margin_block_start,
            SetMargin_block_start,
            "margin-block-start"
        ],
        [Margin_block_end, SetMargin_block_end, "margin-block-end"],
        [Margin_inline, SetMargin_inline, "margin-inline"],
        [
            Margin_inline_start,
            SetMargin_inline_start,
            "margin-inline-start"
        ],
        [Margin_inline_end, SetMargin_inline_end, "margin-inline-end"],
        [Inset, SetInset, "inset"],
        [InsetBlock, SetInsetBlock, "inset-block"],
        [InsetBlockStart, SetInsetBlockStart, "inset-block-start"],
        [InsetBlockEnd, SetInsetBlockEnd, "inset-block-end"],
        [InsetInline, SetInsetInline, "inset-inline"],
        [InsetInlineStart, SetInsetInlineStart, "inset-inline-start"],
        [InsetInlineEnd, SetInsetInlineEnd, "inset-inline-end"],
        [Top, SetTop, "top"],
        [Left, SetLeft, "left"],
        [Right, SetRight, "right"],
        [Bottom, SetBottom, "bottom"],
        [Inset_block, SetInset_block, "inset-block"],
        [Inset_block_start, SetInset_block_start, "inset-block-start"],
        [Inset_block_end, SetInset_block_end, "inset-block-end"],
        [Inset_inline, SetInset_inline, "inset-inline"],
        [
            Inset_inline_start,
            SetInset_inline_start,
            "inset-inline-start"
        ],
        [Inset_inline_end, SetInset_inline_end, "inset-inline-end"],
        [Width, SetWidth, "width"],
        [MinWidth, SetMinWidth, "min-width"],
        [MaxWidth, SetMaxWidth, "max-width"],
        [Height, SetHeight, "height"],
        [MinHeight, SetMinHeight, "min-height"],
        [MaxHeight, SetMaxHeight, "max-height"],
        [BlockSize, SetBlockSize, "block-size"],
        [MinBlockSize, SetMinBlockSize, "min-block-size"],
        [MaxBlockSize, SetMaxBlockSize, "max-block-size"],
        [InlineSize, SetInlineSize, "inline-size"],
        [MinInlineSize, SetMinInlineSize, "min-inline-size"],
        [MaxInlineSize, SetMaxInlineSize, "max-inline-size"],
        [Min_width, SetMin_width, "min-width"],
        [Max_width, SetMax_width, "max-width"],
        [Min_height, SetMin_height, "min-height"],
        [Max_height, SetMax_height, "max-height"],
        [Block_size, SetBlock_size, "block-size"],
        [Min_block_size, SetMin_block_size, "min-block-size"],
        [Max_block_size, SetMax_block_size, "max-block-size"],
        [Inline_size, SetInline_size, "inline-size"],
        [Min_inline_size, SetMin_inline_size, "min-inline-size"],
        [Max_inline_size, SetMax_inline_size, "max-inline-size"],
        [PlaceSelf, SetPlaceSelf, "place-self"],
        [AlignSelf, SetAlignSelf, "align-self"],
        [JustifySelf, SetJustifySelf, "justify-self"],
        [Place_self, SetPlace_self, "place-self"],
        [Align_self, SetAlign_self, "align-self"],
        [Justify_self, SetJustify_self, "justify-self"],
        [PositionAnchor, SetPositionAnchor, "position-anchor"],
        [Position_anchor, SetPosition_anchor, "position-anchor"],
        [PositionArea, SetPositionArea, "position-area"],
        [Position_area, SetPosition_area, "position-area"],
    );

    fn IndexedGetter(&self, index: u32) -> Option<DOMString> {
        self.style_declaration.declared_property(index)
    }

    fn Length(&self, _cx: &JSContext) -> u32 {
        self.style_declaration.declared_properties()
    }
}
