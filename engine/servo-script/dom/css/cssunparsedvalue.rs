/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::error::{Error, ErrorResult, Fallible};
use script_bindings::reflector::{Reflector, reflect_dom_object_with_proto};
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::USVString;
use style::custom_properties::parse_name;
use style::typed_om::UnparsedSegment;

use crate::dom::bindings::codegen::Bindings::CSSUnparsedValueBinding::{
    CSSUnparsedValueMethods, CSSVariableReferenceValueMethods,
};
use crate::dom::bindings::codegen::UnionTypes::USVStringOrCSSVariableReferenceValue;
use crate::dom::cssstylevalue::CSSStyleValue;
use crate::dom::globalscope::GlobalScope;

/// How deep fallbacks can be nested. A value can contain itself.
const MAX_DEPTH: usize = 128;
/// How long the text of a value can be: a value can hold the same one many times.
const MAX_LENGTH: usize = 1 << 24;

/// <https://drafts.css-houdini.org/css-typed-om-1/#typedefdef-cssunparsedsegment>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
enum Segment {
    Text(String),
    Reference(Dom<CSSVariableReferenceValue>),
}

#[cfg_attr(crown, expect(crown::unrooted_must_root))]
impl From<USVStringOrCSSVariableReferenceValue> for Segment {
    fn from(value: USVStringOrCSSVariableReferenceValue) -> Self {
        match value {
            USVStringOrCSSVariableReferenceValue::USVString(text) => Self::Text(text.0),
            USVStringOrCSSVariableReferenceValue::CSSVariableReferenceValue(reference) => {
                Self::Reference(Dom::from_ref(&*reference))
            },
        }
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssunparsedvalue>
#[dom_struct]
pub(crate) struct CSSUnparsedValue {
    style_value: CSSStyleValue,
    segments: DomRefCell<Vec<Segment>>,
}

impl CSSUnparsedValue {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        segments: Vec<USVStringOrCSSVariableReferenceValue>,
    ) -> DomRoot<Self> {
        let value = Self {
            style_value: CSSStyleValue::new_inherited(String::new()),
            segments: DomRefCell::new(segments.into_iter().map(Segment::from).collect()),
        };
        reflect_dom_object_with_proto(cx, Box::new(value), global, proto)
    }

    /// Makes an object of a value of the style engine.
    pub(crate) fn from_style(
        cx: &mut JSContext,
        global: &GlobalScope,
        segments: &[UnparsedSegment],
        depth: usize,
    ) -> Option<DomRoot<Self>> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut members = Vec::with_capacity(segments.len());
        for segment in segments {
            members.push(match segment {
                UnparsedSegment::String(text) => {
                    USVStringOrCSSVariableReferenceValue::USVString(USVString(text.to_string()))
                },
                UnparsedSegment::VariableReference(reference) => {
                    let fallback = if reference.has_fallback {
                        Some(Self::from_style(
                            cx,
                            global,
                            &reference.fallback,
                            depth + 1,
                        )?)
                    } else {
                        None
                    };
                    USVStringOrCSSVariableReferenceValue::CSSVariableReferenceValue(
                        CSSVariableReferenceValue::new(
                            cx,
                            global,
                            None,
                            reference.variable.to_string(),
                            fallback.as_deref(),
                        ),
                    )
                },
            });
        }
        Some(Self::new(cx, global, None, members))
    }

