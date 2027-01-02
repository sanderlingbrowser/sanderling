/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use euclid::default::Transform3D;
use html5ever::{LocalName, Prefix};
use js::context::JSContext;
use kurbo::Affine;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::SVGGraphicsElementBinding::SVGGraphicsElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::geometry::dommatrix::DOMMatrix;
use crate::dom::geometry::domrect::DOMRect;
use crate::dom::globalscope::GlobalScope;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::svg::geometry;
use crate::dom::svg::svganimatedtransformlist::SVGAnimatedTransformList;
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svgstringlist::SVGStringList;

#[dom_struct]
pub(crate) struct SVGGraphicsElement {
    svgelement: SVGElement,
    transform: MutNullableDom<SVGAnimatedTransformList>,
    required_extensions: MutNullableDom<SVGStringList>,
    system_language: MutNullableDom<SVGStringList>,
}

impl SVGGraphicsElement {
    pub(crate) fn new_inherited(
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGGraphicsElement {
        SVGGraphicsElement::new_inherited_with_state(
            ElementState::empty(),
            tag_name,
            prefix,
            document,
        )
    }

    pub(crate) fn new_inherited_with_state(
        state: ElementState,
        tag_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGGraphicsElement {
        SVGGraphicsElement {
            svgelement: SVGElement::new_inherited_with_state(state, tag_name, prefix, document),
            transform: Default::default(),
            required_extensions: Default::default(),
            system_language: Default::default(),
        }
    }
}

/// An object with a matrix, for scripts.
pub(crate) fn new_matrix(
    cx: &mut JSContext,
    global: &GlobalScope,
    matrix: Affine,
) -> DomRoot<DOMMatrix> {
    let [a, b, c, d, e, f] = matrix.as_coeffs();
    DOMMatrix::new(cx, global, true, Transform3D::new_2d(a, b, c, d, e, f))
}

impl SVGGraphicsElementMethods<crate::DomTypeHolder> for SVGGraphicsElement {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGraphicsElement__requiredExtensions>
    fn RequiredExtensions(&self, cx: &mut JSContext) -> DomRoot<SVGStringList> {
        self.required_extensions
            .or_init(|| SVGStringList::new(cx, self.upcast(), LocalName::from("requiredExtensions"), false))
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGraphicsElement__systemLanguage>
    fn SystemLanguage(&self, cx: &mut JSContext) -> DomRoot<SVGStringList> {
        self.system_language
            .or_init(|| SVGStringList::new(cx, self.upcast(), LocalName::from("systemLanguage"), true))
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGraphicsElement__transform>
    fn Transform(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedTransformList> {
        self.transform
            .or_init(|| SVGAnimatedTransformList::new(cx, self.upcast()))
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGraphicsElement__getBBox>
    fn GetBBox(&self, cx: &mut JSContext) -> DomRoot<DOMRect> {
        let bounds = geometry::bounding_box(cx, self.upcast());
        DOMRect::new(
            cx,
            &self.global(),
            bounds.x0,
            bounds.y0,
            bounds.width(),
            bounds.height(),
        )
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGraphicsElement__getCTM>
    fn GetCTM(&self, cx: &mut JSContext) -> Option<DomRoot<DOMMatrix>> {
        let matrix = geometry::matrix(cx, self.upcast(), false)?;
        Some(new_matrix(cx, &self.global(), matrix))
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGGraphicsElement__getScreenCTM>
    fn GetScreenCTM(&self, cx: &mut JSContext) -> Option<DomRoot<DOMMatrix>> {
        let matrix = geometry::matrix(cx, self.upcast(), true)?;
        Some(new_matrix(cx, &self.global(), matrix))
    }
}

impl VirtualMethods for SVGGraphicsElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
    }
}
