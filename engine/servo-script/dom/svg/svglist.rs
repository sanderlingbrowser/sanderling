/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what the lists of the SVG DOM have in common.
//! <https://svgwg.org/svg2-draft/types.html#ListInterfaces>
//!
//! The attribute of the element decides. The objects for its items are kept, so that changes to
//! them reach the attribute, and take over the values if something else changes it.
//!
//! A list has the fields `element`, `items`, `value` (the attribute that `items` stands for) and
//! `is_animated`, and the methods `name`, `parse`, `text` and `new_item`. An item has the methods
//! `list`, `set_list`, `contents` and `take_over`.

/// Defines the methods of a list, without those that scripts call.
macro_rules! svg_list {
    ($list:ident, $item:ident) => {
        impl $list {
            /// Reads the attribute, if it has changed.
            #[cfg_attr(crown, allow(crown::unrooted_must_root))]
            pub(crate) fn read(&self, cx: &mut js::context::JSContext) {
                let element = self.element.upcast::<crate::dom::element::Element>();
                let name = self.name();
                let value = if self.is_animated {
                    crate::dom::svg::svgelement::drawn_attribute(element, &name)
                } else {
                    element
                        .get_attribute_string_value(&name)
                        .map(|value| value.to_string())
                };
                if *self.value.borrow() == value {
                    return;
                }
                let contents = self.parse(value.as_deref().unwrap_or_default());
                *self.value.borrow_mut() = value;
                while self.len() > contents.len() {
                    self.take(self.len() - 1);
                }
                for (index, contents) in contents.into_iter().enumerate() {
                    let known = self.at(index);
                    if let Some(item) = known {
                        item.take_over(cx, contents);
                        continue;
                    }
                    let item = self.new_item(cx, contents);
                    item.set_list(Some(self));
                    self.items
                        .borrow_mut()
                        .push(crate::dom::bindings::root::Dom::from_ref(&item));
                }
            }

            /// Writes the attribute after a change.
            pub(crate) fn write(&self, cx: &mut js::context::JSContext) {
                if self.is_animated {
                    return;
                }
                let value = self.text();
                *self.value.borrow_mut() = Some(value.clone());
                let element = self.element.upcast::<crate::dom::element::Element>();
                element.set_string_attribute(cx, &self.name(), value.into());
            }

            pub(crate) fn check_writable(&self) -> crate::dom::bindings::error::ErrorResult {
                if self.is_animated {
                    return Err(crate::dom::bindings::error::Error::NoModificationAllowed(None));
                }
                Ok(())
            }

            /// The item itself, or a copy if it is in a list or an attribute already.
            fn own(&self, cx: &mut js::context::JSContext, item: &$item) -> DomRoot<$item> {
                if item.is_in_use() {
                    let contents = item.contents();
                    self.new_item(cx, contents)
                } else {
                    DomRoot::from_ref(item)
                }
            }

            fn at(&self, index: usize) -> Option<DomRoot<$item>> {
                let items = self.items.borrow();
                items.get(index).map(|item| DomRoot::from_ref(&**item))
            }

            fn len(&self) -> usize {
                self.items.borrow().len()
            }

            #[cfg_attr(crown, allow(crown::unrooted_must_root))]
            fn take(&self, index: usize) -> DomRoot<$item> {
                let item = self.items.borrow_mut().remove(index);
                item.set_list(None);
                DomRoot::from_ref(&*item)
            }

            fn put(&self, index: usize, item: &$item) {
                item.set_list(Some(self));
                self.items
                    .borrow_mut()
                    .insert(index, crate::dom::bindings::root::Dom::from_ref(item));
            }
        }
    };
}

