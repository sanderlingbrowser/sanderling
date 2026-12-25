/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use kurbo::Affine;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::SVGTransformBinding::SVGTransformMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::geometry::dommatrix::DOMMatrix;
use crate::dom::svg::svggraphicselement::new_matrix;
use crate::dom::window::Window;

/// <https://svgwg.org/svg2-draft/coords.html#InterfaceSVGTransform>
#[dom_struct]
pub(crate) struct SVGTransform {
    reflector_: Reflector,
    kind: u16,
    angle: f64,
    matrix: Dom<DOMMatrix>,
}

impl SVGTransform {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        kind: u16,
        angle: f64,
        matrix: Affine,
    ) -> DomRoot<SVGTransform> {
        let matrix = new_matrix(cx, window.upcast(), matrix);
        reflect_dom_object(
            cx,
            Box::new(SVGTransform {
                reflector_: Reflector::new(),
                kind,
                angle,
                matrix: Dom::from_ref(&matrix),
            }),
            window,
        )
    }
}

impl SVGTransformMethods<crate::DomTypeHolder> for SVGTransform {
    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__type>
    fn Type(&self) -> u16 {
        self.kind
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__matrix>
    fn Matrix(&self) -> DomRoot<DOMMatrix> {
        DomRoot::from_ref(&self.matrix)
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__angle>
    fn Angle(&self) -> Finite<f32> {
        Finite::new(self.angle as f32).unwrap_or_default()
    }
}
