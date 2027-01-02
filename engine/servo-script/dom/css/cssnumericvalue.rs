/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: numbers with a unit and sums of them, as scripts see them.

use cssparser::{Parser, Token};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::error::{Error, Fallible};
use script_bindings::reflector::{Reflector, reflect_dom_object, reflect_dom_object_with_proto};
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::USVString;
use style::parser::Parse;
use style::stylesheets::{CssRuleType, UrlExtraData};
use style::typed_om::numeric_declaration::NumericDeclaration;
use style::typed_om::{MathValue, NumericValue, ToTyped};
use style_traits::ParsingMode;

use crate::css::css::parser_context_for_anonymous_content;
use crate::dom::bindings::codegen::Bindings::CSSNumericArrayBinding::CSSNumericArrayMethods;
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::{
    CSSMathClampMethods, CSSMathInvertMethods, CSSMathMaxMethods, CSSMathMinMethods,
    CSSMathNegateMethods, CSSMathOperator, CSSMathProductMethods, CSSMathSumMethods,
    CSSMathValueMethods, CSSNumericBaseType, CSSNumericType, CSSNumericValueMethods,
};
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::cssstylevalue::CSSStyleValue;
use crate::dom::cssunitvalue::CSSUnitValue;
use crate::dom::globalscope::GlobalScope;
use crate::dom::typed_numeric::{BaseType, NumericType, SumValue, Unit};

/// How deep a page can nest values, as everything below works recursively.
const MAX_DEPTH: u16 = 200;

/// How many values can be in one. The same one can be in another twice, so that the size could
/// double with every step.
const MAX_SIZE: u32 = 100_000;

fn type_error() -> Error {
    Error::Type(c"The types of these values do not fit".to_owned())
}

