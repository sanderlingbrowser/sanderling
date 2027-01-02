/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the attributes of ARIA that name other elements, as lists of elements,
//! and what a custom element says about itself through its `ElementInternals`.
//! <https://w3c.github.io/aria/#ARIAMixin>

use html5ever::{LocalName, local_name, ns};
use js::context::JSContext;
use js::conversions::{ConversionResult, FromJSValConvertible};
use js::rust::{HandleValue, MutableHandleValue};
use rustc_hash::FxHashMap;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::NodeBinding::{GetRootNodeOptions, NodeMethods};
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::frozenarray::CachedFrozenArray;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot, UnrootedDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::Node;

/// The lists of one element, or of its internals.
#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct AriaReferences(Vec<AriaReference>);

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct AriaReference {
    #[no_trace]
    attribute: LocalName,
    /// <https://html.spec.whatwg.org/multipage/#explicitly-set-attr-elements>
    given: Option<Vec<Dom<Element>>>,
    /// What the page has got last, and the array: it gets the same one until something changes.
    shown: Vec<Dom<Element>>,
    array: Box<CachedFrozenArray>,
}

impl AriaReferences {
    /// The content attribute has changed, which counts more than what was given before.
    pub(crate) fn forget(&mut self, attribute: &LocalName) {
        if let Some(reference) = self.find(attribute) {
            reference.given = None;
        }
    }

    fn find(&mut self, attribute: &LocalName) -> Option<&mut AriaReference> {
        self.0
            .iter_mut()
            .find(|reference| reference.attribute == *attribute)
    }

    fn entry(&mut self, attribute: &LocalName) -> &mut AriaReference {
        let index = self
            .0
            .iter()
            .position(|reference| reference.attribute == *attribute)
            .unwrap_or_else(|| {
                self.0.push(AriaReference {
                    attribute: attribute.clone(),
                    given: None,
                    shown: Vec::new(),
                    array: Box::new(CachedFrozenArray::new()),
                });
                self.0.len() - 1
            });
        &mut self.0[index]
    }

    pub(crate) fn given(&self, attribute: &LocalName) -> Option<&[Dom<Element>]> {
        self.0
            .iter()
            .find(|reference| reference.attribute == *attribute)?
            .given
            .as_deref()
    }

    pub(crate) fn give(&mut self, attribute: &LocalName, elements: Option<&[DomRoot<Element>]>) {
        if elements.is_none() && self.find(attribute).is_none() {
            return;
        }
        self.entry(attribute).given =
            elements.map(|elements| elements.iter().map(|element| element.as_traced()).collect());
    }

    /// Notes what the page gets now. True if it is not what it got before.
    fn show(&mut self, attribute: &LocalName, elements: &[DomRoot<Element>]) -> bool {
        let entry = self.entry(attribute);
        let is_same = entry.shown.len() == elements.len() &&
            entry
                .shown
                .iter()
                .zip(elements)
                .all(|(old, new)| std::ptr::eq(&**old, &**new));
        if !is_same {
            entry.shown = elements.iter().map(|element| element.as_traced()).collect();
            entry.array.clear();
        }
        !is_same
    }
}

/// A list of elements from a page, or None for null.
pub(crate) fn elements_from_value(
    cx: &mut JSContext,
    value: HandleValue,
) -> Result<Option<Vec<DomRoot<Element>>>, Error> {
    if value.is_null_or_undefined() {
        return Ok(None);
    }
    match Vec::<DomRoot<Element>>::from_jsval(cx, value, ()) {
        Ok(ConversionResult::Success(elements)) => Ok(Some(elements)),
        Ok(ConversionResult::Failure(message)) => Err(Error::Type(message.into_owned())),
        Err(()) => Err(Error::JSFailed),
    }
}

/// Whether an element may be told of another: it must not be in a shadow tree that the first one
/// is not in. <https://html.spec.whatwg.org/multipage/#attr-associated-elements>
fn may_know(element: &Element, other: &Element) -> bool {
    let root = other
        .upcast::<Node>()
        .GetRootNode(&GetRootNodeOptions::empty());
    if *root == *other.upcast::<Node>() {
        return false;
    }
    element
        .upcast::<Node>()
        .inclusive_ancestors(ShadowIncluding::Yes)
        .any(|ancestor| ancestor == root) &&
        element.upcast::<Node>().GetParentNode().is_some()
}

