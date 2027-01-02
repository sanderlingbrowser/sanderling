/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::jsval::UndefinedValue;
use js::rust::MutableHandleValue;
use rustc_hash::FxBuildHasher;
use script_bindings::error::Fallible;
use script_bindings::iterable::Iterable;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::str::USVString;
use servo_arc::Arc as ServoArc;
use style::properties::{ComputedValues, LonghandId, PropertyDeclarationId, PropertyId};
use style::typed_om::ToTyped;
use stylo_atoms::Atom;

use super::cssstyledeclaration::{CSSStyleDeclaration, ENABLED_LONGHAND_PROPERTIES};
use super::cssstylevalue::{CSSStyleValue, StyleValueSource, property_name, shorthand_value};
use crate::dom::bindings::codegen::Bindings::StylePropertyMapReadOnlyBinding::StylePropertyMapReadOnlyMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::trace::HashMapTracedValues;
use crate::dom::element::Element;
use crate::dom::globalscope::GlobalScope;
use crate::dom::node::{Node, NodeTraits};

/// Sanderling: where the values of a map come from.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
enum Source {
    /// The properties that a paint worklet asked for.
    Fixed(HashMapTracedValues<Atom, Dom<CSSStyleValue>, FxBuildHasher>),
    /// The computed style of an element.
    Computed(Dom<Element>),
    /// A `style` attribute or the declarations of a rule.
    Declared(Dom<CSSStyleDeclaration>),
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#stylepropertymapreadonly>
#[dom_struct]
pub(crate) struct StylePropertyMapReadOnly {
    reflector: Reflector,
    source: Source,
}

impl StylePropertyMapReadOnly {
    fn new_inherited<Entries>(entries: Entries) -> StylePropertyMapReadOnly
    where
        Entries: IntoIterator<Item = (Atom, Dom<CSSStyleValue>)>,
    {
        StylePropertyMapReadOnly {
            reflector: Reflector::new(),
            source: Source::Fixed(HashMapTracedValues(entries.into_iter().collect())),
        }
    }

    pub(super) fn new_declared(declaration: &CSSStyleDeclaration) -> StylePropertyMapReadOnly {
        StylePropertyMapReadOnly {
            reflector: Reflector::new(),
            source: Source::Declared(Dom::from_ref(declaration)),
        }
    }

    pub(crate) fn new_computed(cx: &mut JSContext, element: &Element) -> DomRoot<Self> {
        let map = StylePropertyMapReadOnly {
            reflector: Reflector::new(),
            source: Source::Computed(Dom::from_ref(element)),
        };
        reflect_dom_object(cx, Box::new(map), &*element.owner_window())
    }

    pub(crate) fn from_iter<Entries>(
        cx: &mut JSContext,
        global: &GlobalScope,
        entries: Entries,
    ) -> DomRoot<StylePropertyMapReadOnly>
    where
        Entries: IntoIterator<Item = (Atom, String)>,
    {
        let mut keys = Vec::new();
        rooted_vec!(let mut values);
        let iter = entries.into_iter();
        let (lo, _) = iter.size_hint();
        keys.reserve(lo);
        values.reserve(lo);
        for (key, value) in iter {
            let value = CSSStyleValue::new(cx, global, value);
            keys.push(key);
            values.push(Dom::from_ref(&*value));
        }
        let iter = keys.into_iter().zip(values.iter().cloned());
        reflect_dom_object(
            cx,
            Box::new(StylePropertyMapReadOnly::new_inherited(iter)),
            global,
        )
    }

    /// The declarations, if it is not a map of computed values.
    pub(super) fn declaration(&self) -> Option<&CSSStyleDeclaration> {
        match &self.source {
            Source::Declared(declaration) => Some(declaration),
            _ => None,
        }
    }

    /// All values of a property, or none if it is not there.
    fn values(&self, cx: &mut JSContext, property: &PropertyId) -> Vec<DomRoot<CSSStyleValue>> {
        let source = match &self.source {
            Source::Fixed(entries) => {
                return entries
                    .get(&Atom::from(&*property_name(property)))
                    .map(|value| value.as_rooted())
                    .into_iter()
                    .collect();
            },
            Source::Declared(declaration) => declaration.declared_value(property),
            Source::Computed(element) => self.computed_value(cx, element, property),
        };
        let global = self.global();
        match source {
            Some(source) => source.reify(cx, &global, property),
            None => vec![],
        }
    }

    fn computed_style(
        &self,
        cx: &mut JSContext,
        element: &Element,
    ) -> Option<ServoArc<ComputedValues>> {
        if !element.upcast::<Node>().is_in_flat_tree(cx.no_gc()) {
            return None;
        }
        element.style(cx)
    }

