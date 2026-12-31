/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::{LocalName, ns};
use js::context::{JSContext, NoGC};
use script_bindings::reflector::{Reflector, reflect_dom_object};
use style::attr::AttrValue;
use style::str::HTML_SPACE_CHARACTERS;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::DOMTokenListBinding::DOMTokenListMethods;
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::node::{Node, NodeTraits};

#[dom_struct]
pub(crate) struct DOMTokenList {
    reflector_: Reflector,
    element: Dom<Element>,
    #[no_trace]
    local_name: LocalName,
    #[no_trace]
    supported_tokens: Option<Vec<Atom>>,
}

impl DOMTokenList {
    pub(crate) fn new_inherited(
        element: &Element,
        local_name: LocalName,
        supported_tokens: Option<Vec<Atom>>,
    ) -> DOMTokenList {
        DOMTokenList {
            reflector_: Reflector::new(),
            element: Dom::from_ref(element),
            local_name,
            supported_tokens,
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        element: &Element,
        local_name: &LocalName,
        supported_tokens: Option<Vec<Atom>>,
    ) -> DomRoot<DOMTokenList> {
        reflect_dom_object(
            cx,
            Box::new(DOMTokenList::new_inherited(
                element,
                local_name.clone(),
                supported_tokens,
            )),
            &*element.owner_window(),
        )
    }

    fn validate_token(token: &DOMString) -> ErrorResult {
        let token = token.str();
        if token.is_empty() {
            return Err(Error::Syntax(Some("Token is empty".into())));
        }
        if token.find(HTML_SPACE_CHARACTERS).is_some() {
            return Err(Error::InvalidCharacter(Some(
                "Token contains whitespace".into(),
            )));
        }
        Ok(())
    }

    /// Sanderling: whether `raw` is already the exact ordered-set serialization of `tokens`.
    fn is_normalized_token_string(raw: &str, tokens: &[Atom]) -> bool {
        let Some((first, rest)) = tokens.split_first() else {
            return raw.is_empty();
        };
        let Some(mut rem) = raw.strip_prefix(&**first) else {
            return false;
        };
        for token in rest {
            let Some(after_space) = rem.strip_prefix(' ') else {
                return false;
            };
            let Some(after_token) = after_space.strip_prefix(&**token) else {
                return false;
            };
            rem = after_token;
        }
        rem.is_empty()
    }

    /// Sanderling: whether skipping a no-op attribute write is unobservable (no mutation
    /// observers, edit history recording, custom element callbacks, or live devtools updates).
    fn can_skip_noop_update(&self, no_gc: &NoGC) -> bool {
        let window = self.element.owner_window_unrooted(no_gc);
        if window.get_exists_mut_observer() || self.element.is_custom() {
            return false;
        }
        #[cfg(feature = "devtools")]
        if window.live_devtools_updates() {
            return false;
        }
        !self
            .element
            .upcast::<Node>()
            .owner_doc_unrooted(no_gc)
            .edit_history()
            .borrow()
            .is_recording()
    }

    fn check_token_exceptions(&self, token: &DOMString) -> Fallible<Atom> {
        let token = token.str();
        match &*token {
            "" => Err(Error::Syntax(Some("Token is empty".into()))),
            slice if slice.find(HTML_SPACE_CHARACTERS).is_some() => Err(Error::InvalidCharacter(
                Some("Token contains whitespace".into()),
            )),
            slice => Ok(Atom::from(slice)),
        }
    }

    /// <https://dom.spec.whatwg.org/#concept-dtl-update>
    fn perform_update_steps(&self, cx: &mut JSContext, atoms: Vec<Atom>) {
        // Step 1
        if !self.element.has_attribute(&self.local_name) && atoms.is_empty() {
            return;
        }
        // step 2
        self.element
            .set_attribute(cx, &self.local_name, atoms.into())
    }

    /// <https://dom.spec.whatwg.org/#concept-domtokenlist-validation>
    fn validation_steps(&self, token: &str) -> Fallible<bool> {
        match &self.supported_tokens {
            None => Err(Error::Type(
                c"This attribute has no supported tokens".to_owned(),
            )),
            Some(supported_tokens) => {
                let token = Atom::from(token).to_ascii_lowercase();
                if supported_tokens.contains(&token) {
                    return Ok(true);
                }
                Ok(false)
            },
        }
    }
}

/// <https://dom.spec.whatwg.org/#domtokenlist>
impl DOMTokenListMethods<crate::DomTypeHolder> for DOMTokenList {
    /// <https://dom.spec.whatwg.org/#dom-domtokenlist-length>
    fn Length(&self) -> u32 {
        self.element
            .with_tokenlist_attribute(&self.local_name, |tokens| tokens.len() as u32)
            .unwrap_or(0)
    }

