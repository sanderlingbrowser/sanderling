/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGStringListBinding::SVGStringListMethods;
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::SVGElement;

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGStringList>
///
/// The attribute of the element decides. The items are kept, as an empty attribute can mean that
/// there is none, or that there is an empty one.
#[dom_struct]
pub(crate) struct SVGStringList {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    #[no_trace]
    name: LocalName,
    has_commas: bool,
    items: DomRefCell<Vec<String>>,
    /// The value of the attribute that `items` stands for.
    value: DomRefCell<Option<String>>,
}

impl SVGStringList {
    /// A list for the attribute `name`, whose items have commas or white space between them.
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
        has_commas: bool,
    ) -> DomRoot<SVGStringList> {
        reflect_dom_object(
            cx,
            Box::new(SVGStringList {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name,
                has_commas,
                items: Default::default(),
                value: Default::default(),
            }),
            &*element.owner_window(),
        )
    }

    fn read(&self) {
        let element = self.element.upcast::<Element>();
        let value = element
            .get_attribute_string_value(&self.name)
            .map(|value| value.to_string());
        if *self.value.borrow() == value {
            return;
        }
        *self.items.borrow_mut() = match &value {
            None => Vec::new(),
            Some(value) if self.has_commas => value
                .split(',')
                .map(|item| item.trim_ascii().to_owned())
                .collect(),
            Some(value) => value.split_ascii_whitespace().map(str::to_owned).collect(),
        };
        *self.value.borrow_mut() = value;
    }

    /// Changes the list, unless there is nothing at `index`.
    fn change<T>(
        &self,
        cx: &mut JSContext,
        index: u32,
        change: impl FnOnce(&mut Vec<String>, usize) -> T,
    ) -> Fallible<T> {
        self.read();
        let index = index as usize;
        if index >= self.items.borrow().len() {
            return Err(Error::IndexSize(None));
        }
        let result = change(&mut self.items.borrow_mut(), index);
        self.write(cx);
        Ok(result)
    }

    fn write(&self, cx: &mut JSContext) {
        let separator = if self.has_commas { "," } else { " " };
        let value = self.items.borrow().join(separator);
        *self.value.borrow_mut() = Some(value.clone());
        let element = self.element.upcast::<Element>();
        element.set_string_attribute(cx, &self.name, value.into());
    }
}

impl SVGStringListMethods<crate::DomTypeHolder> for SVGStringList {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__length>
    fn Length(&self) -> u32 {
        self.read();
        self.items.borrow().len() as u32
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__numberOfItems>
    fn NumberOfItems(&self) -> u32 {
        self.Length()
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__clear>
    fn Clear(&self, cx: &mut JSContext) -> ErrorResult {
        self.items.borrow_mut().clear();
        self.write(cx);
        Ok(())
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__initialize>
    fn Initialize(&self, cx: &mut JSContext, item: DOMString) -> Fallible<DOMString> {
        *self.items.borrow_mut() = vec![item.to_string()];
        self.write(cx);
        Ok(item)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__getItem>
    fn GetItem(&self, index: u32) -> Fallible<DOMString> {
        self.IndexedGetter(index).ok_or(Error::IndexSize(None))
    }

    /// <https://svgwg.org/svg2-draft/types.html#ListInterfaces>
    fn IndexedGetter(&self, index: u32) -> Option<DOMString> {
        self.read();
        let items = self.items.borrow();
        items.get(index as usize).map(|item| item.clone().into())
    }

    /// <https://svgwg.org/svg2-draft/types.html#ListInterfaces>
    fn IndexedSetter(&self, cx: &mut JSContext, index: u32, item: DOMString) -> ErrorResult {
        self.ReplaceItem(cx, item, index).map(|_| ())
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__insertItemBefore>
    fn InsertItemBefore(
        &self,
        cx: &mut JSContext,
        item: DOMString,
        index: u32,
    ) -> Fallible<DOMString> {
        self.read();
        {
            let mut items = self.items.borrow_mut();
            let index = (index as usize).min(items.len());
            items.insert(index, item.to_string());
        }
        self.write(cx);
        Ok(item)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__replaceItem>
    fn ReplaceItem(&self, cx: &mut JSContext, item: DOMString, index: u32) -> Fallible<DOMString> {
        let text = item.to_string();
        self.change(cx, index, |items, index| items[index] = text)?;
        Ok(item)
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__removeItem>
    fn RemoveItem(&self, cx: &mut JSContext, index: u32) -> Fallible<DOMString> {
        let item = self.change(cx, index, |items, index| items.remove(index))?;
        Ok(item.into())
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__appendItem>
    fn AppendItem(&self, cx: &mut JSContext, item: DOMString) -> Fallible<DOMString> {
        self.InsertItemBefore(cx, item, u32::MAX)
    }
}