impl Element {
    /// The elements that an attribute such as `aria-labelledby` names. None without the attribute.
    /// <https://html.spec.whatwg.org/multipage/#attr-associated-elements>
    fn attr_associated_elements(
        &self,
        cx: &mut JSContext,
        attribute: &LocalName,
    ) -> Option<Vec<DomRoot<Element>>> {
        let given: Option<Vec<DomRoot<Element>>> = self
            .rare_data()
            .as_ref()
            .and_then(|data| data.aria_references.as_ref())
            .and_then(|references| references.given(attribute))
            .map(|elements| elements.iter().map(|element| element.as_rooted()).collect());
        if let Some(mut elements) = given {
            elements.retain(|element| may_know(self, element));
            return Some(elements);
        }

        let value = self.get_attribute_string_value(attribute)?;
        let ids: Vec<Atom> = value.split_ascii_whitespace().map(Atom::from).collect();
        if ids.is_empty() {
            return Some(Vec::new());
        }
        let mut found: FxHashMap<Atom, DomRoot<Element>> = FxHashMap::default();
        let root = self
            .upcast::<Node>()
            .GetRootNode(&GetRootNodeOptions::empty());
        for node in root.traverse_preorder_unrooted(cx.no_gc(), ShadowIncluding::No) {
            let Some(element) = UnrootedDom::downcast::<Element>(node) else {
                continue;
            };
            if let Some(id) = element.get_id() &&
                ids.contains(&id) &&
                !found.contains_key(&id)
            {
                found.insert(id, element.as_rooted());
                if found.len() == ids.len() {
                    break;
                }
            }
        }
        Some(ids.iter().filter_map(|id| found.get(id).cloned()).collect())
    }

    /// <https://html.spec.whatwg.org/multipage/#reflecting-content-attributes-in-idl-attributes:frozen-array>
    pub(crate) fn aria_elements(
        &self,
        cx: &mut JSContext,
        attribute: &LocalName,
        result: MutableHandleValue,
    ) {
        let elements = self.attr_associated_elements(cx, attribute);
        array_of_elements(cx, elements, result, |cx, show| {
            let mut data = self.ensure_rare_data(cx.no_gc());
            show(data.aria_references.get_or_insert_default());
        }, attribute);
    }

    /// The setter of the above.
    pub(crate) fn set_aria_elements(
        &self,
        cx: &mut JSContext,
        attribute: &LocalName,
        value: HandleValue,
    ) -> ErrorResult {
        match elements_from_value(cx, value)? {
            None => {
                self.remove_attribute_no_return(cx, &ns!(), attribute);
            },
            Some(elements) => {
                self.set_string_attribute(cx, attribute, DOMString::new());
                self.ensure_rare_data(cx.no_gc())
                    .aria_references
                    .get_or_insert_default()
                    .give(attribute, Some(&elements));
            },
        }
        Ok(())
    }
}

/// Gives the page an array of the elements, the one from before if it has the same ones.
pub(crate) fn array_of_elements(
    cx: &mut JSContext,
    elements: Option<Vec<DomRoot<Element>>>,
    mut result: MutableHandleValue,
    with_references: impl Fn(&mut JSContext, &mut dyn FnMut(&mut AriaReferences)),
    attribute: &LocalName,
) {
    let Some(elements) = elements else {
        result.set(js::jsval::NullValue());
        return;
    };
    with_references(cx, &mut |references| {
        references.show(attribute, &elements);
    });
    // The array is made while nothing of the element is borrowed: this may collect garbage.
    let fresh = CachedFrozenArray::new();
    let mut is_known = false;
    with_references(cx, &mut |references| {
        if let Some(value) = references.entry(attribute).array.get() {
            result.set(value);
            is_known = true;
        }
    });
    if is_known {
        return;
    }
    fresh.get_or_init(cx, || elements, result.reborrow());
    let value = result.get();
    with_references(cx, &mut |references| {
        references.entry(attribute).array.set(value);
    });
}

