/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use euclid::Angle;
use euclid::default::Transform3D;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::error::{Error, ErrorResult, Fallible};
use script_bindings::inheritance::Castable;
use script_bindings::reflector::{Reflector, reflect_dom_object_with_proto};
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::DOMString;
use style::typed_om::{NumericValue, PerspectiveValue, TransformComponent};

use crate::dom::bindings::codegen::Bindings::CSSTransformValueBinding::{
    CSSMatrixComponentMethods, CSSMatrixComponentOptions, CSSPerspectiveMethods, CSSRotateMethods,
    CSSScaleMethods, CSSSkewMethods, CSSSkewXMethods, CSSSkewYMethods,
    CSSTransformComponentMethods, CSSTransformValueMethods, CSSTranslateMethods,
};
use crate::dom::bindings::codegen::UnionTypes::{
    CSSNumericValueOrStringOrCSSKeywordValue, DoubleOrCSSNumericValue,
};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::MutDom;
use crate::dom::csskeywordvalue::CSSKeywordValue;
use crate::dom::cssnumericvalue::CSSNumericValue;
use crate::dom::cssstylevalue::CSSStyleValue;
use crate::dom::cssunitvalue::CSSUnitValue;
use crate::dom::dommatrix::DOMMatrix;
use crate::dom::dommatrixreadonly::DOMMatrixReadOnly;
use crate::dom::globalscope::GlobalScope;
use crate::dom::typed_numeric::BaseType;

fn type_error() -> Error {
    Error::Type(c"The value has the wrong type".to_owned())
}

fn check(is_right: bool) -> ErrorResult {
    if is_right { Ok(()) } else { Err(type_error()) }
}

fn check_offset(value: &CSSNumericValue) -> ErrorResult {
    check(value.numeric_type().matches_length_percentage())
}

fn check_length(value: &CSSNumericValue) -> ErrorResult {
    check(value.numeric_type().matches(BaseType::Length))
}

fn check_angle(value: &CSSNumericValue) -> ErrorResult {
    check(value.numeric_type().matches(BaseType::Angle))
}

fn check_number(value: &CSSNumericValue) -> ErrorResult {
    check(value.numeric_type().matches_number())
}

/// The value in that unit. There is none for lengths like `1em`, which need an element.
fn resolve(value: &CSSNumericValue, unit: &str) -> Fallible<f64> {
    value.to_unit(unit).ok_or_else(type_error)
}

fn resolve_angle(value: &CSSNumericValue) -> Fallible<Angle<f64>> {
    Ok(Angle::radians(resolve(value, "deg")?.to_radians()))
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#csstransformvalue>
#[dom_struct]
pub(crate) struct CSSTransformValue {
    style_value: CSSStyleValue,
    components: DomRefCell<Vec<Dom<CSSTransformComponent>>>,
}

impl CSSTransformValue {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        components: &[DomRoot<CSSTransformComponent>],
    ) -> DomRoot<Self> {
        let value = Self {
            style_value: CSSStyleValue::new_inherited(String::new()),
            components: DomRefCell::new(
                components
                    .iter()
                    .map(|component| Dom::from_ref(&**component))
                    .collect(),
            ),
        };
        reflect_dom_object_with_proto(cx, Box::new(value), global, proto)
    }

    /// Makes an object of a value of the style engine.
    pub(crate) fn from_style(
        cx: &mut JSContext,
        global: &GlobalScope,
        components: &[TransformComponent],
    ) -> Option<DomRoot<Self>> {
        let components = components
            .iter()
            .map(|component| CSSTransformComponent::from_style(cx, global, component))
            .collect::<Option<Vec<_>>>()?;
        // `none` has no components, and is a keyword.
        (!components.is_empty()).then(|| Self::new(cx, global, None, &components))
    }

    /// As a stylesheet writes it.
    pub(crate) fn text(&self) -> String {
        let components = self.components.borrow();
        let texts: Vec<_> = components
            .iter()
            .map(|component| component.text())
            .collect();
        texts.join(" ")
    }
}