    /// <https://dom.spec.whatwg.org/#dom-domtokenlist-item>
    fn Item(&self, index: u32) -> Option<DOMString> {
        self.element
            .with_tokenlist_attribute(&self.local_name, |tokens| {
                tokens
                    .get(index as usize)
                    .map(|token| DOMString::from(&**token))
            })
            .flatten()
    }

    /// <https://dom.spec.whatwg.org/#dom-domtokenlist-contains>
    fn Contains(&self, token: DOMString) -> bool {
        self.element
            .any_tokenlist_attribute(&self.local_name, |atom| **atom == *token)
    }

    /// <https://dom.spec.whatwg.org/#dom-domtokenlist-add>
    fn Add(&self, cx: &mut JSContext, tokens: Vec<DOMString>) -> ErrorResult {
        for token in &tokens {
            Self::validate_token(token)?;
        }
        // Sanderling: inspect tokens in-place to short-circuit no-op `add()` calls without
        // cloning `Vec<Atom>`, interning `Atom`s, or triggering attribute restyling.
        let new_atoms = {
            let no_gc = cx.no_gc();
            self.element.with_attribute(&ns!(), &self.local_name, |attr| {
                let value = attr.value();
                let AttrValue::TokenList(ref serialized, ref existing) = *value else {
                    unreachable!("Expected an AttrValue::TokenList");
                };
                let all_present = tokens.iter().all(|token| {
                    let s = token.str();
                    existing.iter().any(|atom| &**atom == &*s)
                });
                if all_present &&
                    serialized
                        .get()
                        .is_none_or(|raw| Self::is_normalized_token_string(raw, existing)) &&
                    self.can_skip_noop_update(no_gc)
                {
                    return None;
                }
                let mut atoms = existing.clone();
                for token in &tokens {
                    let atom = Atom::from(&*token.str());
                    if !atoms.contains(&atom) {
                        atoms.push(atom);
                    }
                }
                Some(atoms)
            })
        };
        match new_atoms {
            Some(None) => Ok(()),
            Some(Some(atoms)) => {
                self.perform_update_steps(cx, atoms);
                Ok(())
            },
            None => {
                if tokens.is_empty() {
                    return Ok(());
                }
                let mut atoms = Vec::with_capacity(tokens.len());
                for token in &tokens {
                    let atom = Atom::from(&*token.str());
                    if !atoms.contains(&atom) {
                        atoms.push(atom);
                    }
                }
                self.perform_update_steps(cx, atoms);
                Ok(())
            },
        }
    }

    /// <https://dom.spec.whatwg.org/#dom-domtokenlist-remove>
    fn Remove(&self, cx: &mut JSContext, tokens: Vec<DOMString>) -> ErrorResult {
        for token in &tokens {
            Self::validate_token(token)?;
        }
        // Sanderling: inspect tokens in-place to short-circuit no-op `remove()` calls without
        // cloning `Vec<Atom>`, interning `Atom`s, or triggering attribute restyling.
        let new_atoms = {
            let no_gc = cx.no_gc();
            self.element.with_attribute(&ns!(), &self.local_name, |attr| {
                let value = attr.value();
                let AttrValue::TokenList(ref serialized, ref existing) = *value else {
                    unreachable!("Expected an AttrValue::TokenList");
                };
                let any_present = tokens.iter().any(|token| {
                    let s = token.str();
                    existing.iter().any(|atom| &**atom == &*s)
                });
                if !any_present &&
                    serialized
                        .get()
                        .is_none_or(|raw| Self::is_normalized_token_string(raw, existing)) &&
                    self.can_skip_noop_update(no_gc)
                {
                    return None;
                }
                let mut atoms = existing.clone();
                for token in &tokens {
                    let s = token.str();
                    if let Some(index) = atoms.iter().position(|atom| &**atom == &*s) {
                        atoms.remove(index);
                    }
                }
                Some(atoms)
            })
        };
        // If the attribute does not exist (`None`), `perform_update_steps` is always a no-op
        // because `!has_attribute && atoms.is_empty()`.
        if let Some(Some(atoms)) = new_atoms {
            self.perform_update_steps(cx, atoms);
        }
        Ok(())
    }

