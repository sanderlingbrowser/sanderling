/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::borrow::Cow;

use cssparser::Parser;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::error::{Error, Fallible};
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::str::USVString;
use servo_url::ServoUrl;
use style::properties::{
    Importance, LonghandId, PropertyDeclarationBlock, PropertyDeclarationId, PropertyId,
    ShorthandId, SourcePropertyDeclaration, parse_one_declaration_into,
};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style::typed_om::{NumericValue, TypedValue, TypedValueList, UnparsedSegment};
use style_traits::{CssString, ParsingMode, ToCss};

use super::stylepropertymap::is_whole_value;
use crate::dom::bindings::codegen::Bindings::CSSStyleValueBinding::{
    CSSImageValueMethods, CSSStyleValueMethods,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::csskeywordvalue::CSSKeywordValue;
use crate::dom::cssnumericvalue::CSSNumericValue;
use crate::dom::csstransformvalue::CSSTransformValue;
use crate::dom::cssunparsedvalue::CSSUnparsedValue;
use crate::dom::globalscope::GlobalScope;

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssstylevalue>
#[dom_struct]
pub(crate) struct CSSStyleValue {
    reflector: Reflector,
    /// The text of a value that has no class of its own, and of images.
    value: String,
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssstylevalue-associatedproperty-slot>
    property: Option<String>,
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssimagevalue>
#[dom_struct]
pub(crate) struct CSSImageValue {
    style_value: CSSStyleValue,
}

/// Sanderling: the value of a property before objects are made of it, so that no lock of the
/// style engine is held while they are made.
pub(crate) struct StyleValueSource {
    typed: Option<TypedValueList>,
    text: String,
}

pub(crate) fn property_name(property: &PropertyId) -> Cow<'static, str> {
    match property.as_shorthand() {
        Ok(shorthand) => shorthand.name().into(),
        Err(longhand_or_custom) => longhand_or_custom.name(),
    }
}

/// Shorthands for two sides, whose values are those of both sides if they are the same.
fn is_pair(shorthand: ShorthandId) -> bool {
    matches!(
        shorthand,
        ShorthandId::MarginBlock |
            ShorthandId::MarginInline |
            ShorthandId::PaddingBlock |
            ShorthandId::PaddingInline |
            ShorthandId::InsetBlock |
            ShorthandId::InsetInline |
            ShorthandId::BorderBlockWidth |
            ShorthandId::BorderInlineWidth |
            ShorthandId::BorderBlockStyle |
            ShorthandId::BorderInlineStyle |
            ShorthandId::BorderBlockColor |
            ShorthandId::BorderInlineColor
    )
}

/// Shorthands for the lines of some sides, which can be `none`.
fn is_border(shorthand: ShorthandId) -> bool {
    matches!(
        shorthand,
        ShorthandId::BorderTop |
            ShorthandId::BorderRight |
            ShorthandId::BorderBottom |
            ShorthandId::BorderLeft |
            ShorthandId::BorderBlock |
            ShorthandId::BorderInline |
            ShorthandId::BorderBlockStart |
            ShorthandId::BorderBlockEnd |
            ShorthandId::BorderInlineStart |
            ShorthandId::BorderInlineEnd
    )
}

/// Whether numeric values may be set for the property.
pub(super) fn takes_numbers(property: &PropertyId) -> bool {
    match property.as_shorthand() {
        Ok(shorthand) => is_pair(shorthand),
        // Their numbers are integers in something bigger, which has no class.
        Err(_) => !matches!(
            property.longhand_id(),
            Some(
                LonghandId::GridRowStart |
                    LonghandId::GridRowEnd |
                    LonghandId::GridColumnStart |
                    LonghandId::GridColumnEnd
            )
        ),
    }
}

/// The value of a shorthand that only stands for one thing, from its longhands.
pub(super) fn shorthand_value(
    shorthand: ShorthandId,
    text: impl Fn(LonghandId) -> String,
    value: impl Fn(LonghandId) -> Option<TypedValueList>,
) -> Option<TypedValueList> {
    if is_pair(shorthand) {
        let mut longhands = shorthand.longhands();
        let first = longhands.next()?;
        let first_text = text(first);
        longhands
            .all(|longhand| text(longhand) == first_text)
            .then(|| value(first))?
    } else if is_border(shorthand) {
        let mut styles = shorthand
            .longhands()
            .filter(|longhand| longhand.name().ends_with("-style"));
        let first = styles.next()?;
        (text(first) == "none" && styles.all(|longhand| text(longhand) == "none"))
            .then(|| value(first))?
    } else {
        None
    }
}

impl StyleValueSource {
    pub(crate) fn new(typed: Option<TypedValueList>, text: impl FnOnce() -> String) -> Self {
        // The text is only for what may turn out to have no class.
        let is_simple = typed.as_ref().is_some_and(|typed| {
            !typed.values.is_empty() &&
                typed.values.iter().all(|value| {
                    matches!(
                        value,
                        TypedValue::Keyword(_) | TypedValue::Numeric(NumericValue::Unit(_))
                    )
                })
        });
        let text = if is_simple { String::new() } else { text() };
        Self { typed, text }
    }

    /// A value of a custom property that is not registered.
    pub(crate) fn unparsed(text: String) -> Self {
        let segments = std::iter::once(UnparsedSegment::String(text.clone().into())).collect();
        Self {
            typed: Some(TypedValueList {
                values: std::iter::once(TypedValue::Unparsed(segments)).collect(),
            }),
            text,
        }
    }

    /// The value that this text has in a style sheet of the document.
    pub(crate) fn parse(global: &GlobalScope, property: &PropertyId, text: String) -> Self {
        Self::try_parse(global, property, &text).unwrap_or(Self { typed: None, text })
    }

    fn try_parse(global: &GlobalScope, property: &PropertyId, text: &str) -> Option<Self> {
        let document = global.as_window().Document();
        let mut declarations = SourcePropertyDeclaration::default();
        parse_one_declaration_into(
            &mut declarations,
            property.clone(),
            text,
            Origin::Author,
            &UrlExtraData(document.base_url().get_arc()),
            None,
            ParsingMode::DEFAULT,
            document.quirks_mode(),
            CssRuleType::Style,
        )
        .ok()?;
        let mut block = PropertyDeclarationBlock::new();
        block.extend(declarations.drain(), Importance::Normal);
        Self::from_block(&block, property)
    }

    /// The value of a property in a block of declarations, if it is there.
    pub(crate) fn from_block(
        block: &PropertyDeclarationBlock,
        property: &PropertyId,
    ) -> Option<Self> {
        let typed = block.property_value_to_typed_value_list(property).ok()?;
        let text = || {
            let mut text = String::new();
            let _ = block.property_value_to_css(property, &mut text);
            text
        };
        let mut source = Self::new(typed, text);
        if let Ok(shorthand) = property.as_shorthand() &&
            source.typed.is_none() &&
            !source.text.is_empty()
        {
            source.typed = Self::shorthand_from_block(block, shorthand, &source.text);
        }
        // Longhands that were set to different things with a shorthand.
        (source.typed.is_some() || !source.text.is_empty() || property.as_shorthand().is_err())
            .then_some(source)
    }

    fn shorthand_from_block(
        block: &PropertyDeclarationBlock,
        shorthand: ShorthandId,
        text: &str,
    ) -> Option<TypedValueList> {
        let declaration = |longhand| {
            block
                .get(PropertyDeclarationId::Longhand(longhand))
                .map(|(declaration, _)| declaration)
        };
        // Keywords like `inherit` and values with `var()` are the same in all longhands.
        let first = declaration(shorthand.longhands().next()?)?;
        if is_whole_value(first) {
            return first.to_typed_value_list();
        }
        if is_border(shorthand) && text != "none" {
            return None;
        }
        shorthand_value(
            shorthand,
            |longhand| {
                let mut text = CssString::new();
                if let Some(declaration) = declaration(longhand) {
                    let _ = declaration.to_css(&mut text);
                }
                text.to_string()
            },
            |longhand| declaration(longhand)?.to_typed_value_list(),
        )
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#reify-as-a-cssstylevalue>
    pub(crate) fn reify(
        self,
        cx: &mut JSContext,
        global: &GlobalScope,
        property: &PropertyId,
    ) -> Vec<DomRoot<CSSStyleValue>> {
        if let Some(typed) = self.typed.filter(|typed| !typed.values.is_empty()) {
            let values: Option<Vec<_>> = typed
                .values
                .iter()
                .map(|value| CSSStyleValue::from_style(cx, global, value))
                .collect();
            if let Some(values) = values {
                return values;
            }
        }
        vec![CSSStyleValue::new_for_property(
            cx, global, property, self.text,
        )]
    }
}

impl CSSStyleValue {
    pub(crate) fn new_inherited(value: String) -> CSSStyleValue {
        CSSStyleValue {
            reflector: Reflector::new(),
            value,
            property: None,
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        value: String,
    ) -> DomRoot<CSSStyleValue> {
        reflect_dom_object(cx, Box::new(CSSStyleValue::new_inherited(value)), global)
    }

    fn new_for_property(
        cx: &mut JSContext,
        global: &GlobalScope,
        property: &PropertyId,
        value: String,
    ) -> DomRoot<CSSStyleValue> {
        let value = CSSStyleValue {
            reflector: Reflector::new(),
            value,
            property: Some(property_name(property).into_owned()),
        };
        reflect_dom_object(cx, Box::new(value), global)
    }

    /// Makes an object of a value of the style engine, if there is a class for it.
    fn from_style(
        cx: &mut JSContext,
        global: &GlobalScope,
        value: &TypedValue,
    ) -> Option<DomRoot<CSSStyleValue>> {
        Some(match value {
            TypedValue::Unparsed(segments) => {
                DomRoot::upcast(CSSUnparsedValue::from_style(cx, global, segments, 0)?)
            },
            TypedValue::Keyword(keyword) => DomRoot::upcast(CSSKeywordValue::new(
                cx,
                global,
                None,
                keyword.0.to_string(),
            )),
            TypedValue::Numeric(value) => {
                DomRoot::upcast(CSSNumericValue::from_style(cx, global, value)?)
            },
            TypedValue::Transform(components) => {
                DomRoot::upcast(CSSTransformValue::from_style(cx, global, components)?)
            },
            TypedValue::Image(image) => {
                let image = CSSImageValue {
                    style_value: CSSStyleValue::new_inherited(image.to_css_string()),
                };
                DomRoot::upcast(reflect_dom_object(cx, Box::new(image), global))
            },
        })
    }

    /// Whether this value may be used for the property.
    pub(crate) fn can_be_used_for(&self, property: &PropertyId) -> bool {
        self.property
            .as_ref()
            .is_none_or(|own| *own == *property_name(property))
    }

    /// The value as a stylesheet writes it. A page can build values that contain themselves or
    /// are too large: there is none for those.
    /// <https://drafts.css-houdini.org/css-typed-om-1/#serialize-a-cssstylevalue>
    pub(crate) fn text(&self) -> Option<String> {
        if let Some(value) = self.downcast::<CSSNumericValue>() {
            Some(value.text())
        } else if let Some(value) = self.downcast::<CSSKeywordValue>() {
            Some(value.text())
        } else if let Some(value) = self.downcast::<CSSUnparsedValue>() {
            value.text()
        } else if let Some(value) = self.downcast::<CSSTransformValue>() {
            Some(value.text())
        } else {
            Some(self.value.clone())
        }
    }

    /// Parse the value as a `url()`.
    /// TODO: This should really always be an absolute URL, but we currently
    /// return relative URLs for computed values, so we pass in a base.
    /// <https://github.com/servo/servo/issues/17625>
    pub(crate) fn get_url(&self, base_url: ServoUrl) -> Option<ServoUrl> {
        let mut parser = Parser::new(&self.value);
        parser
            .expect_url()
            .ok()
            .and_then(|string| base_url.join(&string).ok())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#parse-a-cssstylevalue>
    pub(crate) fn parse(
        cx: &mut JSContext,
        global: &GlobalScope,
        property: &PropertyId,
        text: &str,
    ) -> Fallible<Vec<DomRoot<CSSStyleValue>>> {
        let invalid = || Error::Type(c"Not a valid value for this property".to_owned());
        if text.is_empty() {
            return Err(invalid());
        }
        let source = StyleValueSource::try_parse(global, property, text).ok_or_else(invalid)?;
        Ok(source.reify(cx, global, property))
    }

    /// The property of that name, which must be one that pages can use.
    pub(crate) fn property(name: &USVString) -> Fallible<PropertyId> {
        PropertyId::parse_enabled_for_all_content(&name.0)
            .map_err(|_| Error::Type(c"Not a property of CSS".to_owned()))
    }
}

impl CSSImageValueMethods<crate::DomTypeHolder> for CSSImageValue {}

impl CSSStyleValueMethods<crate::DomTypeHolder> for CSSStyleValue {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#CSSStyleValue-stringification-behavior>
    fn Stringifier(&self) -> DOMString {
        DOMString::from(self.text().unwrap_or_default())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssstylevalue-parse>
    fn Parse(
        cx: &mut JSContext,
        global: &GlobalScope,
        property: USVString,
        text: USVString,
    ) -> Fallible<DomRoot<CSSStyleValue>> {
        Self::ParseAll(cx, global, property, text)?
            .into_iter()
            .next()
            .ok_or(Error::Type(c"There is no value".to_owned()))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssstylevalue-parseall>
    fn ParseAll(
        cx: &mut JSContext,
        global: &GlobalScope,
        property: USVString,
        text: USVString,
    ) -> Fallible<Vec<DomRoot<CSSStyleValue>>> {
        let property = Self::property(&property)?;
        Self::parse(cx, global, &property, &text.0)
    }
}
