/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGNumberBinding::SVGNumberMethods;
use crate::dom::bindings::error::ErrorResult;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::svg::svgnumberlist::SVGNumberList;
use crate::dom::window::Window;

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGNumber>
#[dom_struct]
pub(crate) struct SVGNumber {
    reflector_: Reflector,
    value: Cell<f32>,
    /// The list that this is in. Its attribute changes with this.
    list: MutNullableDom<SVGNumberList>,
}

impl SVGNumber {
    pub(crate) fn new(cx: &mut JSContext, window: &Window, value: f32) -> DomRoot<SVGNumber> {
        reflect_dom_object(
            cx,
            Box::new(SVGNumber {
                reflector_: Reflector::new(),
                value: Cell::new(value),
                list: Default::default(),
            }),
            window,
        )
    }

    pub(crate) fn is_in_use(&self) -> bool {
        self.list.get().is_some()
    }

    pub(crate) fn set_list(&self, list: Option<&SVGNumberList>) {
        self.list.set(list);
    }

    pub(crate) fn contents(&self) -> f32 {
        self.value.get()
    }

    pub(crate) fn take_over(&self, _: &mut JSContext, value: f32) {
        self.value.set(value);
    }
}

impl SVGNumberMethods<crate::DomTypeHolder> for SVGNumber {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNumber__value>
    fn Value(&self, cx: &mut JSContext) -> Finite<f32> {
        if let Some(list) = self.list.get() {
            list.read(cx);
        }
        Finite::wrap(self.value.get())
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNumber__value>
    fn SetValue(&self, cx: &mut JSContext, value: Finite<f32>) -> ErrorResult {
        if let Some(list) = self.list.get() {
            list.check_writable()?;
            list.read(cx);
        }
        self.value.set(*value);
        if let Some(list) = self.list.get() {
            list.write(cx);
        }
        Ok(())
    }
}
