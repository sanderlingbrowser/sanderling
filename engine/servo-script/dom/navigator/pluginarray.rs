/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::PluginArrayBinding::PluginArrayMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;
use crate::dom::plugin::{PLUGINS, Plugin};

#[dom_struct]
pub(crate) struct PluginArray {
    reflector_: Reflector,
    items: Vec<Dom<Plugin>>,
}

impl PluginArray {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<PluginArray> {
        rooted_vec!(let mut items);
        for name in PLUGINS {
            items.push(Dom::from_ref(&*Plugin::new(cx, global, name)));
        }
        let array = PluginArray {
            reflector_: Reflector::new(),
            items: items.iter().map(|item| Dom::from_ref(&**item)).collect(),
        };
        reflect_dom_object(cx, Box::new(array), global)
    }

    pub(crate) fn item(&self, index: usize) -> Option<DomRoot<Plugin>> {
        self.items.get(index).map(|item| item.as_rooted())
    }
}

impl PluginArrayMethods<crate::DomTypeHolder> for PluginArray {
    /// <https://html.spec.whatwg.org/multipage/#dom-pluginarray-refresh>
    fn Refresh(&self, _reload: bool) {}

    /// <https://html.spec.whatwg.org/multipage/#dom-pluginarray-length>
    fn Length(&self) -> u32 {
        self.items.len() as u32
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-pluginarray-item>
    fn Item(&self, index: u32) -> Option<DomRoot<Plugin>> {
        self.item(index as usize)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-pluginarray-nameditem>
    fn NamedItem(&self, name: DOMString) -> Option<DomRoot<Plugin>> {
        self.item(PLUGINS.iter().position(|known| name == *known)?)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-pluginarray-item>
    fn IndexedGetter(&self, index: u32) -> Option<DomRoot<Plugin>> {
        self.item(index as usize)
    }

    // check-tidy: no specs after this line
    fn NamedGetter(&self, name: DOMString) -> Option<DomRoot<Plugin>> {
        self.item(PLUGINS.iter().position(|known| name == *known)?)
    }

    /// <https://heycam.github.io/webidl/#dfn-supported-property-names>
    fn SupportedPropertyNames(&self, _: &NoGC) -> Vec<DOMString> {
        PLUGINS.iter().map(|name| (*name).into()).collect()
    }
}