impl CSSTransformValueMethods<crate::DomTypeHolder> for CSSTransformValue {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstransformvalue-csstransformvalue>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        transforms: Vec<DomRoot<CSSTransformComponent>>,
    ) -> Fallible<DomRoot<Self>> {
        if transforms.is_empty() {
            return Err(Error::Type(c"There are no transforms".to_owned()));
        }
        Ok(Self::new(cx, global, proto, &transforms))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstransformvalue-length>
    fn Length(&self) -> u32 {
        self.components.borrow().len() as u32
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#csstransformvalue-indexed-property-getter>
    fn IndexedGetter(&self, index: u32) -> Option<DomRoot<CSSTransformComponent>> {
        let components = self.components.borrow();
        components
            .get(index as usize)
            .map(|component| component.as_rooted())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#csstransformvalue-indexed-property-setter>
    fn IndexedSetter(&self, index: u32, value: &CSSTransformComponent) -> Fallible<()> {
        let mut components = self.components.borrow_mut();
        let index = index as usize;
        if index < components.len() {
            components[index] = Dom::from_ref(value);
        } else if index == components.len() {
            components.push(Dom::from_ref(value));
        } else {
            return Err(Error::Range(c"The index is past the end".to_owned()));
        }
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstransformvalue-is2d>
    fn Is2D(&self) -> bool {
        let components = self.components.borrow();
        components.iter().all(|component| component.is_2d.get())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstransformvalue-tomatrix>
    fn ToMatrix(&self, cx: &mut JSContext) -> Fallible<DomRoot<DOMMatrix>> {
        let mut matrix = Transform3D::identity();
        for component in self.components.borrow().iter() {
            matrix = component.matrix()?.then(&matrix);
        }
        Ok(DOMMatrix::new(cx, &self.global(), self.Is2D(), matrix))
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#csstransformcomponent>
#[dom_struct]
pub(crate) struct CSSTransformComponent {
    reflector: Reflector,
    is_2d: Cell<bool>,
}

impl CSSTransformComponent {
    fn new_inherited(is_2d: bool) -> Self {
        Self {
            reflector: Reflector::new(),
            is_2d: Cell::new(is_2d),
        }
    }

    fn from_style(
        cx: &mut JSContext,
        global: &GlobalScope,
        component: &TransformComponent,
    ) -> Option<DomRoot<Self>> {
        let mut make = |value: &NumericValue| CSSNumericValue::from_style(cx, global, value);
        Some(match component {
            TransformComponent::Translate(translate) => {
                let (x, y) = (make(&translate.x)?, make(&translate.y)?);
                let z = make(&translate.z)?;
                DomRoot::upcast(CSSTranslate::new(
                    cx,
                    global,
                    None,
                    translate.is_2d,
                    &x,
                    &y,
                    &z,
                ))
            },
            TransformComponent::Rotate(rotate) => {
                let (x, y) = (make(&rotate.x)?, make(&rotate.y)?);
                let (z, angle) = (make(&rotate.z)?, make(&rotate.angle)?);
                DomRoot::upcast(CSSRotate::new(
                    cx,
                    global,
                    None,
                    rotate.is_2d,
                    &x,
                    &y,
                    &z,
                    &angle,
                ))
            },
            TransformComponent::Scale(scale) => {
                let (x, y) = (make(&scale.x)?, make(&scale.y)?);
                let z = make(&scale.z)?;
                DomRoot::upcast(CSSScale::new(cx, global, None, scale.is_2d, &x, &y, &z))
            },
            TransformComponent::Skew(skew) => {
                let (ax, ay) = (make(&skew.ax)?, make(&skew.ay)?);
                DomRoot::upcast(CSSSkew::new(cx, global, None, true, &ax, &ay))
            },
            TransformComponent::SkewX(ax) => {
                let ax = make(ax)?;
                DomRoot::upcast(CSSSkewX::new(cx, global, None, true, &ax))
            },
            TransformComponent::SkewY(ay) => {
                let ay = make(ay)?;
                DomRoot::upcast(CSSSkewY::new(cx, global, None, true, &ay))
            },
            TransformComponent::Perspective(perspective) => {
                let length =
                    match &perspective.length {
                        PerspectiveValue::Numeric(length) => DomRoot::upcast(make(length)?),
                        PerspectiveValue::Keyword(keyword) => DomRoot::upcast(
                            CSSKeywordValue::new(cx, global, None, keyword.0.to_string()),
                        ),
                    };
                DomRoot::upcast(CSSPerspective::new(cx, global, None, &length))
            },
            TransformComponent::Matrix(component) => {
                let m = &component.matrix;
                let cell = f64::from;
                let matrix = Transform3D::new(
                    cell(m.m11),
                    cell(m.m12),
                    cell(m.m13),
                    cell(m.m14),
                    cell(m.m21),
                    cell(m.m22),
                    cell(m.m23),
                    cell(m.m24),
                    cell(m.m31),
                    cell(m.m32),
                    cell(m.m33),
                    cell(m.m34),
                    cell(m.m41),
                    cell(m.m42),
                    cell(m.m43),
                    cell(m.m44),
                );
                let matrix = DOMMatrix::new(cx, global, component.is_2d, matrix);
                DomRoot::upcast(CSSMatrixComponent::new(
                    cx,
                    global,
                    None,
                    component.is_2d,
                    &matrix,
                ))
            },
        })
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#serialize-a-csstransformcomponent>
    fn text(&self) -> String {
        let is_2d = self.is_2d.get();
        if let Some(translate) = self.downcast::<CSSTranslate>() {
            let (x, y) = (translate.x.get().text(), translate.y.get().text());
            if is_2d {
                format!("translate({x}, {y})")
            } else {
                format!("translate3d({x}, {y}, {})", translate.z.get().text())
            }
        } else if let Some(rotate) = self.downcast::<CSSRotate>() {
            let angle = rotate.angle.get().text();
            if is_2d {
                format!("rotate({angle})")
            } else {
                let (x, y) = (rotate.x.get().text(), rotate.y.get().text());
                format!("rotate3d({x}, {y}, {}, {angle})", rotate.z.get().text())
            }
        } else if let Some(scale) = self.downcast::<CSSScale>() {
            let (x, y) = (scale.x.get().text(), scale.y.get().text());
            if is_2d {
                format!("scale({x}, {y})")
            } else {
                format!("scale3d({x}, {y}, {})", scale.z.get().text())
            }
        } else if let Some(skew) = self.downcast::<CSSSkew>() {
            let (ax, ay) = (skew.ax.get().text(), skew.ay.get());
            if ay.as_unit_value().is_some_and(|ay| ay.value() == 0.) {
                format!("skew({ax})")
            } else {
                format!("skew({ax}, {})", ay.text())
            }
        } else if let Some(skew) = self.downcast::<CSSSkewX>() {
            format!("skewX({})", skew.ax.get().text())
        } else if let Some(skew) = self.downcast::<CSSSkewY>() {
            format!("skewY({})", skew.ay.get().text())
        } else if let Some(perspective) = self.downcast::<CSSPerspective>() {
            let length = perspective.length.get();
            let is_negative = length
                .downcast::<CSSUnitValue>()
                .is_some_and(|length| length.value() < 0.);
            let length = length.text().unwrap_or_default();
            if is_negative {
                format!("perspective(calc({length}))")
            } else {
                format!("perspective({length})")
            }
        } else if let Some(component) = self.downcast::<CSSMatrixComponent>() {
            let matrix = component.matrix.get();
            let m = *matrix.upcast::<DOMMatrixReadOnly>().matrix();
            let (name, cells) = if is_2d {
                ("matrix", vec![m.m11, m.m12, m.m21, m.m22, m.m41, m.m42])
            } else {
                ("matrix3d", m.to_array().to_vec())
            };
            let cells: Vec<_> = cells.iter().map(f64::to_string).collect();
            format!("{name}({})", cells.join(", "))
        } else {
            String::new()
        }
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstransformcomponent-tomatrix>
    fn matrix(&self) -> Fallible<Transform3D<f64>> {
        let is_2d = self.is_2d.get();
        let none = Angle::radians(0.);
        Ok(if let Some(translate) = self.downcast::<CSSTranslate>() {
            let x = resolve(&translate.x.get(), "px")?;
            let y = resolve(&translate.y.get(), "px")?;
            let z = if is_2d {
                0.
            } else {
                resolve(&translate.z.get(), "px")?
            };
            Transform3D::translation(x, y, z)
        } else if let Some(rotate) = self.downcast::<CSSRotate>() {
            let angle = resolve_angle(&rotate.angle.get())?;
            let (x, y, z) = if is_2d {
                (0., 0., 1.)
            } else {
                (
                    resolve(&rotate.x.get(), "number")?,
                    resolve(&rotate.y.get(), "number")?,
                    resolve(&rotate.z.get(), "number")?,
                )
            };
            let length = x.hypot(y).hypot(z);
            if length == 0. {
                Transform3D::identity()
            } else {
                Transform3D::rotation(x / length, y / length, z / length, angle)
            }
        } else if let Some(scale) = self.downcast::<CSSScale>() {
            let x = resolve(&scale.x.get(), "number")?;
            let y = resolve(&scale.y.get(), "number")?;
            let z = if is_2d {
                1.
            } else {
                resolve(&scale.z.get(), "number")?
            };
            Transform3D::scale(x, y, z)
        } else if let Some(skew) = self.downcast::<CSSSkew>() {
            Transform3D::skew(
                resolve_angle(&skew.ax.get())?,
                resolve_angle(&skew.ay.get())?,
            )
        } else if let Some(skew) = self.downcast::<CSSSkewX>() {
            Transform3D::skew(resolve_angle(&skew.ax.get())?, none)
        } else if let Some(skew) = self.downcast::<CSSSkewY>() {
            Transform3D::skew(none, resolve_angle(&skew.ay.get())?)
        } else if let Some(perspective) = self.downcast::<CSSPerspective>() {
            let mut matrix = Transform3D::identity();
            if let Some(length) = perspective.length.get().downcast::<CSSNumericValue>() {
                matrix.m34 = -1. / resolve(length, "px")?.max(1.);
            }
            matrix
        } else if let Some(component) = self.downcast::<CSSMatrixComponent>() {
            let matrix = component.matrix.get();
            let m = *matrix.upcast::<DOMMatrixReadOnly>().matrix();
            if is_2d {
                Transform3D::new(
                    m.m11, m.m12, 0., 0., m.m21, m.m22, 0., 0., 0., 0., 1., 0., m.m41, m.m42, 0.,
                    1.,
                )
            } else {
                m
            }
        } else {
            Transform3D::identity()
        })
    }
}

impl CSSTransformComponentMethods<crate::DomTypeHolder> for CSSTransformComponent {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#csstransformcomponent-stringification-behavior>
    fn Stringifier(&self) -> DOMString {
        DOMString::from(self.text())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstransformcomponent-is2d>
    fn Is2D(&self) -> bool {
        self.is_2d.get()
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstransformcomponent-is2d>
    fn SetIs2D(&self, is_2d: bool) {
        let is_fixed = self.is::<CSSSkew>() ||
            self.is::<CSSSkewX>() ||
            self.is::<CSSSkewY>() ||
            self.is::<CSSPerspective>();
        if !is_fixed {
            self.is_2d.set(is_2d);
        }
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstransformcomponent-tomatrix>
    fn ToMatrix(&self, cx: &mut JSContext) -> Fallible<DomRoot<DOMMatrix>> {
        let matrix = self.matrix()?;
        Ok(DOMMatrix::new(cx, &self.global(), self.is_2d.get(), matrix))
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#csstranslate>
#[dom_struct]
pub(crate) struct CSSTranslate {
    component: CSSTransformComponent,
    x: MutDom<CSSNumericValue>,
    y: MutDom<CSSNumericValue>,
    z: MutDom<CSSNumericValue>,
}

impl CSSTranslate {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        is_2d: bool,
        x: &CSSNumericValue,
        y: &CSSNumericValue,
        z: &CSSNumericValue,
    ) -> DomRoot<Self> {
        let component = Self {
            component: CSSTransformComponent::new_inherited(is_2d),
            x: MutDom::new(x),
            y: MutDom::new(y),
            z: MutDom::new(z),
        };
        reflect_dom_object_with_proto(cx, Box::new(component), global, proto)
    }
}

impl CSSTranslateMethods<crate::DomTypeHolder> for CSSTranslate {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstranslate-csstranslate>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        x: &CSSNumericValue,
        y: &CSSNumericValue,
        z: Option<&CSSNumericValue>,
    ) -> Fallible<DomRoot<Self>> {
        check_offset(x)?;
        check_offset(y)?;
        if let Some(z) = z {
            check_length(z)?;
            return Ok(Self::new(cx, global, proto, false, x, y, z));
        }
        let z = CSSUnitValue::new(cx, global, None, 0., "px");
        Ok(Self::new(cx, global, proto, true, x, y, z.upcast()))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstranslate-x>
    fn X(&self) -> DomRoot<CSSNumericValue> {
        self.x.get()
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstranslate-x>
    fn SetX(&self, value: &CSSNumericValue) -> ErrorResult {
        check_offset(value)?;
        self.x.set(value);
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstranslate-y>
    fn Y(&self) -> DomRoot<CSSNumericValue> {
        self.y.get()
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstranslate-y>
    fn SetY(&self, value: &CSSNumericValue) -> ErrorResult {
        check_offset(value)?;
        self.y.set(value);
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstranslate-z>
    fn Z(&self) -> DomRoot<CSSNumericValue> {
        self.z.get()
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-csstranslate-z>
    fn SetZ(&self, value: &CSSNumericValue) -> ErrorResult {
        check_length(value)?;
        self.z.set(value);
        Ok(())
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssrotate>
#[dom_struct]
pub(crate) struct CSSRotate {
    component: CSSTransformComponent,
    x: MutDom<CSSNumericValue>,
    y: MutDom<CSSNumericValue>,
    z: MutDom<CSSNumericValue>,
    angle: MutDom<CSSNumericValue>,
}

impl CSSRotate {
    #[expect(clippy::too_many_arguments)]
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        is_2d: bool,
        x: &CSSNumericValue,
        y: &CSSNumericValue,
        z: &CSSNumericValue,
        angle: &CSSNumericValue,
    ) -> DomRoot<Self> {
        let component = Self {
            component: CSSTransformComponent::new_inherited(is_2d),
            x: MutDom::new(x),
            y: MutDom::new(y),
            z: MutDom::new(z),
            angle: MutDom::new(angle),
        };
        reflect_dom_object_with_proto(cx, Box::new(component), global, proto)
    }
}

impl CSSRotateMethods<crate::DomTypeHolder> for CSSRotate {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssrotate-cssrotate>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        angle: &CSSNumericValue,
    ) -> Fallible<DomRoot<Self>> {
        check_angle(angle)?;
        let zero = CSSUnitValue::new(cx, global, None, 0., "number");
        let one = CSSUnitValue::new(cx, global, None, 1., "number");
        let zero = zero.upcast();
        Ok(Self::new(
            cx,
            global,
            proto,
            true,
            zero,
            zero,
            one.upcast(),
            angle,
        ))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssrotate-cssrotate-x-y-z-angle>
    fn Constructor_(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        x: DoubleOrCSSNumericValue,
        y: DoubleOrCSSNumericValue,
        z: DoubleOrCSSNumericValue,
        angle: &CSSNumericValue,
    ) -> Fallible<DomRoot<Self>> {
        check_angle(angle)?;
        let x = CSSNumericValue::rectify(cx, global, x);
        let y = CSSNumericValue::rectify(cx, global, y);
        let z = CSSNumericValue::rectify(cx, global, z);
        check_number(&x)?;
        check_number(&y)?;
        check_number(&z)?;
        Ok(Self::new(cx, global, proto, false, &x, &y, &z, angle))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssrotate-x>
    fn X(&self) -> DoubleOrCSSNumericValue {
        DoubleOrCSSNumericValue::CSSNumericValue(self.x.get())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssrotate-x>
    fn SetX(&self, cx: &mut JSContext, value: DoubleOrCSSNumericValue) -> ErrorResult {
        let value = CSSNumericValue::rectify(cx, &self.global(), value);
        check_number(&value)?;
        self.x.set(&value);
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssrotate-y>
    fn Y(&self) -> DoubleOrCSSNumericValue {
        DoubleOrCSSNumericValue::CSSNumericValue(self.y.get())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssrotate-y>
    fn SetY(&self, cx: &mut JSContext, value: DoubleOrCSSNumericValue) -> ErrorResult {
        let value = CSSNumericValue::rectify(cx, &self.global(), value);
        check_number(&value)?;
        self.y.set(&value);
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssrotate-z>
    fn Z(&self) -> DoubleOrCSSNumericValue {
        DoubleOrCSSNumericValue::CSSNumericValue(self.z.get())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssrotate-z>
    fn SetZ(&self, cx: &mut JSContext, value: DoubleOrCSSNumericValue) -> ErrorResult {
        let value = CSSNumericValue::rectify(cx, &self.global(), value);
        check_number(&value)?;
        self.z.set(&value);
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssrotate-angle>
    fn Angle(&self) -> DomRoot<CSSNumericValue> {
        self.angle.get()
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssrotate-angle>
    fn SetAngle(&self, value: &CSSNumericValue) -> ErrorResult {
        check_angle(value)?;
        self.angle.set(value);
        Ok(())
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssscale>
#[dom_struct]
pub(crate) struct CSSScale {
    component: CSSTransformComponent,
    x: MutDom<CSSNumericValue>,
    y: MutDom<CSSNumericValue>,
    z: MutDom<CSSNumericValue>,
}

impl CSSScale {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        is_2d: bool,
        x: &CSSNumericValue,
        y: &CSSNumericValue,
        z: &CSSNumericValue,
    ) -> DomRoot<Self> {
        let component = Self {
            component: CSSTransformComponent::new_inherited(is_2d),
            x: MutDom::new(x),
            y: MutDom::new(y),
            z: MutDom::new(z),
        };
        reflect_dom_object_with_proto(cx, Box::new(component), global, proto)
    }
}

impl CSSScaleMethods<crate::DomTypeHolder> for CSSScale {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssscale-cssscale>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        x: DoubleOrCSSNumericValue,
        y: DoubleOrCSSNumericValue,
        z: Option<DoubleOrCSSNumericValue>,
    ) -> Fallible<DomRoot<Self>> {
        let is_2d = z.is_none();
        let x = CSSNumericValue::rectify(cx, global, x);
        let y = CSSNumericValue::rectify(cx, global, y);
        let z = match z {
            Some(z) => CSSNumericValue::rectify(cx, global, z),
            None => DomRoot::upcast(CSSUnitValue::new(cx, global, None, 1., "number")),
        };
        check_number(&x)?;
        check_number(&y)?;
        check_number(&z)?;
        Ok(Self::new(cx, global, proto, is_2d, &x, &y, &z))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssscale-x>
    fn X(&self) -> DoubleOrCSSNumericValue {
        DoubleOrCSSNumericValue::CSSNumericValue(self.x.get())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssscale-x>
    fn SetX(&self, cx: &mut JSContext, value: DoubleOrCSSNumericValue) -> ErrorResult {
        let value = CSSNumericValue::rectify(cx, &self.global(), value);
        check_number(&value)?;
        self.x.set(&value);
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssscale-y>
    fn Y(&self) -> DoubleOrCSSNumericValue {
        DoubleOrCSSNumericValue::CSSNumericValue(self.y.get())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssscale-y>
    fn SetY(&self, cx: &mut JSContext, value: DoubleOrCSSNumericValue) -> ErrorResult {
        let value = CSSNumericValue::rectify(cx, &self.global(), value);
        check_number(&value)?;
        self.y.set(&value);
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssscale-z>
    fn Z(&self) -> DoubleOrCSSNumericValue {
        DoubleOrCSSNumericValue::CSSNumericValue(self.z.get())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssscale-z>
    fn SetZ(&self, cx: &mut JSContext, value: DoubleOrCSSNumericValue) -> ErrorResult {
        let value = CSSNumericValue::rectify(cx, &self.global(), value);
        check_number(&value)?;
        self.z.set(&value);
        Ok(())
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssskew>
#[dom_struct]
pub(crate) struct CSSSkew {
    component: CSSTransformComponent,
    ax: MutDom<CSSNumericValue>,
    ay: MutDom<CSSNumericValue>,
}

impl CSSSkew {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        is_2d: bool,
        ax: &CSSNumericValue,
        ay: &CSSNumericValue,
    ) -> DomRoot<Self> {
        let component = Self {
            component: CSSTransformComponent::new_inherited(is_2d),
            ax: MutDom::new(ax),
            ay: MutDom::new(ay),
        };
        reflect_dom_object_with_proto(cx, Box::new(component), global, proto)
    }
}

impl CSSSkewMethods<crate::DomTypeHolder> for CSSSkew {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssskew-cssskew>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        ax: &CSSNumericValue,
        ay: &CSSNumericValue,
    ) -> Fallible<DomRoot<Self>> {
        check_angle(ax)?;
        check_angle(ay)?;
        Ok(Self::new(cx, global, proto, true, ax, ay))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssskew-ax>
    fn Ax(&self) -> DomRoot<CSSNumericValue> {
        self.ax.get()
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssskew-ax>
    fn SetAx(&self, value: &CSSNumericValue) -> ErrorResult {
        check_angle(value)?;
        self.ax.set(value);
        Ok(())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssskew-ay>
    fn Ay(&self) -> DomRoot<CSSNumericValue> {
        self.ay.get()
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssskew-ay>
    fn SetAy(&self, value: &CSSNumericValue) -> ErrorResult {
        check_angle(value)?;
        self.ay.set(value);
        Ok(())
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssskewx>
#[dom_struct]
pub(crate) struct CSSSkewX {
    component: CSSTransformComponent,
    ax: MutDom<CSSNumericValue>,
}

impl CSSSkewX {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        is_2d: bool,
        ax: &CSSNumericValue,
    ) -> DomRoot<Self> {
        let component = Self {
            component: CSSTransformComponent::new_inherited(is_2d),
            ax: MutDom::new(ax),
        };
        reflect_dom_object_with_proto(cx, Box::new(component), global, proto)
    }
}

impl CSSSkewXMethods<crate::DomTypeHolder> for CSSSkewX {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssskewx-cssskewx>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        ax: &CSSNumericValue,
    ) -> Fallible<DomRoot<Self>> {
        check_angle(ax)?;
        Ok(Self::new(cx, global, proto, true, ax))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssskewx-ax>
    fn Ax(&self) -> DomRoot<CSSNumericValue> {
        self.ax.get()
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssskewx-ax>
    fn SetAx(&self, value: &CSSNumericValue) -> ErrorResult {
        check_angle(value)?;
        self.ax.set(value);
        Ok(())
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssskewy>
#[dom_struct]
pub(crate) struct CSSSkewY {
    component: CSSTransformComponent,
    ay: MutDom<CSSNumericValue>,
}

impl CSSSkewY {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        is_2d: bool,
        ay: &CSSNumericValue,
    ) -> DomRoot<Self> {
        let component = Self {
            component: CSSTransformComponent::new_inherited(is_2d),
            ay: MutDom::new(ay),
        };
        reflect_dom_object_with_proto(cx, Box::new(component), global, proto)
    }
}

impl CSSSkewYMethods<crate::DomTypeHolder> for CSSSkewY {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssskewy-cssskewy>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        ay: &CSSNumericValue,
    ) -> Fallible<DomRoot<Self>> {
        check_angle(ay)?;
        Ok(Self::new(cx, global, proto, true, ay))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssskewy-ay>
    fn Ay(&self) -> DomRoot<CSSNumericValue> {
        self.ay.get()
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssskewy-ay>
    fn SetAy(&self, value: &CSSNumericValue) -> ErrorResult {
        check_angle(value)?;
        self.ay.set(value);
        Ok(())
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssperspective>
#[dom_struct]
pub(crate) struct CSSPerspective {
    component: CSSTransformComponent,
    /// Either a numeric value or a keyword.
    length: MutDom<CSSStyleValue>,
}

impl CSSPerspective {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        length: &CSSStyleValue,
    ) -> DomRoot<Self> {
        let component = Self {
            component: CSSTransformComponent::new_inherited(false),
            length: MutDom::new(length),
        };
        reflect_dom_object_with_proto(cx, Box::new(component), global, proto)
    }

    fn rectify(
        cx: &mut JSContext,
        global: &GlobalScope,
        length: CSSNumericValueOrStringOrCSSKeywordValue,
    ) -> Fallible<DomRoot<CSSStyleValue>> {
        let keyword = match length {
            CSSNumericValueOrStringOrCSSKeywordValue::CSSNumericValue(length) => {
                check_length(&length)?;
                return Ok(DomRoot::upcast(length));
            },
            CSSNumericValueOrStringOrCSSKeywordValue::String(keyword) => {
                CSSKeywordValue::new(cx, global, None, keyword.to_string())
            },
            CSSNumericValueOrStringOrCSSKeywordValue::CSSKeywordValue(keyword) => keyword,
        };
        check(keyword.value().eq_ignore_ascii_case("none"))?;
        Ok(DomRoot::upcast(keyword))
    }
}

impl CSSPerspectiveMethods<crate::DomTypeHolder> for CSSPerspective {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssperspective-cssperspective>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        length: CSSNumericValueOrStringOrCSSKeywordValue,
    ) -> Fallible<DomRoot<Self>> {
        let length = Self::rectify(cx, global, length)?;
        Ok(Self::new(cx, global, proto, &length))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssperspective-length>
    fn Length(&self) -> CSSNumericValueOrStringOrCSSKeywordValue {
        let length = self.length.get();
        match DomRoot::downcast::<CSSNumericValue>(length.clone()) {
            Some(length) => CSSNumericValueOrStringOrCSSKeywordValue::CSSNumericValue(length),
            None => match DomRoot::downcast::<CSSKeywordValue>(length) {
                Some(keyword) => CSSNumericValueOrStringOrCSSKeywordValue::CSSKeywordValue(keyword),
                None => CSSNumericValueOrStringOrCSSKeywordValue::String(DOMString::new()),
            },
        }
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssperspective-length>
    fn SetLength(
        &self,
        cx: &mut JSContext,
        length: CSSNumericValueOrStringOrCSSKeywordValue,
    ) -> ErrorResult {
        let length = Self::rectify(cx, &self.global(), length)?;
        self.length.set(&length);
        Ok(())
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssmatrixcomponent>
#[dom_struct]
pub(crate) struct CSSMatrixComponent {
    component: CSSTransformComponent,
    matrix: MutDom<DOMMatrix>,
}

impl CSSMatrixComponent {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        is_2d: bool,
        matrix: &DOMMatrix,
    ) -> DomRoot<Self> {
        let component = Self {
            component: CSSTransformComponent::new_inherited(is_2d),
            matrix: MutDom::new(matrix),
        };
        reflect_dom_object_with_proto(cx, Box::new(component), global, proto)
    }
}

impl CSSMatrixComponentMethods<crate::DomTypeHolder> for CSSMatrixComponent {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmatrixcomponent-cssmatrixcomponent>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        matrix: &DOMMatrixReadOnly,
        options: &CSSMatrixComponentOptions,
    ) -> DomRoot<Self> {
        let is_2d = options.is2D.unwrap_or(matrix.is2D());
        let matrix = DOMMatrix::from_readonly(global, matrix, cx);
        Self::new(cx, global, proto, is_2d, &matrix)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmatrixcomponent-matrix>
    fn Matrix(&self) -> DomRoot<DOMMatrix> {
        self.matrix.get()
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmatrixcomponent-matrix>
    fn SetMatrix(&self, matrix: &DOMMatrix) {
        self.matrix.set(matrix);
    }
}
