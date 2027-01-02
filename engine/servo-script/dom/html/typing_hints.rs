/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what attributes such as `spellcheck`, `autocapitalize` and `autocomplete`
//! say about an element for scripts.

use html5ever::{LocalName, local_name};

use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::html::form_controls::htmlbuttonelement::HTMLButtonElement;
use crate::dom::html::form_controls::htmlinputelement::HTMLInputElement;
use crate::dom::html::form_controls::input_type::InputType;
use crate::dom::html::htmlfieldsetelement::HTMLFieldSetElement;
use crate::dom::html::htmlformelement::{FormControl, FormControlElementHelpers};
use crate::dom::html::htmlimageelement::HTMLImageElement;
use crate::dom::html::htmloutputelement::HTMLOutputElement;
use crate::dom::html::htmlselectelement::HTMLSelectElement;
use crate::dom::html::htmltextareaelement::HTMLTextAreaElement;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::Node;

fn lowercase_value(element: &Element, name: &LocalName) -> Option<String> {
    let mut value = element.get_attribute_string_value(name)?;
    value.make_ascii_lowercase();
    Some(value)
}

/// The nearest answer among an element and its ancestors.
fn inherited(element: &Element, name: &str, answer: impl Fn(&str) -> Option<bool>) -> Option<bool> {
    let name = LocalName::from(name);
    element
        .upcast::<Node>()
        .inclusive_ancestors(ShadowIncluding::No)
        .filter_map(crate::dom::bindings::root::DomRoot::downcast::<Element>)
        .find_map(|element| answer(&lowercase_value(&element, &name)?))
}

/// The form that an element inherits its hints from.
/// <https://html.spec.whatwg.org/multipage/#autocapitalize-inheriting-elements>
fn form_value(element: &Element, name: &LocalName) -> Option<String> {
    if !(element.is::<HTMLButtonElement>() ||
        element.is::<HTMLFieldSetElement>() ||
        element.is::<HTMLInputElement>() ||
        element.is::<HTMLOutputElement>() ||
        element.is::<HTMLSelectElement>() ||
        element.is::<HTMLTextAreaElement>())
    {
        return None;
    }
    let form = element.as_maybe_form_control()?.form_owner()?;
    lowercase_value(form.upcast(), name)
}

/// <https://html.spec.whatwg.org/multipage/#dom-draggable>
pub(crate) fn is_draggable(element: &Element) -> bool {
    match lowercase_value(element, &local_name!("draggable")).as_deref() {
        Some("true") => true,
        Some("false") => false,
        _ => {
            element.is::<HTMLImageElement>() ||
                (*element.local_name() == local_name!("a") &&
                    element.has_attribute(&local_name!("href")))
        },
    }
}

/// <https://html.spec.whatwg.org/multipage/#dom-spellcheck>
pub(crate) fn is_spell_checked(element: &Element) -> bool {
    inherited(element, "spellcheck", |value| match value {
        "true" | "" => Some(true),
        "false" => Some(false),
        _ => None,
    })
    .unwrap_or(true)
}

/// <https://html.spec.whatwg.org/multipage/#dom-writingsuggestions>
pub(crate) fn has_writing_suggestions(element: &Element) -> bool {
    inherited(element, "writingsuggestions", |value| Some(value != "false")).unwrap_or(true)
}

/// <https://html.spec.whatwg.org/multipage/#dom-autocapitalize>
pub(crate) fn capitalization(element: &Element) -> &'static str {
    let name = LocalName::from("autocapitalize");
    let hint = |value: String| match &*value {
        "" => None,
        "none" | "off" => Some("none"),
        "words" => Some("words"),
        "characters" => Some("characters"),
        _ => Some("sentences"),
    };
    lowercase_value(element, &name)
        .and_then(hint)
        .or_else(|| form_value(element, &name).and_then(hint))
        .unwrap_or("")
}

/// <https://html.spec.whatwg.org/multipage/#used-autocorrection-state>
pub(crate) fn is_corrected(element: &Element) -> bool {
    if element.downcast::<HTMLInputElement>().is_some_and(|input| {
        matches!(
            *input.input_type(),
            InputType::Url(_) | InputType::Email(_) | InputType::Password(_)
        )
    }) {
        return false;
    }
    let name = LocalName::from("autocorrect");
    let value = lowercase_value(element, &name).or_else(|| form_value(element, &name));
    value.as_deref() != Some("off")
}

/// <https://html.spec.whatwg.org/multipage/#autofill-processing-model>, only the value for scripts.
pub(crate) fn autocomplete(element: &Element) -> DOMString {
    let value = lowercase_value(element, &local_name!("autocomplete")).unwrap_or_default();
    let is_hidden = element
        .downcast::<HTMLInputElement>()
        .is_some_and(|input| matches!(*input.input_type(), InputType::Hidden(_)));
    if is_valid_autocomplete(&value, is_hidden) {
        let tokens: Vec<_> = value.split_ascii_whitespace().collect();
        tokens.join(" ").into()
    } else {
        DOMString::new()
    }
}

/// `value` is in small letters.
fn is_valid_autocomplete(value: &str, is_hidden: bool) -> bool {
    let mut tokens: Vec<_> = value.split_ascii_whitespace().collect();
    if matches!(tokens[..], ["on" | "off"]) {
        return !is_hidden;
    }
    if tokens.last() == Some(&"webauthn") {
        tokens.pop();
    }
    let Some(field) = tokens.pop() else {
        return false;
    };
    let is_contact = match field {
        "name" | "honorific-prefix" | "given-name" | "additional-name" | "family-name" |
        "honorific-suffix" | "nickname" | "username" | "new-password" | "current-password" |
        "one-time-code" | "organization-title" | "organization" | "street-address" |
        "address-line1" | "address-line2" | "address-line3" | "address-level4" |
        "address-level3" | "address-level2" | "address-level1" | "country" | "country-name" |
        "postal-code" | "cc-name" | "cc-given-name" | "cc-additional-name" | "cc-family-name" |
        "cc-number" | "cc-exp" | "cc-exp-month" | "cc-exp-year" | "cc-csc" | "cc-type" |
        "transaction-currency" | "transaction-amount" | "language" | "bday" | "bday-day" |
        "bday-month" | "bday-year" | "sex" | "url" | "photo" => false,
        "tel" | "tel-country-code" | "tel-national" | "tel-area-code" | "tel-local" |
        "tel-local-prefix" | "tel-local-suffix" | "tel-extension" | "email" | "impp" => true,
        _ => return false,
    };
    if is_contact && matches!(tokens.last(), Some(&("home" | "work" | "mobile" | "fax" | "pager")))
    {
        tokens.pop();
    }
    if matches!(tokens.last(), Some(&("shipping" | "billing"))) {
        tokens.pop();
    }
    if tokens.last().is_some_and(|token| token.starts_with("section-")) {
        tokens.pop();
    }
    tokens.is_empty()
}

#[cfg(test)]
mod tests {
    use super::is_valid_autocomplete;

    #[test]
    fn autocomplete_takes_only_known_words_in_order() {
        for valid in [
            "on",
            "off",
            "email",
            "home tel",
            "shipping country",
            "billing work email",
            "section-foo bday",
            "username webauthn",
            "section-login shipping work tel webauthn",
        ] {
            assert!(is_valid_autocomplete(valid, false), "{valid}");
        }
        for wrong in ["", "nonsense", "on email", "home country", "work shipping email", "webauthn"]
        {
            assert!(!is_valid_autocomplete(wrong, false), "{wrong}");
        }
        assert!(!is_valid_autocomplete("on", true));
        assert!(is_valid_autocomplete("email", true));
    }
}
