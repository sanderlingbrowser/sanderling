/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use html5ever::LocalName;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use kurbo::Affine;

use crate::dom::bindings::codegen::Bindings::DOMMatrixBinding::DOMMatrix2DInit;
use crate::dom::bindings::codegen::Bindings::SVGTransformListBinding::SVGTransformListMethods;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::node::NodeTraits;
use crate::dom::svg::geometry::{TransformFunction, transform_functions, transform_name};
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svglist::{svg_list, svg_list_methods};
use crate::dom::svg::svgtransform::{SVGTransform, matrix_function};

/// <https://svgwg.org/svg2-draft/coords.html#InterfaceSVGTransformList>, see `svglist.rs`.
#[dom_struct]
pub(crate) struct SVGTransformList {
    reflector_: Reflector,
    element: Dom<SVGElement>,
    items: DomRefCell<Vec<Dom<SVGTransform>>>,
    /// The value of the attribute that `items` stands for.
    value: DomRefCell<Option<String>>,
    /// Whether this is what animations make of the attribute. That cannot be written.
    is_animated: bool,
}

svg_list!(SVGTransformList, SVGTransform);

impl SVGTransformList {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &SVGElement,
        is_animated: bool,
    ) -> DomRoot<SVGTransformList> {
        reflect_dom_object(
            cx,
            Box::new(SVGTransformList {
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
        transform_name(self.element.upcast())
    }

    fn parse(&self, value: &str) -> Vec<TransformFunction> {
        transform_functions(value)
    }

    fn text(&self) -> String {
        let functions: Vec<_> = (self.items.borrow().iter())
            .map(|item| item.contents().text)
            .collect();
        functions.join(" ")
    }

    fn new_item(&self, cx: &mut JSContext, function: TransformFunction) -> DomRoot<SVGTransform> {
        SVGTransform::new(cx, &self.element.owner_window(), function)
    }
}

impl SVGTransformListMethods<crate::DomTypeHolder> for SVGTransformList {
    svg_list_methods!(SVGTransform);

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransformList__createSVGTransformFromMatrix>
    fn CreateSVGTransformFromMatrix(
        &self,
        cx: &mut JSContext,
        matrix: &DOMMatrix2DInit,
    ) -> Fallible<DomRoot<SVGTransform>> {
        let window = self.element.owner_window();
        Ok(SVGTransform::new(cx, &window, matrix_function(matrix)?))
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransformList__consolidate>
    fn Consolidate(&self, cx: &mut JSContext) -> Fallible<Option<DomRoot<SVGTransform>>> {
        self.check_writable()?;
        self.read(cx);
        if self.len() == 0 {
            return Ok(None);
        }
        let matrix = (self.items.borrow().iter())
            .fold(Affine::IDENTITY, |all, item| all * item.contents().matrix);
        let item = self.new_item(cx, TransformFunction::from_matrix(matrix));
        self.Initialize(cx, &item).map(Some)
    }
}
