/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGNumberListBinding::SVGNumberListMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svglength::parse_number;
use crate::dom::svg::svglist::{split_list, svg_list, svg_list_methods};
use crate::dom::svg::svgnumber::SVGNumber;

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGNumberList>, see `svglist.rs`.
#[dom_struct]
pub(crate) struct SVGNumberList {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    #[no_trace]
    name: LocalName,
    items: DomRefCell<Vec<Dom<SVGNumber>>>,
    /// The value of the attribute that `items` stands for.
    value: DomRefCell<Option<String>>,
    /// Whether this is what animations make of the attribute. That cannot be written.
    is_animated: bool,
}

svg_list!(SVGNumberList, SVGNumber);

impl SVGNumberList {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
        is_animated: bool,
    ) -> DomRoot<SVGNumberList> {
        reflect_dom_object(
            cx,
            Box::new(SVGNumberList {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name,
                items: Default::default(),
                value: Default::default(),
                is_animated,
            }),
            &*element.owner_window(),
        )
    }

    fn name(&self) -> LocalName {
        self.name.clone()
    }

    fn parse(&self, value: &str) -> Vec<f32> {
        split_list(value)
            .and_then(|parts| parts.into_iter().map(parse_number).collect())
            .unwrap_or_default()
    }

    fn text(&self) -> String {
        let numbers: Vec<_> = (self.items.borrow().iter())
            .map(|item| item.contents().to_string())
            .collect();
        numbers.join(" ")
    }

    fn new_item(&self, cx: &mut JSContext, value: f32) -> DomRoot<SVGNumber> {
        SVGNumber::new(cx, &self.element.owner_window(), value)
    }
}

impl SVGNumberListMethods<crate::DomTypeHolder> for SVGNumberList {
    svg_list_methods!(SVGNumber);
}
