/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGLengthListBinding::SVGLengthListMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svglength::{Length, SVGLength, SVGLengthDirection};
use crate::dom::svg::svglist::{split_list, svg_list, svg_list_methods};

/// <https://svgwg.org/svg2-draft/types.html#InterfaceSVGLengthList>, see `svglist.rs`.
#[dom_struct]
pub(crate) struct SVGLengthList {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    #[no_trace]
    name: LocalName,
    direction: SVGLengthDirection,
    items: DomRefCell<Vec<Dom<SVGLength>>>,
    /// The value of the attribute that `items` stands for.
    value: DomRefCell<Option<String>>,
    /// Whether this is what animations make of the attribute. That cannot be written.
    is_animated: bool,
}

svg_list!(SVGLengthList, SVGLength);

impl SVGLengthList {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        name: LocalName,
        direction: SVGLengthDirection,
        is_animated: bool,
    ) -> DomRoot<SVGLengthList> {
        reflect_dom_object(
            cx,
            Box::new(SVGLengthList {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                name,
                direction,
                items: Default::default(),
                value: Default::default(),
                is_animated,
            }),
            &*element.owner_window(),
        )
    }

    pub(crate) fn direction(&self) -> SVGLengthDirection {
        self.direction
    }

    fn name(&self) -> LocalName {
        self.name.clone()
    }

    fn parse(&self, value: &str) -> Vec<Length> {
        split_list(value)
            .and_then(|parts| parts.into_iter().map(Length::parse).collect())
            .unwrap_or_default()
    }

    fn text(&self) -> String {
        let lengths: Vec<_> = (self.items.borrow().iter())
            .map(|item| item.contents().write())
            .collect();
        lengths.join(" ")
    }

    fn new_item(&self, cx: &mut JSContext, length: Length) -> DomRoot<SVGLength> {
        SVGLength::new_detached(cx, &self.element, length)
    }
}

impl SVGLengthListMethods<crate::DomTypeHolder> for SVGLengthList {
    svg_list_methods!(SVGLength);
}