/// Defines the methods of a list that scripts call.
macro_rules! svg_list_methods {
    ($item:ident) => {
        /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__length>
        fn Length(&self, cx: &mut js::context::JSContext) -> u32 {
            self.read(cx);
            self.len() as u32
        }

        /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__numberOfItems>
        fn NumberOfItems(&self, cx: &mut js::context::JSContext) -> u32 {
            self.Length(cx)
        }

        /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__clear>
        fn Clear(
            &self,
            cx: &mut js::context::JSContext,
        ) -> crate::dom::bindings::error::ErrorResult {
            self.check_writable()?;
            self.read(cx);
            while self.len() > 0 {
                self.take(self.len() - 1);
            }
            self.write(cx);
            Ok(())
        }

        /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__initialize>
        fn Initialize(
            &self,
            cx: &mut js::context::JSContext,
            item: &$item,
        ) -> crate::dom::bindings::error::Fallible<DomRoot<$item>> {
            self.check_writable()?;
            self.read(cx);
            let item = self.own(cx, item);
            while self.len() > 0 {
                self.take(self.len() - 1);
            }
            self.put(0, &item);
            self.write(cx);
            Ok(item)
        }

        /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__getItem>
        fn GetItem(
            &self,
            cx: &mut js::context::JSContext,
            index: u32,
        ) -> crate::dom::bindings::error::Fallible<DomRoot<$item>> {
            self.IndexedGetter(cx, index)
                .ok_or(crate::dom::bindings::error::Error::IndexSize(None))
        }

        /// <https://svgwg.org/svg2-draft/types.html#ListInterfaces>
        fn IndexedGetter(
            &self,
            cx: &mut js::context::JSContext,
            index: u32,
        ) -> Option<DomRoot<$item>> {
            self.read(cx);
            self.at(index as usize)
        }

        /// <https://svgwg.org/svg2-draft/types.html#ListInterfaces>
        fn IndexedSetter(
            &self,
            cx: &mut js::context::JSContext,
            index: u32,
            item: &$item,
        ) -> crate::dom::bindings::error::ErrorResult {
            self.ReplaceItem(cx, item, index).map(|_| ())
        }

        /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__insertItemBefore>
        fn InsertItemBefore(
            &self,
            cx: &mut js::context::JSContext,
            item: &$item,
            index: u32,
        ) -> crate::dom::bindings::error::Fallible<DomRoot<$item>> {
            self.check_writable()?;
            self.read(cx);
            let item = self.own(cx, item);
            self.put((index as usize).min(self.len()), &item);
            self.write(cx);
            Ok(item)
        }

        /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__replaceItem>
        fn ReplaceItem(
            &self,
            cx: &mut js::context::JSContext,
            item: &$item,
            index: u32,
        ) -> crate::dom::bindings::error::Fallible<DomRoot<$item>> {
            self.check_writable()?;
            self.read(cx);
            if index as usize >= self.len() {
                return Err(crate::dom::bindings::error::Error::IndexSize(None));
            }
            let item = self.own(cx, item);
            self.take(index as usize);
            self.put(index as usize, &item);
            self.write(cx);
            Ok(item)
        }

        /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__removeItem>
        fn RemoveItem(
            &self,
            cx: &mut js::context::JSContext,
            index: u32,
        ) -> crate::dom::bindings::error::Fallible<DomRoot<$item>> {
            self.check_writable()?;
            self.read(cx);
            if index as usize >= self.len() {
                return Err(crate::dom::bindings::error::Error::IndexSize(None));
            }
            let item = self.take(index as usize);
            self.write(cx);
            Ok(item)
        }

        /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__appendItem>
        fn AppendItem(
            &self,
            cx: &mut js::context::JSContext,
            item: &$item,
        ) -> crate::dom::bindings::error::Fallible<DomRoot<$item>> {
            self.InsertItemBefore(cx, item, u32::MAX)
        }
    };
}

pub(crate) use {svg_list, svg_list_methods};

/// The parts of an attribute that are separated by white space, or by one comma with white space
/// around it. Nothing if there are commas too many.
pub(crate) fn split_list(value: &str) -> Option<Vec<&str>> {
    if value.trim_ascii().is_empty() {
        return Some(Vec::new());
    }
    let mut parts = Vec::new();
    for group in value.split(',') {
        let before = parts.len();
        parts.extend(group.split_ascii_whitespace());
        if parts.len() == before {
            return None;
        }
    }
    Some(parts)
}
