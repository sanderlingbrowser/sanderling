/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use kurbo::Affine;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::DOMMatrixBinding::DOMMatrix2DInit;
use crate::dom::bindings::codegen::Bindings::SVGTransformBinding::{
    SVGTransformConstants, SVGTransformMethods,
};
use crate::dom::bindings::error::{ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutDom, MutNullableDom};
use crate::dom::geometry::dommatrix::DOMMatrix;
use crate::dom::geometry::dommatrixreadonly::dommatrix2dinit_to_matrix;
use crate::dom::svg::geometry::TransformFunction;
use crate::dom::svg::svggraphicselement::new_matrix;
use crate::dom::svg::svgtransformlist::SVGTransformList;
use crate::dom::window::Window;

/// <https://svgwg.org/svg2-draft/coords.html#InterfaceSVGTransform>
#[dom_struct]
pub(crate) struct SVGTransform {
    reflector_: Reflector,
    kind: Cell<u16>,
    angle: Cell<f64>,
    matrix: MutDom<DOMMatrix>,
    /// How this is written in an attribute.
    text: DomRefCell<String>,
    /// The list that this is in. Its attribute changes with this.
    list: MutNullableDom<SVGTransformList>,
}

impl SVGTransform {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        function: TransformFunction,
    ) -> DomRoot<SVGTransform> {
        let matrix = new_matrix(cx, window.upcast(), function.matrix);
        reflect_dom_object(
            cx,
            Box::new(SVGTransform {
                reflector_: Reflector::new(),
                kind: Cell::new(function.kind),
                angle: Cell::new(function.angle),
                matrix: MutDom::new(&matrix),
                text: DomRefCell::new(function.text),
                list: Default::default(),
            }),
            window,
        )
    }

    pub(crate) fn is_in_use(&self) -> bool {
        self.list.get().is_some()
    }

    pub(crate) fn set_list(&self, list: Option<&SVGTransformList>) {
        self.list.set(list);
    }

    /// Becomes another one, without a change of the attribute.
    pub(crate) fn take_over(&self, cx: &mut JSContext, function: TransformFunction) {
        if self.contents() == function {
            return;
        }
        let matrix = new_matrix(cx, &self.global(), function.matrix);
        self.kind.set(function.kind);
        self.angle.set(function.angle);
        self.matrix.set(&matrix);
        *self.text.borrow_mut() = function.text;
    }

    pub(crate) fn contents(&self) -> TransformFunction {
        TransformFunction {
            kind: self.kind.get(),
            angle: self.angle.get(),
            matrix: affine(&self.matrix.get()),
            text: self.text.borrow().clone(),
        }
    }

    fn set(&self, cx: &mut JSContext, function: TransformFunction) -> ErrorResult {
        if let Some(list) = self.list.get() {
            list.check_writable()?;
            list.read(cx);
        }
        self.take_over(cx, function);
        if let Some(list) = self.list.get() {
            list.write(cx);
        }
        Ok(())
    }

    fn set_angle(
        &self,
        cx: &mut JSContext,
        kind: u16,
        angle: f32,
        matrix: Affine,
        name: &str,
    ) -> ErrorResult {
        self.set(
            cx,
            TransformFunction {
                kind,
                angle: angle.into(),
                matrix,
                text: format!("{name}({angle})"),
            },
        )
    }
}

fn affine(matrix: &DOMMatrix) -> Affine {
    let matrix = matrix.upcast::<crate::dom::geometry::dommatrixreadonly::DOMMatrixReadOnly>();
    let matrix = matrix.matrix();
    Affine::new([
        matrix.m11, matrix.m12, matrix.m21, matrix.m22, matrix.m41, matrix.m42,
    ])
}

/// What a dictionary with a matrix stands for.
pub(crate) fn matrix_function(init: &DOMMatrix2DInit) -> Fallible<TransformFunction> {
    let matrix = dommatrix2dinit_to_matrix(init)?;
    Ok(TransformFunction::from_matrix(Affine::new([
        matrix.m11, matrix.m12, matrix.m21, matrix.m22, matrix.m31, matrix.m32,
    ])))
}

impl SVGTransformMethods<crate::DomTypeHolder> for SVGTransform {
    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__type>
    fn Type(&self) -> u16 {
        self.kind.get()
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__matrix>
    fn Matrix(&self) -> DomRoot<DOMMatrix> {
        self.matrix.get()
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__angle>
    fn Angle(&self) -> Finite<f32> {
        Finite::new(self.angle.get() as f32).unwrap_or_default()
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__setMatrix>
    fn SetMatrix(&self, cx: &mut JSContext, matrix: &DOMMatrix2DInit) -> ErrorResult {
        let function = matrix_function(matrix)?;
        self.set(cx, function)
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__setTranslate>
    fn SetTranslate(&self, cx: &mut JSContext, x: Finite<f32>, y: Finite<f32>) -> ErrorResult {
        let function = TransformFunction {
            kind: SVGTransformConstants::SVG_TRANSFORM_TRANSLATE,
            angle: 0.,
            matrix: Affine::translate((f64::from(*x), f64::from(*y))),
            text: format!("translate({} {})", *x, *y),
        };
        self.set(cx, function)
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__setScale>
    fn SetScale(&self, cx: &mut JSContext, x: Finite<f32>, y: Finite<f32>) -> ErrorResult {
        let function = TransformFunction {
            kind: SVGTransformConstants::SVG_TRANSFORM_SCALE,
            angle: 0.,
            matrix: Affine::scale_non_uniform((*x).into(), (*y).into()),
            text: format!("scale({} {})", *x, *y),
        };
        self.set(cx, function)
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__setRotate>
    fn SetRotate(
        &self,
        cx: &mut JSContext,
        angle: Finite<f32>,
        center_x: Finite<f32>,
        center_y: Finite<f32>,
    ) -> ErrorResult {
        let center = (f64::from(*center_x), f64::from(*center_y));
        let text = match center == (0., 0.) {
            true => format!("rotate({})", *angle),
            false => format!("rotate({} {} {})", *angle, *center_x, *center_y),
        };
        let function = TransformFunction {
            kind: SVGTransformConstants::SVG_TRANSFORM_ROTATE,
            angle: (*angle).into(),
            matrix: Affine::rotate_about(f64::from(*angle).to_radians(), center),
            text,
        };
        self.set(cx, function)
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__setSkewX>
    fn SetSkewX(&self, cx: &mut JSContext, angle: Finite<f32>) -> ErrorResult {
        let matrix = Affine::skew(f64::from(*angle).to_radians().tan(), 0.);
        let kind = SVGTransformConstants::SVG_TRANSFORM_SKEWX;
        self.set_angle(cx, kind, *angle, matrix, "skewX")
    }

    /// <https://svgwg.org/svg2-draft/coords.html#__svg__SVGTransform__setSkewY>
    fn SetSkewY(&self, cx: &mut JSContext, angle: Finite<f32>) -> ErrorResult {
        let matrix = Affine::skew(0., f64::from(*angle).to_radians().tan());
        let kind = SVGTransformConstants::SVG_TRANSFORM_SKEWY;
        self.set_angle(cx, kind, *angle, matrix, "skewY")
    }
}
