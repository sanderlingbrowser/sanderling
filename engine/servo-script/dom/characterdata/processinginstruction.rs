/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::borrow::Cow;
use std::collections::HashSet;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::domstring::TracedDOMString;

use crate::dom::bindings::codegen::Bindings::CharacterDataBinding::CharacterDataMethods;
use crate::dom::bindings::codegen::Bindings::ProcessingInstructionBinding::ProcessingInstructionMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::xmlname::{is_valid_continuation, matches_name_production};
use crate::dom::characterdata::CharacterData;
use crate::dom::document::Document;
use crate::dom::node::Node;
use crate::dom::window::Window;

/// An HTML processing instruction node.
#[dom_struct]
pub(crate) struct ProcessingInstruction {
    characterdata: CharacterData,
    target: TracedDOMString,
}

impl ProcessingInstruction {
    fn new_inherited(
        target: DOMString,
        data: DOMString,
        document: &Document,
    ) -> ProcessingInstruction {
        ProcessingInstruction {
            characterdata: CharacterData::new_inherited(data, document),
            target: target.traced(),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        target: DOMString,
        data: DOMString,
        document: &Document,
    ) -> DomRoot<ProcessingInstruction> {
        Self::new_with_proto(cx, target, data, document, None)
    }

    fn new_with_proto(
        cx: &mut JSContext,
        target: DOMString,
        data: DOMString,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<ProcessingInstruction> {
        Node::reflect_node_with_proto(
            cx,
            Box::new(ProcessingInstruction::new_inherited(target, data, document)),
            document,
            proto,
        )
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createprocessinginstruction>
    pub(crate) fn create(
        cx: &mut JSContext,
        target: DOMString,
        data: DOMString,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> Fallible<DomRoot<ProcessingInstruction>> {
        // Step 1. If target does not match the Name production, then throw an "InvalidCharacterError" DOMException.
        if !matches_name_production(&target.str()) {
            return Err(Error::InvalidCharacter(Some(
                "Target name provided is invalid".into(),
            )));
        }

        // Step 2. If data contains the string "?>", then throw an "InvalidCharacterError" DOMException.
        if data.contains("?>") {
            return Err(Error::InvalidCharacter(Some(
                "Processing instruction's data cannot contain `?>`".into(),
            )));
        }

        // Step 3.
        Ok(Self::new_with_proto(cx, target, data, document, proto))
    }
}

/// Sanderling: the attributes are always read from the data, so nothing has to be stored for them
/// and they cannot differ from it.
impl ProcessingInstruction {
    pub(crate) fn attribute(&self, name: &str) -> Option<String> {
        pseudo_attributes(&self.characterdata.data())
            .into_iter()
            .find(|(other, _)| *other == name)
            .map(|(_, value)| value.into_owned())
    }

    /// <https://dom.spec.whatwg.org/#update-data-from-attributes>
    ///
    /// Gives the attribute this value, or removes it if there is none.
    fn change_attribute(&self, cx: &mut JSContext, name: &str, value: Option<&str>) {
        let data = {
            let old_data = self.characterdata.data();
            let mut attributes = pseudo_attributes(&old_data);
            let position = attributes.iter().position(|(other, _)| *other == name);
            match (position, value) {
                (Some(position), Some(value)) => attributes[position].1 = Cow::Borrowed(value),
                (Some(position), None) => {
                    attributes.remove(position);
                },
                (None, Some(value)) => attributes.push((name, Cow::Borrowed(value))),
                (None, None) => return,
            }
            serialize_pseudo_attributes(&attributes)
        };
        self.characterdata.SetData(cx, DOMString::from(data));
    }
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// <https://www.w3.org/TR/xml/#NT-Char>
pub(crate) fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..)
}

fn ensure_name(name: &DOMString) -> ErrorResult {
    if !matches_name_production(&name.str()) {
        return Err(Error::InvalidCharacter(Some(
            "The name of the attribute is invalid".into(),
        )));
    }
    Ok(())
}

fn serialize_pseudo_attributes(attributes: &[(&str, Cow<'_, str>)]) -> String {
    let mut data = String::new();
    for (name, value) in attributes {
        if !data.is_empty() {
            data.push(' ');
        }
        data.push_str(name);
        data.push_str("=\"");
        for c in value.chars() {
            match c {
                '&' => data.push_str("&amp;"),
                '"' => data.push_str("&quot;"),
                '<' => data.push_str("&lt;"),
                '>' => data.push_str("&gt;"),
                _ => data.push(c),
            }
        }
        data.push('"');
    }
    data
}

/// <https://dom.spec.whatwg.org/#update-attributes-from-data>
///
/// There are none if anything in the data is wrong.
fn pseudo_attributes(data: &str) -> Vec<(&str, Cow<'_, str>)> {
    read_pseudo_attributes(data).unwrap_or_default()
}

/// <https://www.w3.org/TR/xml-stylesheet/#dt-parsing>
fn read_pseudo_attributes(data: &str) -> Option<Vec<(&str, Cow<'_, str>)>> {
    let mut attributes: Vec<(&str, Cow<'_, str>)> = Vec::new();
    let mut names = HashSet::new();
    let mut rest = data.trim_start_matches(is_space);
    while !rest.is_empty() {
        let end = rest.find(|c| !is_valid_continuation(c))?;
        let (name, after_name) = rest.split_at(end);
        if !matches_name_production(name) || !names.insert(name) {
            return None;
        }
        let value = after_name
            .trim_start_matches(is_space)
            .strip_prefix('=')?
            .trim_start_matches(is_space);
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, after_value) = value[1..].split_once(quote)?;
        attributes.push((name, read_value(value)?));
        rest = after_value.trim_start_matches(is_space);
        // There has to be a space between two of them.
        if !rest.is_empty() && rest.len() == after_value.len() {
            return None;
        }
    }
    Some(attributes)
}

/// Replaces the references in a value.
fn read_value(value: &str) -> Option<Cow<'_, str>> {
    if value.chars().any(|c| c == '<' || !is_xml_char(c)) {
        return None;
    }
    if !value.contains('&') {
        return Some(Cow::Borrowed(value));
    }
    let mut result = String::with_capacity(value.len());
    let mut rest = value;
    while let Some((text, after)) = rest.split_once('&') {
        result.push_str(text);
        let (reference, after) = after.split_once(';')?;
        result.push(match reference {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => read_character_reference(reference.strip_prefix('#')?)?,
        });
        rest = after;
    }
    result.push_str(rest);
    Some(Cow::Owned(result))
}

fn read_character_reference(number: &str) -> Option<char> {
    let (digits, radix) = match number.strip_prefix('x') {
        Some(digits) => (digits, 16),
        None => (number, 10),
    };
    // `from_str_radix` would also take a sign.
    if !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    char::from_u32(u32::from_str_radix(digits, radix).ok()?).filter(|c| is_xml_char(*c))
}

impl ProcessingInstruction {
    pub(crate) fn target(&self) -> &TracedDOMString {
        &self.target
    }
}

impl ProcessingInstructionMethods<crate::DomTypeHolder> for ProcessingInstruction {
    /// <https://dom.spec.whatwg.org/#dom-processinginstruction-target>
    fn Target(&self) -> DOMString {
        self.target.clone().root()
    }

    /// <https://dom.spec.whatwg.org/#dom-processinginstruction-processinginstruction>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        target: DOMString,
        data: DOMString,
    ) -> Fallible<DomRoot<ProcessingInstruction>> {
        Self::create(cx, target, data, &window.Document(), proto)
    }

    /// <https://dom.spec.whatwg.org/#dom-processinginstruction-hasattributes>
    fn HasAttributes(&self) -> bool {
        !pseudo_attributes(&self.characterdata.data()).is_empty()
    }

    /// <https://dom.spec.whatwg.org/#dom-processinginstruction-getattributenames>
    fn GetAttributeNames(&self) -> Vec<DOMString> {
        pseudo_attributes(&self.characterdata.data())
            .into_iter()
            .map(|(name, _)| DOMString::from(name))
            .collect()
    }

    /// <https://dom.spec.whatwg.org/#dom-processinginstruction-getattribute>
    fn GetAttribute(&self, name: DOMString) -> Option<DOMString> {
        self.attribute(&name.str()).map(DOMString::from)
    }

    /// <https://dom.spec.whatwg.org/#dom-processinginstruction-setattribute>
    fn SetAttribute(&self, cx: &mut JSContext, name: DOMString, value: DOMString) -> ErrorResult {
        ensure_name(&name)?;
        let value = value.str();
        if !value.chars().all(is_xml_char) {
            return Err(Error::InvalidCharacter(Some(
                "The value has characters that XML does not allow".into(),
            )));
        }
        self.change_attribute(cx, &name.str(), Some(&value));
        Ok(())
    }

    /// <https://dom.spec.whatwg.org/#dom-processinginstruction-removeattribute>
    fn RemoveAttribute(&self, cx: &mut JSContext, name: DOMString) {
        self.change_attribute(cx, &name.str(), None);
    }

    /// <https://dom.spec.whatwg.org/#dom-processinginstruction-toggleattribute>
    fn ToggleAttribute(
        &self,
        cx: &mut JSContext,
        name: DOMString,
        force: Option<bool>,
    ) -> Fallible<bool> {
        ensure_name(&name)?;
        let name = name.str();
        let is_there = self.attribute(&name).is_some();
        let should_be_there = force.unwrap_or(!is_there);
        if is_there != should_be_there {
            self.change_attribute(cx, &name, should_be_there.then_some(""));
        }
        Ok(should_be_there)
    }

    /// <https://dom.spec.whatwg.org/#dom-processinginstruction-hasattribute>
    fn HasAttribute(&self, name: DOMString) -> bool {
        self.attribute(&name.str()).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::{pseudo_attributes, serialize_pseudo_attributes};

    #[test]
    fn valid() {
        for (data, name, value) in [
            (" a = 'b' ", "a", "b"),
            ("a=\"&#38;lt;\"", "a", "&lt;"),
            ("a:-b=\">\"", "a:-b", ">"),
            ("a=\"&#x4a;\"", "a", "J"),
        ] {
            assert_eq!(pseudo_attributes(data), [(name, value.into())], "{data}");
        }
        let two = pseudo_attributes("a='<' b='1'");
        assert!(two.is_empty());
        let two = pseudo_attributes("a='&lt;'  b='1'");
        assert_eq!(serialize_pseudo_attributes(&two), "a=\"&lt;\" b=\"1\"");
    }

    #[test]
    fn invalid() {
        for data in [
            "a", "a=b", "a=\"", "a='1' a='2'", "a='1'b='2'", "a='1' =", "-a='1'", "a='&'",
            "a='&#+65;'", "a='&#;'", "a='&#x;'", "a='&#0;'", "a='&#4294967361;'", "a='\0'",
            "é×='1'", "='1'",
        ] {
            assert!(pseudo_attributes(data).is_empty(), "{data}");
        }
    }
}
