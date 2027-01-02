/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::like::Maplike;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::audio::audioparam::AudioParam;
use crate::dom::bindings::codegen::Bindings::AudioWorkletNodeBinding::AudioParamMapMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::window::Window;

/// <https://webaudio.github.io/web-audio-api/#audioparammap>
#[dom_struct]
pub(crate) struct AudioParamMap {
    reflector_: Reflector,
    entries: DomRefCell<Vec<(String, Dom<AudioParam>)>>,
}

impl AudioParamMap {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        entries: Vec<(String, DomRoot<AudioParam>)>,
    ) -> DomRoot<AudioParamMap> {
        let map = Box::new(AudioParamMap {
            reflector_: Reflector::new(),
            entries: Default::default(),
        });
        let map = reflect_dom_object(cx, map, window);
        map.entries.borrow_mut().extend(
            entries.into_iter().map(|(name, parameter)| (name, Dom::from_ref(&*parameter))),
        );
        map
    }
}

impl Maplike for AudioParamMap {
    type Key = DOMString;
    type Value = DomRoot<AudioParam>;

    fn get_index(&self, _: &mut JSContext, index: u32) -> Option<(Self::Key, Self::Value)> {
        let entries = self.entries.borrow();
        let (name, parameter) = entries.get(index as usize)?;
        Some((name.as_str().into(), DomRoot::from_ref(&**parameter)))
    }

    fn get(&self, _: &mut JSContext, key: DOMString) -> Option<Self::Value> {
        let entries = self.entries.borrow();
        let (_, parameter) = entries.iter().find(|(name, _)| key == **name)?;
        Some(DomRoot::from_ref(&**parameter))
    }

    fn size(&self, _: &mut JSContext) -> u32 {
        self.entries.borrow().len() as u32
    }

    fn has(&self, _: &mut JSContext, key: DOMString) -> bool {
        self.entries.borrow().iter().any(|(name, _)| key == **name)
    }

    // Pages cannot change it.
    fn set(&self, _: &mut JSContext, _: DOMString, _: Self::Value) {}

    fn clear(&self, _: &mut JSContext) {}

    fn delete(&self, _: &mut JSContext, _: DOMString) -> bool {
        false
    }
}

impl AudioParamMapMethods<crate::DomTypeHolder> for AudioParamMap {
    fn Size(&self) -> u32 {
        self.entries.borrow().len() as u32
    }
}