    fn computed_value(
        &self,
        cx: &mut JSContext,
        element: &Element,
        property: &PropertyId,
    ) -> Option<StyleValueSource> {
        let node = element.upcast::<Node>();
        if !node.is_in_flat_tree(cx.no_gc()) {
            return None;
        }
        let resolved_text = || {
            let window = element.owner_window();
            let address = node.to_trusted_node_address();
            let text = window.resolved_style_query(address, None, property.clone());
            text.to_string()
        };
        let longhand_or_custom = match property.as_shorthand() {
            Ok(shorthand) => {
                let text = resolved_text();
                if text.is_empty() {
                    return None;
                }
                let typed = element.style(cx).and_then(|style| {
                    shorthand_value(
                        shorthand,
                        |longhand| {
                            style.computed_value_to_string(PropertyDeclarationId::Longhand(longhand))
                        },
                        |longhand| style.property_value_to_typed_value_list(longhand),
                    )
                });
                return Some(StyleValueSource::new(typed, || text));
            },
            Err(longhand_or_custom) => longhand_or_custom,
        };
        let Some(style) = element.style(cx) else {
            // In a subtree that is not shown.
            let text = resolved_text();
            return (!text.is_empty())
                .then(|| StyleValueSource::parse(&self.global(), property, text));
        };
        match longhand_or_custom {
            // These compute to pairs, which have no class. The web platform tests want that only
            // for the physical corners.
            PropertyDeclarationId::Longhand(
                LonghandId::BorderTopLeftRadius |
                LonghandId::BorderTopRightRadius |
                LonghandId::BorderBottomLeftRadius |
                LonghandId::BorderBottomRightRadius,
            ) => Some(StyleValueSource::new(None, || {
                style.computed_value_to_string(longhand_or_custom)
            })),
            PropertyDeclarationId::Longhand(longhand) => Some(StyleValueSource::new(
                style.property_value_to_typed_value_list(longhand),
                || style.computed_value_to_string(longhand_or_custom),
            )),
            PropertyDeclarationId::Custom(name) => {
                let properties = style.custom_properties();
                let value = properties
                    .inherited
                    .get(name)
                    .or_else(|| properties.non_inherited.get(name))?;
                let text = || style.computed_value_to_string(longhand_or_custom);
                Some(if value.as_universal().is_some() {
                    StyleValueSource::unparsed(text())
                } else {
                    StyleValueSource::new(value.to_typed_value_list(), text)
                })
            },
        }
    }

    /// The names of the custom properties in the order in which a map has them.
    fn custom_properties(style: &ComputedValues) -> Vec<Atom> {
        let properties = style.custom_properties();
        let mut names = vec![];
        for map in [&properties.inherited, &properties.non_inherited] {
            for index in 0..map.len() {
                if let Some((name, Some(_))) = map.get_index(index) {
                    names.push(name.clone());
                }
            }
        }
        names.sort_unstable_by(|a, b| (**a).cmp(&**b));
        names
    }

    fn property_at(&self, cx: &mut JSContext, index: usize) -> Option<PropertyId> {
        match &self.source {
            Source::Fixed(entries) => {
                // <https://drafts.css-houdini.org/css-typed-om-1/#the-stylepropertymap>
                let mut keys: Vec<&Atom> = entries.0.keys().collect();
                keys.sort_unstable_by_key(|key| (key.starts_with("--"), &***key));
                PropertyId::parse_enabled_for_all_content(keys.get(index)?).ok()
            },
            Source::Declared(declaration) => declaration.declared_property_id(index),
            Source::Computed(element) => match ENABLED_LONGHAND_PROPERTIES.get(index) {
                Some(longhand) => Some(PropertyId::NonCustom((*longhand).into())),
                None => {
                    let style = self.computed_style(cx, element)?;
                    let index = index - ENABLED_LONGHAND_PROPERTIES.len();
                    let name = Self::custom_properties(&style).into_iter().nth(index)?;
                    Some(PropertyId::Custom(name))
                },
            },
        }
    }
}

impl Iterable for StylePropertyMapReadOnly {
    type Key = USVString;
    type Value = Vec<DomRoot<CSSStyleValue>>;

    fn get_iterable_length(&self, cx: &mut JSContext) -> u32 {
        self.Size(cx)
    }

    fn get_value_at_index(&self, cx: &mut JSContext, index: u32) -> Self::Value {
        match self.property_at(cx, index as usize) {
            Some(property) => self.values(cx, &property),
            None => vec![],
        }
    }

    fn get_key_at_index(&self, cx: &mut JSContext, index: u32) -> USVString {
        let property = self.property_at(cx, index as usize);
        USVString(property.map_or_else(String::new, |property| {
            property_name(&property).into_owned()
        }))
    }
}

impl StylePropertyMapReadOnlyMethods<crate::DomTypeHolder> for StylePropertyMapReadOnly {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-stylepropertymapreadonly-get>
    fn Get(
        &self,
        cx: &mut JSContext,
        property: USVString,
        mut rval: MutableHandleValue,
    ) -> Fallible<()> {
        let property = CSSStyleValue::property(&property)?;
        match self.values(cx, &property).first() {
            Some(value) => value.to_jsval(cx, rval),
            None => rval.set(UndefinedValue()),
        }
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-stylepropertymapreadonly-getall>
    fn GetAll(
        &self,
        cx: &mut JSContext,
        property: USVString,
    ) -> Fallible<Vec<DomRoot<CSSStyleValue>>> {
        let property = CSSStyleValue::property(&property)?;
        Ok(self.values(cx, &property))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-stylepropertymapreadonly-has>
    fn Has(&self, cx: &mut JSContext, property: USVString) -> Fallible<bool> {
        let property = CSSStyleValue::property(&property)?;
        Ok(match &self.source {
            Source::Fixed(entries) => entries.contains_key(&Atom::from(&*property_name(&property))),
            Source::Declared(declaration) => declaration.declared_value(&property).is_some(),
            Source::Computed(element) => self.computed_value(cx, element, &property).is_some(),
        })
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-stylepropertymapreadonly-size>
    fn Size(&self, cx: &mut JSContext) -> u32 {
        match &self.source {
            Source::Fixed(entries) => entries.0.len() as u32,
            Source::Declared(declaration) => declaration.declared_properties(),
            Source::Computed(element) => {
                if !element.upcast::<Node>().is_in_flat_tree(cx.no_gc()) {
                    return 0;
                }
                let custom = self
                    .computed_style(cx, element)
                    .map_or(0, |style| Self::custom_properties(&style).len());
                (ENABLED_LONGHAND_PROPERTIES.len() + custom) as u32
            },
        }
    }
}
