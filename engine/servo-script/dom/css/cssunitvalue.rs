/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::error::{Error, Fallible};
use script_bindings::num::Finite;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::USVString;

use crate::dom::bindings::codegen::Bindings::CSSUnitValueBinding::CSSUnitValueMethods;
use crate::dom::bindings::conversions::DerivedFrom;
use crate::dom::cssnumericvalue::CSSNumericValue;
use crate::dom::globalscope::GlobalScope;
use crate::dom::typed_numeric::{NumericType, Unit};

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssunitvalue>
#[dom_struct]
pub(crate) struct CSSUnitValue {
    numeric_value: CSSNumericValue,
    /// Never infinite, as scripts cannot be given that.
    value: Cell<f64>,
    #[ignore_malloc_size_of = "Static"]
    unit: &'static str,
}

impl CSSUnitValue {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &impl DerivedFrom<GlobalScope>,
        proto: Option<HandleObject>,
        value: f64,
        unit: &str,
    ) -> DomRoot<Self> {
        let unit = Unit::find(unit);
        debug_assert!(unit.is_some());
        let (unit, numeric_type) = unit.map_or(("number", NumericType::default()), |unit| {
            (unit.name, unit.numeric_type())
        });
        let value = if value.is_nan() {
            0.
        } else {
            value.clamp(f64::MIN, f64::MAX)
        };
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                numeric_value: CSSNumericValue::new_inherited(numeric_type, 1, 1),
                value: Cell::new(value),
                unit,
            }),
            global,
            proto,
        )
    }

    pub(crate) fn value(&self) -> f64 {
        self.value.get()
    }

    pub(crate) fn unit(&self) -> &'static str {
        self.unit
    }

    /// As a stylesheet writes it.
    pub(crate) fn text(&self) -> String {
        let unit = match self.unit {
            "number" => "",
            "percent" => "%",
            unit => unit,
        };
        format!("{}{}", self.value.get(), unit)
    }
}

impl CSSUnitValueMethods<crate::DomTypeHolder> for CSSUnitValue {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssunitvalue-cssunitvalue>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        value: Finite<f64>,
        unit: USVString,
    ) -> Fallible<DomRoot<Self>> {
        if Unit::find(&unit.0).is_none() {
            return Err(Error::Type(c"Not a unit of CSS".to_owned()));
        }
        Ok(Self::new(cx, global, proto, *value, &unit.0))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssunitvalue-value>
    fn Value(&self) -> Finite<f64> {
        Finite::wrap(self.value.get())
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssunitvalue-value>
    fn SetValue(&self, value: Finite<f64>) {
        self.value.set(*value);
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssunitvalue-unit>
    fn Unit(&self) -> USVString {
        USVString(self.unit.to_owned())
    }
}
