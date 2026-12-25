/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use kurbo::Affine;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGTransformBinding::SVGTransformConstants;
use crate::dom::bindings::codegen::Bindings::SVGTransformListBinding::SVGTransformListMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::node::NodeTraits;
use crate::dom::svg::geometry::transform_attribute;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svgtransform::SVGTransform;

/// <https://svgwg.org/svg2-draft/coords.html#InterfaceSVGTransformList>
///
/// This only knows which element it belongs to, and reads its attribute `transform`.
#[dom_struct]
pub(crate) struct SVGTransformList {
    reflector_: Reflector,
    element: Dom<SVGElement>,
}

impl SVGTransformList {
    pub(crate) fn new(cx: &mut JSContext, element: &SVGElement) -> DomRoot<SVGTransformList> {
        reflect_dom_object(
            cx,
            Box::new(SVGTransformList {
                reflector_: Reflector::new(),
                element: Dom::from_ref(element),
            }),
            &*element.owner_window(),
        )
    }
}

impl SVGTransformListMethods<crate::DomTypeHolder> for SVGTransformList {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__length>
    fn Length(&self) -> u32 {
        transform_attribute(self.element.upcast()).len() as u32
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__numberOfItems>
    fn NumberOfItems(&self) -> u32 {
        self.Length()
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGNameList__getItem>
    fn GetItem(&self, cx: &mut JSContext, index: u32) -> Fallible<DomRoot<SVGTransform>> {
        let items = transform_attribute(self.element.upcast());
        let Some(item) = items.get(index as usize) else {
            return Err(Error::IndexSize(None));
        };
        let (kind, angle) = item.kind_and_angle();
        let window = self.element.owner_window();
        Ok(SVGTransform::new(cx, &window, kind, angle, item.matrix()))
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransformList__consolidate>
    // TODO: The list should have only the one matrix after this.
    fn Consolidate(&self, cx: &mut JSContext) -> Option<DomRoot<SVGTransform>> {
        let items = transform_attribute(self.element.upcast());
        if items.is_empty() {
            return None;
        }
        let matrix = items
            .iter()
            .fold(Affine::IDENTITY, |all, item| all * item.matrix());
        let window = self.element.owner_window();
        let kind = SVGTransformConstants::SVG_TRANSFORM_MATRIX;
        Some(SVGTransform::new(cx, &window, kind, 0., matrix))
    }
}
