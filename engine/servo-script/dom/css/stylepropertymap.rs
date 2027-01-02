/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::error::{Error, Fallible};
use script_bindings::reflector::reflect_dom_object;
use script_bindings::str::USVString;
use style::properties::{LonghandId, PropertyDeclaration, PropertyId, SourcePropertyDeclaration};

use super::cssstyledeclaration::CSSStyleDeclaration;
use super::cssstylevalue::{CSSStyleValue, property_name, takes_numbers};
use super::stylepropertymapreadonly::StylePropertyMapReadOnly;
use crate::dom::bindings::codegen::Bindings::CSSStyleDeclarationBinding::CSSStyleDeclarationMethods;
use crate::dom::bindings::codegen::Bindings::StylePropertyMapReadOnlyBinding::StylePropertyMapMethods;
use crate::dom::bindings::codegen::UnionTypes::CSSStyleValueOrUSVString;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::cssnumericvalue::CSSNumericValue;
use crate::dom::csstransformvalue::CSSTransformValue;
use crate::dom::cssunitvalue::CSSUnitValue;
use crate::dom::cssunparsedvalue::CSSUnparsedValue;

/// <https://drafts.css-houdini.org/css-typed-om-1/#stylepropertymap>
#[dom_struct]
pub(crate) struct StylePropertyMap {
    read_only: StylePropertyMapReadOnly,
}

fn invalid() -> Error {
    Error::Type(c"Not a valid value for this property".to_owned())
}

/// What goes between the values of a property that takes a list of them.
/// <https://drafts.css-houdini.org/css-typed-om-1/#list-valued-properties>
fn list_separator(property: &PropertyId) -> Option<&'static str> {
    let longhand = property.longhand_id()?;
    match longhand {
        LonghandId::Filter | LonghandId::BackdropFilter => Some(" "),
        LonghandId::BackgroundColor | LonghandId::MaskType => None,
        LonghandId::FontFamily |
        LonghandId::BoxShadow |
        LonghandId::TextShadow |
        LonghandId::WillChange => Some(", "),
        _ => ["animation-", "transition-", "background-", "mask-"]
            .iter()
            .any(|prefix| longhand.name().starts_with(prefix))
            .then_some(", "),
    }
}

/// Whether the value cannot be part of a list: a keyword like `inherit`, or one with `var()`.
pub(super) fn is_whole_value(declaration: &PropertyDeclaration) -> bool {
    declaration.get_css_wide_keyword().is_some() || declaration.is_unparsed()
}

impl StylePropertyMap {
    pub(crate) fn new(cx: &mut JSContext, declaration: &CSSStyleDeclaration) -> DomRoot<Self> {
        let map = Self {
            read_only: StylePropertyMapReadOnly::new_declared(declaration),
        };
        reflect_dom_object(cx, Box::new(map), &*declaration.global())
    }

    fn declaration(&self) -> Fallible<&CSSStyleDeclaration> {
        self.read_only.declaration().ok_or_else(invalid)
    }

    /// Checks one value and returns its text. The declarations that it stands for end up in
    /// `declarations`.
    /// <https://drafts.css-houdini.org/css-typed-om-1/#create-an-internal-representation>
    fn check(
        &self,
        property: &PropertyId,
        value: &CSSStyleValueOrUSVString,
        is_in_list: bool,
        declarations: &mut SourcePropertyDeclaration,
    ) -> Fallible<String> {
        let declaration = self.declaration()?;
        let mut parse = |text: &str| {
            declarations.drain();
            declaration.parse_value(property, text, declarations)
        };
        let text = match value {
            CSSStyleValueOrUSVString::USVString(text) => {
                if !parse(&text.0) {
                    return Err(invalid());
                }
                text.0.clone()
            },
            CSSStyleValueOrUSVString::CSSStyleValue(value) => {
                if !value.can_be_used_for(property) ||
                    (value.is::<CSSNumericValue>() && !takes_numbers(property)) ||
                    (value.is::<CSSTransformValue>() && property.as_shorthand().is_ok()) ||
                    (is_in_list && value.is::<CSSUnparsedValue>())
                {
                    return Err(invalid());
                }
                let mut text = value.text().ok_or_else(invalid)?;
                if value.is::<CSSNumericValue>() {
                    // Scripts see a negated sum as `-(1px + 1em)`, which no style sheet may have.
                    text = text.replace("-(", "-1 * (");
                }
                match value.downcast::<CSSUnitValue>() {
                    Some(unit_value) if !matches!(property, PropertyId::Custom(_)) => {
                        // Numbers outside of the range of a property are fine in `calc()`, and
                        // the number 0 is no length there.
                        let calc = format!("calc({text})");
                        if unit_value.unit() == "number" && !parse(&calc) {
                            return Err(invalid());
                        }
                        if parse(&text) {
                            text
                        } else if parse(&calc) {
                            calc
                        } else {
                            return Err(invalid());
                        }
                    },
                    _ => {
                        if !parse(&text) {
                            return Err(invalid());
                        }
                        text
                    },
                }
            },
        };
        if is_in_list && declarations.declarations.iter().any(is_whole_value) {
            return Err(invalid());
        }
        Ok(text)
    }
}

impl StylePropertyMapMethods<crate::DomTypeHolder> for StylePropertyMap {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-stylepropertymap-set>
    fn Set(
        &self,
        cx: &mut JSContext,
        property: USVString,
        values: Vec<CSSStyleValueOrUSVString>,
    ) -> Fallible<()> {
        let property = CSSStyleValue::property(&property)?;
        let declaration = self.declaration()?;
        let mut declarations = SourcePropertyDeclaration::default();
        if let [value] = &*values {
            self.check(&property, value, false, &mut declarations)?;
        } else {
            let separator = list_separator(&property).ok_or_else(invalid)?;
            let texts = values
                .iter()
                .map(|value| self.check(&property, value, true, &mut declarations))
                .collect::<Fallible<Vec<_>>>()?;
            declarations.drain();
            if !declaration.parse_value(&property, &texts.join(separator), &mut declarations) {
                return Err(invalid());
            }
        }
        declaration.set_declarations(cx, &mut declarations);
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-stylepropertymap-append>
    fn Append(
        &self,
        cx: &mut JSContext,
        property: USVString,
        values: Vec<CSSStyleValueOrUSVString>,
    ) -> Fallible<()> {
        let property = CSSStyleValue::property(&property)?;
        let separator = list_separator(&property).ok_or_else(invalid)?;
        if values.is_empty() {
            return Ok(());
        }
        let declaration = self.declaration()?;
        let mut declarations = SourcePropertyDeclaration::default();
        let mut texts = Vec::with_capacity(values.len() + 1);
        texts.extend(
            declaration
                .declared_list(&property)
                .map_err(|_| invalid())?,
        );
        for value in &values {
            texts.push(self.check(&property, value, true, &mut declarations)?);
        }
        declarations.drain();
        if !declaration.parse_value(&property, &texts.join(separator), &mut declarations) {
            return Err(invalid());
        }
        declaration.set_declarations(cx, &mut declarations);
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-stylepropertymap-delete>
    fn Delete(&self, cx: &mut JSContext, property: USVString) -> Fallible<()> {
        let property = CSSStyleValue::property(&property)?;
        let name = DOMString::from(&*property_name(&property));
        self.declaration()?.RemoveProperty(cx, name).map(|_| ())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-stylepropertymap-clear>
    fn Clear(&self, cx: &mut JSContext) -> Fallible<()> {
        let declaration = self.declaration()?;
        if declaration.declared_properties() == 0 {
            return Ok(());
        }
        declaration.SetCssText(cx, DOMString::new())
    }
}