/// The shortest way to write the number, not the nearest one that fits.
fn widen(value: f32) -> f64 {
    value.to_string().parse().unwrap_or(value as f64)
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericvalue>
#[dom_struct]
pub(crate) struct CSSNumericValue {
    style_value: CSSStyleValue,
    #[no_trace]
    numeric_type: NumericType,
    depth: u16,
    size: u32,
}

impl CSSNumericValue {
    pub(crate) fn new_inherited(numeric_type: NumericType, depth: u16, size: u32) -> Self {
        Self {
            style_value: CSSStyleValue::new_inherited(String::new()),
            numeric_type,
            depth,
            size,
        }
    }

    pub(crate) fn as_unit_value(&self) -> Option<&CSSUnitValue> {
        self.downcast::<CSSUnitValue>()
    }

    pub(crate) fn numeric_type(&self) -> &NumericType {
        &self.numeric_type
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#rectify-a-numberish-value>
    pub(crate) fn rectify(
        cx: &mut JSContext,
        global: &GlobalScope,
        value: DoubleOrCSSNumericValue,
    ) -> DomRoot<CSSNumericValue> {
        match value {
            DoubleOrCSSNumericValue::Double(value) => {
                DomRoot::upcast(CSSUnitValue::new(cx, global, None, *value, "number"))
            },
            DoubleOrCSSNumericValue::CSSNumericValue(value) => value,
        }
    }

    fn rectify_all(
        cx: &mut JSContext,
        global: &GlobalScope,
        values: Vec<DoubleOrCSSNumericValue>,
    ) -> Vec<DomRoot<CSSNumericValue>> {
        values
            .into_iter()
            .map(|value| Self::rectify(cx, global, value))
            .collect()
    }

    /// Makes an object of a value of the style engine.
    pub(crate) fn from_style(
        cx: &mut JSContext,
        global: &GlobalScope,
        value: &NumericValue,
    ) -> Option<DomRoot<CSSNumericValue>> {
        let value = match value {
            NumericValue::Unit(value) => {
                Unit::find(value.unit_str())?;
                let value =
                    CSSUnitValue::new(cx, global, None, widen(value.value), value.unit_str());
                return Some(DomRoot::upcast(value));
            },
            NumericValue::Math(value) => value,
        };
        let (operator, values) = match value {
            MathValue::Sum(sum) => (CSSMathOperator::Sum, &*sum.values),
            MathValue::Product(product) => (CSSMathOperator::Product, &*product.values),
            MathValue::Min(min) => (CSSMathOperator::Min, &*min.values),
            MathValue::Max(max) => (CSSMathOperator::Max, &*max.values),
            MathValue::Clamp(clamp) => (CSSMathOperator::Clamp, &clamp.values[..]),
            MathValue::Negate(negate) => (
                CSSMathOperator::Negate,
                std::slice::from_ref(&*negate.value),
            ),
            MathValue::Invert(invert) => (
                CSSMathOperator::Invert,
                std::slice::from_ref(&*invert.value),
            ),
        };
        let values = values
            .iter()
            .map(|value| Self::from_style(cx, global, value))
            .collect::<Option<Vec<_>>>()?;
        CSSMathValue::create(cx, global, None, operator, &values).ok()
    }

    /// As a stylesheet writes it.
    pub(crate) fn text(&self) -> String {
        let mut text = String::new();
        self.write(&mut text, false, false);
        text
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#serialize-a-cssnumericvalue>
    fn write(&self, text: &mut String, nested: bool, without_parentheses: bool) {
        let Some(math) = self.downcast::<CSSMathValue>() else {
            if let Some(value) = self.as_unit_value() {
                text.push_str(&value.text());
            }
            return;
        };
        let function = match math.operator {
            CSSMathOperator::Min => "min(",
            CSSMathOperator::Max => "max(",
            CSSMathOperator::Clamp => "clamp(",
            _ if without_parentheses => "",
            _ if nested => "(",
            _ => "calc(",
        };
        text.push_str(function);
        match math.operator {
            CSSMathOperator::Min | CSSMathOperator::Max | CSSMathOperator::Clamp => {
                for (index, value) in math.values.iter().enumerate() {
                    if index > 0 {
                        text.push_str(", ");
                    }
                    value.write(text, true, true);
                }
            },
            CSSMathOperator::Sum | CSSMathOperator::Product => {
                let (sign, opposite, opposite_sign) = match math.operator {
                    CSSMathOperator::Sum => (" + ", CSSMathOperator::Negate, " - "),
                    _ => (" * ", CSSMathOperator::Invert, " / "),
                };
                for (index, value) in math.values.iter().enumerate() {
                    let inner = value
                        .downcast::<CSSMathValue>()
                        .filter(|value| index > 0 && value.operator == opposite)
                        .and_then(|value| value.values.first());
                    if let Some(inner) = inner {
                        text.push_str(opposite_sign);
                        inner.write(text, true, false);
                    } else {
                        if index > 0 {
                            text.push_str(sign);
                        }
                        value.write(text, true, false);
                    }
                }
            },
            CSSMathOperator::Negate | CSSMathOperator::Invert => {
                text.push_str(match math.operator {
                    CSSMathOperator::Negate => "-",
                    _ => "1 / ",
                });
                if let Some(value) = math.values.first() {
                    value.write(text, true, false);
                }
            },
        }
        if !function.is_empty() {
            text.push(')');
        }
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#create-a-sum-value>
    fn sum_value(&self) -> Option<SumValue> {
        let Some(math) = self.downcast::<CSSMathValue>() else {
            let value = self.as_unit_value()?;
            return SumValue::of_unit(value.value(), value.unit());
        };
        let mut values = math
            .values
            .iter()
            .map(|value| value.sum_value())
            .collect::<Option<Vec<_>>>()?;
        match math.operator {
            CSSMathOperator::Sum => SumValue::sum(values),
            CSSMathOperator::Product => SumValue::product(values),
            CSSMathOperator::Negate => values.pop().map(SumValue::negate),
            CSSMathOperator::Invert => values.pop()?.invert(),
            CSSMathOperator::Min => SumValue::choose(values, f64::min),
            CSSMathOperator::Max => SumValue::choose(values, f64::max),
            CSSMathOperator::Clamp => {
                let upper = values.pop()?;
                let value = SumValue::choose(values, f64::max)?;
                SumValue::choose(vec![value, upper], f64::min)
            },
        }
    }

    /// The number of this in a unit, if it can be expressed in that.
    pub(crate) fn to_unit(&self, unit: &str) -> Option<f64> {
        self.sum_value()?.to_unit(&Unit::find(unit)?)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#equal-numeric-value>
    fn is_equal(&self, other: &CSSNumericValue) -> bool {
        match (
            self.downcast::<CSSMathValue>(),
            other.downcast::<CSSMathValue>(),
        ) {
            (Some(one), Some(two)) => {
                one.operator == two.operator &&
                    one.values.len() == two.values.len() &&
                    one.values
                        .iter()
                        .zip(two.values.iter())
                        .all(|(one, two)| one.is_equal(two))
            },
            (None, None) => match (self.as_unit_value(), other.as_unit_value()) {
                (Some(one), Some(two)) => one.value() == two.value() && one.unit() == two.unit(),
                _ => false,
            },
            _ => false,
        }
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#cssmath-negate-a-cssnumericvalue>
    fn negated(&self, cx: &mut JSContext, global: &GlobalScope) -> Fallible<DomRoot<Self>> {
        if let Some(value) = self.as_unit_value() {
            let value = CSSUnitValue::new(cx, global, None, -value.value(), value.unit());
            return Ok(DomRoot::upcast(value));
        }
        self.opposite(cx, global, CSSMathOperator::Negate)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#cssmath-invert-a-cssnumericvalue>
    fn inverted(&self, cx: &mut JSContext, global: &GlobalScope) -> Fallible<DomRoot<Self>> {
        if let Some(value) = self
            .as_unit_value()
            .filter(|value| value.unit() == "number")
        {
            if value.value() == 0. {
                return Err(Error::Range(c"Cannot divide by zero".to_owned()));
            }
            let value = CSSUnitValue::new(cx, global, None, 1. / value.value(), "number");
            return Ok(DomRoot::upcast(value));
        }
        self.opposite(cx, global, CSSMathOperator::Invert)
    }

    fn opposite(
        &self,
        cx: &mut JSContext,
        global: &GlobalScope,
        operator: CSSMathOperator,
    ) -> Fallible<DomRoot<Self>> {
        if let Some(math) = self
            .downcast::<CSSMathValue>()
            .filter(|math| math.operator == operator) &&
            let Some(inner) = math.values.first()
        {
            return Ok(inner.as_rooted());
        }
        CSSMathValue::create(cx, global, None, operator, &[DomRoot::from_ref(self)])
    }

    /// What `add()`, `mul()`, `min()` and `max()` have in common.
    fn combine(
        &self,
        cx: &mut JSContext,
        global: &GlobalScope,
        operator: CSSMathOperator,
        others: Vec<DomRoot<CSSNumericValue>>,
    ) -> Fallible<DomRoot<CSSNumericValue>> {
        if others.is_empty() {
            return Ok(DomRoot::from_ref(self));
        }
        let mut values = match self
            .downcast::<CSSMathValue>()
            .filter(|math| math.operator == operator)
        {
            Some(math) => math.values.iter().map(|value| value.as_rooted()).collect(),
            None => vec![DomRoot::from_ref(self)],
        };
        values.extend(others);
        if let Some((value, unit)) = Self::simplify(operator, &values) {
            let value = CSSUnitValue::new(cx, global, None, value, unit);
            return Ok(DomRoot::upcast(value));
        }
        CSSMathValue::create(cx, global, None, operator, &values)
    }

    /// One number with a unit instead of several, if possible.
    fn simplify(
        operator: CSSMathOperator,
        values: &[DomRoot<CSSNumericValue>],
    ) -> Option<(f64, &'static str)> {
        let values = values
            .iter()
            .map(|value| {
                let value = value.as_unit_value()?;
                Some((value.value(), value.unit()))
            })
            .collect::<Option<Vec<_>>>()?;
        let numbers = values.iter().map(|(value, _)| *value);
        if operator == CSSMathOperator::Product {
            let mut units = values.iter().filter(|(_, unit)| *unit != "number");
            let unit = units.next().map_or("number", |(_, unit)| unit);
            return units
                .next()
                .is_none()
                .then(|| (numbers.product::<f64>(), unit));
        }
        let (_, unit) = *values.first()?;
        if values.iter().any(|(_, other)| *other != unit) {
            return None;
        }
        let value = match operator {
            CSSMathOperator::Sum => numbers.sum::<f64>(),
            CSSMathOperator::Min => numbers.reduce(f64::min)?,
            CSSMathOperator::Max => numbers.reduce(f64::max)?,
            _ => return None,
        };
        Some((value, unit))
    }
}

impl CSSNumericValueMethods<crate::DomTypeHolder> for CSSNumericValue {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-add>
    fn Add(
        &self,
        cx: &mut JSContext,
        values: Vec<DoubleOrCSSNumericValue>,
    ) -> Fallible<DomRoot<CSSNumericValue>> {
        let global = self.global();
        let values = Self::rectify_all(cx, &global, values);
        self.combine(cx, &global, CSSMathOperator::Sum, values)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-sub>
    fn Sub(
        &self,
        cx: &mut JSContext,
        values: Vec<DoubleOrCSSNumericValue>,
    ) -> Fallible<DomRoot<CSSNumericValue>> {
        let global = self.global();
        let values = Self::rectify_all(cx, &global, values)
            .iter()
            .map(|value| value.negated(cx, &global))
            .collect::<Fallible<_>>()?;
        self.combine(cx, &global, CSSMathOperator::Sum, values)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-mul>
    fn Mul(
        &self,
        cx: &mut JSContext,
        values: Vec<DoubleOrCSSNumericValue>,
    ) -> Fallible<DomRoot<CSSNumericValue>> {
        let global = self.global();
        let values = Self::rectify_all(cx, &global, values);
        self.combine(cx, &global, CSSMathOperator::Product, values)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-div>
    fn Div(
        &self,
        cx: &mut JSContext,
        values: Vec<DoubleOrCSSNumericValue>,
    ) -> Fallible<DomRoot<CSSNumericValue>> {
        let global = self.global();
        let values = Self::rectify_all(cx, &global, values)
            .iter()
            .map(|value| value.inverted(cx, &global))
            .collect::<Fallible<_>>()?;
        self.combine(cx, &global, CSSMathOperator::Product, values)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-min>
    fn Min(
        &self,
        cx: &mut JSContext,
        values: Vec<DoubleOrCSSNumericValue>,
    ) -> Fallible<DomRoot<CSSNumericValue>> {
        let global = self.global();
        let values = Self::rectify_all(cx, &global, values);
        self.combine(cx, &global, CSSMathOperator::Min, values)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-max>
    fn Max(
        &self,
        cx: &mut JSContext,
        values: Vec<DoubleOrCSSNumericValue>,
    ) -> Fallible<DomRoot<CSSNumericValue>> {
        let global = self.global();
        let values = Self::rectify_all(cx, &global, values);
        self.combine(cx, &global, CSSMathOperator::Max, values)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-equals>
    fn Equals(&self, cx: &mut JSContext, values: Vec<DoubleOrCSSNumericValue>) -> bool {
        Self::rectify_all(cx, &self.global(), values)
            .iter()
            .all(|value| self.is_equal(value))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-to>
    fn To(&self, cx: &mut JSContext, unit: USVString) -> Fallible<DomRoot<CSSUnitValue>> {
        let unit = Unit::find(&unit.0).ok_or(Error::Syntax(None))?;
        let value = self
            .sum_value()
            .and_then(|sum| sum.to_unit(&unit))
            .ok_or_else(type_error)?;
        Ok(CSSUnitValue::new(
            cx,
            &*self.global(),
            None,
            value,
            unit.name,
        ))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-tosum>
    fn ToSum(&self, cx: &mut JSContext, units: Vec<USVString>) -> Fallible<DomRoot<CSSMathSum>> {
        let units = units
            .iter()
            .map(|unit| Unit::find(&unit.0))
            .collect::<Option<Vec<_>>>()
            .ok_or(Error::Syntax(None))?;
        let global = self.global();
        let values: Vec<DomRoot<CSSNumericValue>> = self
            .sum_value()
            .and_then(|sum| sum.to_units(&units))
            .ok_or_else(type_error)?
            .into_iter()
            .map(|(value, unit)| {
                DomRoot::upcast(CSSUnitValue::new(cx, &*global, None, value, unit))
            })
            .collect();
        let sum = CSSMathValue::create(cx, &global, None, CSSMathOperator::Sum, &values)?;
        DomRoot::downcast(sum).ok_or_else(type_error)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-type>
    fn Type(&self) -> CSSNumericType {
        let power = |base| Some(self.numeric_type.power(base)).filter(|power| *power != 0);
        CSSNumericType {
            length: power(BaseType::Length),
            angle: power(BaseType::Angle),
            time: power(BaseType::Time),
            frequency: power(BaseType::Frequency),
            resolution: power(BaseType::Resolution),
            flex: power(BaseType::Flex),
            percent: power(BaseType::Percent),
            percentHint: self.numeric_type.percent_hint().map(|hint| match hint {
                BaseType::Length => CSSNumericBaseType::Length,
                BaseType::Angle => CSSNumericBaseType::Angle,
                BaseType::Time => CSSNumericBaseType::Time,
                BaseType::Frequency => CSSNumericBaseType::Frequency,
                BaseType::Resolution => CSSNumericBaseType::Resolution,
                BaseType::Flex => CSSNumericBaseType::Flex,
                BaseType::Percent => CSSNumericBaseType::Percent,
            }),
        }
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-parse>
    fn Parse(
        cx: &mut JSContext,
        global: &GlobalScope,
        text: USVString,
    ) -> Fallible<DomRoot<CSSNumericValue>> {
        let error = || Error::Syntax(None);
        let found = {
            let mut input = Parser::new(&text.0);
            let found = match input.next().map_err(|_| error())? {
                Token::Number { value, .. } => Some((widen(*value), "number")),
                Token::Percentage { unit_value, .. } => {
                    Some((widen(*unit_value * 100.), "percent"))
                },
                Token::Dimension { value, unit, .. } => {
                    let unit = Unit::find(unit).ok_or_else(error)?;
                    // These are units only for the methods.
                    if matches!(unit.name, "number" | "percent") {
                        return Err(error());
                    }
                    Some((widen(*value), unit.name))
                },
                Token::Function(_) => None,
                _ => return Err(error()),
            };
            if found.is_some() {
                input.expect_exhausted().map_err(|_| error())?;
            }
            found
        };
        if let Some((value, unit)) = found {
            return Ok(DomRoot::upcast(CSSUnitValue::new(
                cx, global, None, value, unit,
            )));
        }
        let value = {
            let url_data = UrlExtraData(global.get_url().get_arc());
            let context = parser_context_for_anonymous_content(
                CssRuleType::Style,
                ParsingMode::DEFAULT,
                &url_data,
            );
            let mut input = Parser::new(&text.0);
            let value = NumericDeclaration::parse(&context, &mut input).map_err(|_| error())?;
            input.expect_exhausted().map_err(|_| error())?;
            value.to_numeric_value().ok_or_else(error)?
        };
        Self::from_style(cx, global, &value).ok_or_else(error)
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssmathvalue>
#[dom_struct]
pub(crate) struct CSSMathValue {
    numeric_value: CSSNumericValue,
    operator: CSSMathOperator,
    /// Never empty. There is one for `negate` and `invert`, and three for `clamp`.
    values: Vec<Dom<CSSNumericValue>>,
    array: MutNullableDom<CSSNumericArray>,
}

impl CSSMathValue {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn new_inherited(
        operator: CSSMathOperator,
        values: &[DomRoot<CSSNumericValue>],
    ) -> Fallible<Self> {
        let (first, others) = values.split_first().ok_or(Error::Syntax(None))?;
        let mut types = others.iter().map(|value| &value.numeric_type);
        let first = first.numeric_type.clone();
        let numeric_type = match operator {
            CSSMathOperator::Invert => first.invert(),
            CSSMathOperator::Product => types.try_fold(first, |all, next| all.multiply(next)),
            _ => types.try_fold(first, |all, next| all.add(next)),
        }
        .ok_or_else(type_error)?;
        let depth = 1 + values.iter().map(|value| value.depth).max().unwrap_or(0);
        let size = values
            .iter()
            .fold(1, |size: u32, value| size.saturating_add(value.size));
        if depth > MAX_DEPTH || size > MAX_SIZE {
            return Err(Error::Range(c"This value is too large".to_owned()));
        }
        Ok(Self {
            numeric_value: CSSNumericValue::new_inherited(numeric_type, depth, size),
            operator,
            values: values.iter().map(|value| Dom::from_ref(&**value)).collect(),
            array: Default::default(),
        })
    }

    /// Makes an object of the class for the operator.
    pub(crate) fn create(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        operator: CSSMathOperator,
        values: &[DomRoot<CSSNumericValue>],
    ) -> Fallible<DomRoot<CSSNumericValue>> {
        let math_value = Self::new_inherited(operator, values)?;
        macro_rules! create {
            ($class:ident) => {
                DomRoot::upcast(reflect_dom_object_with_proto(
                    cx,
                    Box::new($class { math_value }),
                    global,
                    proto,
                ))
            };
        }
        Ok(match operator {
            CSSMathOperator::Sum => create!(CSSMathSum),
            CSSMathOperator::Product => create!(CSSMathProduct),
            CSSMathOperator::Negate => create!(CSSMathNegate),
            CSSMathOperator::Invert => create!(CSSMathInvert),
            CSSMathOperator::Min => create!(CSSMathMin),
            CSSMathOperator::Max => create!(CSSMathMax),
            CSSMathOperator::Clamp => create!(CSSMathClamp),
        })
    }

    fn array(&self, cx: &mut JSContext) -> DomRoot<CSSNumericArray> {
        self.array.or_init(|| {
            let array = CSSNumericArray {
                reflector: Reflector::new(),
                values: self
                    .values
                    .iter()
                    .map(|value| Dom::from_ref(&**value))
                    .collect(),
            };
            reflect_dom_object(cx, Box::new(array), &*self.global())
        })
    }

    fn value(&self, index: usize) -> DomRoot<CSSNumericValue> {
        self.values[index].as_rooted()
    }
}

impl CSSMathValueMethods<crate::DomTypeHolder> for CSSMathValue {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmathvalue-operator>
    fn Operator(&self) -> CSSMathOperator {
        self.operator
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericarray>
#[dom_struct]
pub(crate) struct CSSNumericArray {
    reflector: Reflector,
    values: Vec<Dom<CSSNumericValue>>,
}

impl CSSNumericArrayMethods<crate::DomTypeHolder> for CSSNumericArray {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericarray-length>
    fn Length(&self) -> u32 {
        self.values.len() as u32
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericarray>
    fn IndexedGetter(&self, index: u32) -> Option<DomRoot<CSSNumericValue>> {
        self.values
            .get(index as usize)
            .map(|value| value.as_rooted())
    }
}

macro_rules! math_class {
    ($class:ident) => {
        /// <https://drafts.css-houdini.org/css-typed-om-1/#complex-numeric>
        #[dom_struct]
        pub(crate) struct $class {
            math_value: CSSMathValue,
        }
    };
}

macro_rules! math_class_of_several {
    ($class:ident, $methods:ident, $operator:ident) => {
        math_class!($class);

        impl $methods<crate::DomTypeHolder> for $class {
            /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmathsum-cssmathsum>
            fn Constructor(
                cx: &mut JSContext,
                global: &GlobalScope,
                proto: Option<HandleObject>,
                values: Vec<DoubleOrCSSNumericValue>,
            ) -> Fallible<DomRoot<Self>> {
                let values = CSSNumericValue::rectify_all(cx, global, values);
                let operator = CSSMathOperator::$operator;
                let value = CSSMathValue::create(cx, global, proto, operator, &values)?;
                DomRoot::downcast(value).ok_or_else(type_error)
            }

            /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmathsum-values>
            fn Values(&self, cx: &mut JSContext) -> DomRoot<CSSNumericArray> {
                self.math_value.array(cx)
            }
        }
    };
}

macro_rules! math_class_of_one {
    ($class:ident, $methods:ident, $operator:ident) => {
        math_class!($class);

        impl $methods<crate::DomTypeHolder> for $class {
            /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmathnegate-cssmathnegate>
            fn Constructor(
                cx: &mut JSContext,
                global: &GlobalScope,
                proto: Option<HandleObject>,
                value: DoubleOrCSSNumericValue,
            ) -> Fallible<DomRoot<Self>> {
                let value = CSSNumericValue::rectify(cx, global, value);
                let operator = CSSMathOperator::$operator;
                let value = CSSMathValue::create(cx, global, proto, operator, &[value])?;
                DomRoot::downcast(value).ok_or_else(type_error)
            }

            /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmathnegate-value>
            fn Value(&self) -> DomRoot<CSSNumericValue> {
                self.math_value.value(0)
            }
        }
    };
}

math_class_of_several!(CSSMathSum, CSSMathSumMethods, Sum);
math_class_of_several!(CSSMathProduct, CSSMathProductMethods, Product);
math_class_of_several!(CSSMathMin, CSSMathMinMethods, Min);
math_class_of_several!(CSSMathMax, CSSMathMaxMethods, Max);
math_class_of_one!(CSSMathNegate, CSSMathNegateMethods, Negate);
math_class_of_one!(CSSMathInvert, CSSMathInvertMethods, Invert);
math_class!(CSSMathClamp);

impl CSSMathClampMethods<crate::DomTypeHolder> for CSSMathClamp {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmathclamp-cssmathclamp>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        lower: DoubleOrCSSNumericValue,
        value: DoubleOrCSSNumericValue,
        upper: DoubleOrCSSNumericValue,
    ) -> Fallible<DomRoot<Self>> {
        let values = CSSNumericValue::rectify_all(cx, global, vec![lower, value, upper]);
        let value = CSSMathValue::create(cx, global, proto, CSSMathOperator::Clamp, &values)?;
        DomRoot::downcast(value).ok_or_else(type_error)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmathclamp-lower>
    fn Lower(&self) -> DomRoot<CSSNumericValue> {
        self.math_value.value(0)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmathclamp-value>
    fn Value(&self) -> DomRoot<CSSNumericValue> {
        self.math_value.value(1)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssmathclamp-upper>
    fn Upper(&self) -> DomRoot<CSSNumericValue> {
        self.math_value.value(2)
    }
}