    /// As a stylesheet writes it.
    pub(crate) fn text(&self) -> Option<String> {
        let mut text = String::new();
        self.write(&mut text, 0)?;
        Some(text)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#serialize-a-cssunparsedvalue>
    fn write(&self, dest: &mut String, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut after_text = false;
        for segment in self.segments.borrow().iter() {
            match segment {
                Segment::Text(text) => {
                    // Two of them must not become one token.
                    if after_text {
                        dest.push_str("/**/");
                    }
                    dest.push_str(text);
                    after_text = true;
                },
                Segment::Reference(reference) => {
                    // After a name, it would be a part of the name.
                    if dest.ends_with(|last: char| {
                        !last.is_ascii() || last.is_ascii_alphanumeric() || "-_\\".contains(last)
                    }) {
                        dest.push_str("/**/");
                    }
                    dest.push_str("var(");
                    let _ = cssparser::serialize_identifier(&reference.variable.borrow(), dest);
                    if let Some(fallback) = &reference.fallback {
                        dest.push(',');
                        fallback.write(dest, depth + 1)?;
                    }
                    dest.push(')');
                    after_text = false;
                },
            }
            if dest.len() > MAX_LENGTH {
                return None;
            }
        }
        Some(())
    }
}

impl CSSUnparsedValueMethods<crate::DomTypeHolder> for CSSUnparsedValue {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssunparsedvalue-cssunparsedvalue>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        members: Vec<USVStringOrCSSVariableReferenceValue>,
    ) -> DomRoot<Self> {
        Self::new(cx, global, proto, members)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssunparsedvalue-length>
    fn Length(&self) -> u32 {
        self.segments.borrow().len() as u32
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#cssunparsedvalue-indexed-property-getter>
    fn IndexedGetter(&self, index: u32) -> Option<USVStringOrCSSVariableReferenceValue> {
        Some(match self.segments.borrow().get(index as usize)? {
            Segment::Text(text) => {
                USVStringOrCSSVariableReferenceValue::USVString(USVString(text.clone()))
            },
            Segment::Reference(reference) => {
                USVStringOrCSSVariableReferenceValue::CSSVariableReferenceValue(
                    reference.as_rooted(),
                )
            },
        })
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#cssunparsedvalue-indexed-property-setter>
    fn IndexedSetter(
        &self,
        index: u32,
        value: USVStringOrCSSVariableReferenceValue,
    ) -> Fallible<()> {
        let mut segments = self.segments.borrow_mut();
        let index = index as usize;
        if index < segments.len() {
            segments[index] = value.into();
        } else if index == segments.len() {
            segments.push(value.into());
        } else {
            return Err(Error::Range(c"The index is past the end".to_owned()));
        }
        Ok(())
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssvariablereferencevalue>
#[dom_struct]
pub(crate) struct CSSVariableReferenceValue {
    reflector: Reflector,
    variable: DomRefCell<String>,
    fallback: Option<Dom<CSSUnparsedValue>>,
}

impl CSSVariableReferenceValue {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        variable: String,
        fallback: Option<&CSSUnparsedValue>,
    ) -> DomRoot<Self> {
        let value = Self {
            reflector: Reflector::new(),
            variable: DomRefCell::new(variable),
            fallback: fallback.map(Dom::from_ref),
        };
        reflect_dom_object_with_proto(cx, Box::new(value), global, proto)
    }

    fn check(variable: &str) -> ErrorResult {
        match parse_name(variable) {
            Ok(_) => Ok(()),
            Err(_) => Err(Error::Type(c"Not a name of a custom property".to_owned())),
        }
    }
}

impl CSSVariableReferenceValueMethods<crate::DomTypeHolder> for CSSVariableReferenceValue {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssvariablereferencevalue-cssvariablereferencevalue>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        variable: USVString,
        fallback: Option<&CSSUnparsedValue>,
    ) -> Fallible<DomRoot<Self>> {
        Self::check(&variable.0)?;
        Ok(Self::new(cx, global, proto, variable.0, fallback))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssvariablereferencevalue-variable>
    fn Variable(&self) -> USVString {
        USVString(self.variable.borrow().clone())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssvariablereferencevalue-variable>
    fn SetVariable(&self, variable: USVString) -> ErrorResult {
        Self::check(&variable.0)?;
        *self.variable.borrow_mut() = variable.0;
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssvariablereferencevalue-fallback>
    fn GetFallback(&self) -> Option<DomRoot<CSSUnparsedValue>> {
        self.fallback.as_ref().map(|fallback| fallback.as_rooted())
    }
}