/// Calls a macro with the methods of `ARIAMixin` that are strings, and their attributes.
macro_rules! aria_string_attributes {
    ($with:ident) => {
        $with! {
            GetRole SetRole "role",
            GetAriaAtomic SetAriaAtomic "aria-atomic",
            GetAriaAutoComplete SetAriaAutoComplete "aria-autocomplete",
            GetAriaBrailleLabel SetAriaBrailleLabel "aria-braillelabel",
            GetAriaBrailleRoleDescription SetAriaBrailleRoleDescription "aria-brailleroledescription",
            GetAriaBusy SetAriaBusy "aria-busy",
            GetAriaChecked SetAriaChecked "aria-checked",
            GetAriaColCount SetAriaColCount "aria-colcount",
            GetAriaColIndex SetAriaColIndex "aria-colindex",
            GetAriaColIndexText SetAriaColIndexText "aria-colindextext",
            GetAriaColSpan SetAriaColSpan "aria-colspan",
            GetAriaCurrent SetAriaCurrent "aria-current",
            GetAriaDescription SetAriaDescription "aria-description",
            GetAriaDisabled SetAriaDisabled "aria-disabled",
            GetAriaExpanded SetAriaExpanded "aria-expanded",
            GetAriaHasPopup SetAriaHasPopup "aria-haspopup",
            GetAriaHidden SetAriaHidden "aria-hidden",
            GetAriaInvalid SetAriaInvalid "aria-invalid",
            GetAriaKeyShortcuts SetAriaKeyShortcuts "aria-keyshortcuts",
            GetAriaLabel SetAriaLabel "aria-label",
            GetAriaLevel SetAriaLevel "aria-level",
            GetAriaLive SetAriaLive "aria-live",
            GetAriaModal SetAriaModal "aria-modal",
            GetAriaMultiLine SetAriaMultiLine "aria-multiline",
            GetAriaMultiSelectable SetAriaMultiSelectable "aria-multiselectable",
            GetAriaOrientation SetAriaOrientation "aria-orientation",
            GetAriaPlaceholder SetAriaPlaceholder "aria-placeholder",
            GetAriaPosInSet SetAriaPosInSet "aria-posinset",
            GetAriaPressed SetAriaPressed "aria-pressed",
            GetAriaReadOnly SetAriaReadOnly "aria-readonly",
            GetAriaRelevant SetAriaRelevant "aria-relevant",
            GetAriaRequired SetAriaRequired "aria-required",
            GetAriaRoleDescription SetAriaRoleDescription "aria-roledescription",
            GetAriaRowCount SetAriaRowCount "aria-rowcount",
            GetAriaRowIndex SetAriaRowIndex "aria-rowindex",
            GetAriaRowIndexText SetAriaRowIndexText "aria-rowindextext",
            GetAriaRowSpan SetAriaRowSpan "aria-rowspan",
            GetAriaSelected SetAriaSelected "aria-selected",
            GetAriaSetSize SetAriaSetSize "aria-setsize",
            GetAriaSort SetAriaSort "aria-sort",
            GetAriaValueMax SetAriaValueMax "aria-valuemax",
            GetAriaValueMin SetAriaValueMin "aria-valuemin",
            GetAriaValueNow SetAriaValueNow "aria-valuenow",
            GetAriaValueText SetAriaValueText "aria-valuetext",
        }
    };
}
pub(crate) use aria_string_attributes;

/// The same for those that are lists of elements.
macro_rules! aria_element_lists {
    ($with:ident) => {
        $with! {
            AriaControlsElements SetAriaControlsElements "aria-controls",
            AriaDescribedByElements SetAriaDescribedByElements "aria-describedby",
            AriaDetailsElements SetAriaDetailsElements "aria-details",
            AriaErrorMessageElements SetAriaErrorMessageElements "aria-errormessage",
            AriaFlowToElements SetAriaFlowToElements "aria-flowto",
            AriaLabelledByElements SetAriaLabelledByElements "aria-labelledby",
            AriaOwnsElements SetAriaOwnsElements "aria-owns",
        }
    };
}
pub(crate) use aria_element_lists;