    /// <https://dom.spec.whatwg.org/#dom-domtokenlist-toggle>
    fn Toggle(&self, cx: &mut JSContext, token: DOMString, force: Option<bool>) -> Fallible<bool> {
        let token = self.check_token_exceptions(&token)?;
        // Sanderling: inspect tokens in-place to short-circuit no-op toggles without cloning `Vec<Atom>`.
        enum Action {
            Return(bool),
            Remove(Vec<Atom>, usize),
            Push(Vec<Atom>),
        }
        let action = self
            .element
            .with_tokenlist_attribute(&self.local_name, |tokens| {
                match tokens.iter().position(|atom| *atom == token) {
                    Some(index) => match force {
                        Some(true) => Action::Return(true),
                        _ => Action::Remove(tokens.to_vec(), index),
                    },
                    None => match force {
                        Some(false) => Action::Return(false),
                        _ => Action::Push(tokens.to_vec()),
                    },
                }
            })
            .unwrap_or_else(|| match force {
                Some(false) => Action::Return(false),
                _ => Action::Push(Vec::new()),
            });

        match action {
            Action::Return(result) => Ok(result),
            Action::Remove(mut atoms, index) => {
                atoms.remove(index);
                self.perform_update_steps(cx, atoms);
                Ok(false)
            },
            Action::Push(mut atoms) => {
                atoms.push(token);
                self.perform_update_steps(cx, atoms);
                Ok(true)
            },
        }
    }

    /// <https://dom.spec.whatwg.org/#dom-domtokenlist-value>
    fn Value(&self) -> DOMString {
        self.element.get_string_attribute(&self.local_name)
    }

    /// <https://dom.spec.whatwg.org/#dom-domtokenlist-value>
    fn SetValue(&self, cx: &mut JSContext, value: DOMString) {
        self.element
            .set_tokenlist_attribute(cx, &self.local_name, value);
    }

    /// <https://dom.spec.whatwg.org/#dom-domtokenlist-replace>
    fn Replace(
        &self,
        cx: &mut JSContext,
        token: DOMString,
        new_token: DOMString,
    ) -> Fallible<bool> {
        if token.is_empty() || new_token.is_empty() {
            // Step 1.
            return Err(Error::Syntax(Some("Token is empty".into())));
        }
        if token.contains_html_space_characters() || new_token.contains_html_space_characters() {
            // Step 2.
            return Err(Error::InvalidCharacter(Some(
                "Token contains whitespace".into(),
            )));
        }
        // Steps 3-4.
        let token = Atom::from(token);
        // Sanderling: check membership in-place to avoid cloning `Vec<Atom>` on no-op replace.
        let Some((mut atoms, pos)) = self
            .element
            .with_tokenlist_attribute(&self.local_name, |tokens| {
                tokens
                    .iter()
                    .position(|atom| *atom == token)
                    .map(|pos| (tokens.to_vec(), pos))
            })
            .flatten()
        else {
            return Ok(false);
        };
        let new_token = Atom::from(new_token);
        match atoms.iter().position(|atom| *atom == new_token) {
            Some(redundant_pos) if redundant_pos > pos => {
                // The replacement is already in the list, later,
                // so we perform the replacement and remove the
                // later copy.
                atoms[pos] = new_token;
                atoms.remove(redundant_pos);
            },
            Some(redundant_pos) if redundant_pos < pos => {
                // The replacement is already in the list, earlier,
                // so we remove the index where we'd be putting the
                // later copy.
                atoms.remove(pos);
            },
            Some(_) => {
                // Else we are replacing the token with itself, nothing to change
            },
            None => {
                // The replacement is not in the list already
                atoms[pos] = new_token;
            },
        }

        // Step 5.
        self.perform_update_steps(cx, atoms);
        Ok(true)
    }

    /// <https://dom.spec.whatwg.org/#dom-domtokenlist-supports>
    fn Supports(&self, token: DOMString) -> Fallible<bool> {
        self.validation_steps(&token.str())
    }

    // check-tidy: no specs after this line
    fn IndexedGetter(&self, index: u32) -> Option<DOMString> {
        self.Item(index)
    }
}
