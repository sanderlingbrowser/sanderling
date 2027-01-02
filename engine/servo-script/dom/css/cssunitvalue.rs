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
use crate::dom::cssnumericvalue::CSSNumericValue;
use crate::dom::window::Window;

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssunitvalue>
#[dom_struct]
pub(crate) struct CSSUnitValue {
    numeric_value: CSSNumericValue,
    value: Cell<f64>,
    unit: String,
}

impl CSSUnitValue {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        value: f64,
        unit: &str,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                numeric_value: CSSNumericValue::new_inherited(),
                value: Cell::new(value),
                unit: unit.to_owned(),
            }),
            window,
            proto,
        )
    }

    /// Whether this is the name of a unit, in small letters.
    pub(crate) fn is_unit(unit: &str) -> bool {
        matches!(
            unit,
            "number" | "percent" |
                "em" | "rem" | "ex" | "rex" | "cap" | "rcap" | "ch" | "rch" | "ic" | "ric" |
                "lh" | "rlh" |
                "vw" | "vh" | "vi" | "vb" | "vmin" | "vmax" |
                "svw" | "svh" | "svi" | "svb" | "svmin" | "svmax" |
                "lvw" | "lvh" | "lvi" | "lvb" | "lvmin" | "lvmax" |
                "dvw" | "dvh" | "dvi" | "dvb" | "dvmin" | "dvmax" |
                "cqw" | "cqh" | "cqi" | "cqb" | "cqmin" | "cqmax" |
                "cm" | "mm" | "q" | "in" | "pt" | "pc" | "px" |
                "deg" | "grad" | "rad" | "turn" |
                "s" | "ms" | "hz" | "khz" | "dpi" | "dpcm" | "dppx" | "x" | "fr"
        )
    }

    pub(crate) fn value(&self) -> f64 {
        self.value.get()
    }

    pub(crate) fn unit(&self) -> &str {
        &self.unit
    }

    /// As a stylesheet writes it.
    pub(crate) fn text(&self) -> String {
        let unit = match &*self.unit {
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
        window: &Window,
        proto: Option<HandleObject>,
        value: Finite<f64>,
        unit: USVString,
    ) -> Fallible<DomRoot<Self>> {
        let unit = unit.0.to_ascii_lowercase();
        if !Self::is_unit(&unit) {
            return Err(Error::Type(c"Not a unit of CSS".to_owned()));
        }
        Ok(Self::new(cx, window, proto, *value, &unit))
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
        USVString(self.unit.clone())
    }
}
