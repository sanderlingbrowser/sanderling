/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use html5ever::local_name;
use svgtypes::PointsParser;

use crate::dom::bindings::codegen::Bindings::SVGPointListBinding::SVGPointListMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::geometry::dompoint::DOMPoint;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svglist::{svg_list, svg_list_methods};

/// <https://svgwg.org/svg2-draft/shapes.html#InterfaceSVGPointList>, see `svglist.rs`.
#[dom_struct]
pub(crate) struct SVGPointList {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    items: DomRefCell<Vec<Dom<DOMPoint>>>,
    /// The value of the attribute that `items` stands for.
    value: DomRefCell<Option<String>>,
    /// Whether this is what animations make of the attribute. That cannot be written.
    is_animated: bool,
}

svg_list!(SVGPointList, DOMPoint);

impl SVGPointList {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        is_animated: bool,
    ) -> DomRoot<SVGPointList> {
        reflect_dom_object(
            cx,
            Box::new(SVGPointList {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
                items: Default::default(),
                value: Default::default(),
                is_animated,
            }),
            &*element.owner_window(),
        )
    }

    fn name(&self) -> LocalName {
        local_name!("points")
    }

    fn parse(&self, value: &str) -> Vec<(f64, f64)> {
        // After a mistake nothing counts, except if only the last number has no partner.
        let is_number = |c: char| matches!(c, '0'..='9' | '+' | '-' | '.' | 'e' | 'E' | ',');
        if value.contains(|c: char| !is_number(c) && !c.is_ascii_whitespace()) {
            return Vec::new();
        }
        PointsParser::from(value).collect()
    }

    fn text(&self) -> String {
        let points: Vec<_> = (self.items.borrow().iter())
            .map(|item| item.contents())
            .map(|(x, y)| format!("{x},{y}"))
            .collect();
        points.join(" ")
    }

    fn new_item(&self, cx: &mut JSContext, (x, y): (f64, f64)) -> DomRoot<DOMPoint> {
        DOMPoint::new(cx, self.element.owner_window().upcast(), x, y, 0., 1.)
    }
}

impl SVGPointListMethods<crate::DomTypeHolder> for SVGPointList {
    svg_list_methods!(DOMPoint);
}
