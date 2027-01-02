/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: numbers with a unit, as scripts see them. Only animations that follow scrolling have
//! them so far.

use cssparser::{Parser, Token};
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::error::{Error, Fallible};
use script_bindings::root::DomRoot;
use script_bindings::str::USVString;

use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::CSSNumericValueMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::cssstylevalue::CSSStyleValue;
use crate::dom::cssunitvalue::CSSUnitValue;
use crate::dom::window::Window;

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericvalue>
#[dom_struct]
pub(crate) struct CSSNumericValue {
    style_value: CSSStyleValue,
}

impl CSSNumericValue {
    pub(crate) fn new_inherited() -> Self {
        Self {
            style_value: CSSStyleValue::new_inherited(String::new()),
        }
    }

    pub(crate) fn as_unit_value(&self) -> Option<&CSSUnitValue> {
        self.downcast::<CSSUnitValue>()
    }
}

impl CSSNumericValueMethods<crate::DomTypeHolder> for CSSNumericValue {
    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-parse>
    fn Parse(
        cx: &mut JSContext,
        window: &Window,
        text: USVString,
    ) -> Fallible<DomRoot<CSSNumericValue>> {
        // Sums and the like are not supported.
        let error = || Error::Syntax(None);
        let (value, unit) = {
            let mut input = Parser::new(&text.0);
            let found = match input.next().map_err(|_| error())? {
                Token::Number { value, .. } => (*value, "number".to_owned()),
                Token::Percentage { unit_value, .. } => (*unit_value * 100., "percent".to_owned()),
                Token::Dimension { value, unit, .. } => (*value, unit.to_ascii_lowercase()),
                _ => return Err(error()),
            };
            input.expect_exhausted().map_err(|_| error())?;
            found
        };
        // The shortest way to write the number, not the nearest one that fits.
        let value = value.to_string().parse().unwrap_or(value as f64);
        if !CSSUnitValue::is_unit(&unit) {
            return Err(error());
        }
        let value = CSSUnitValue::new(cx, window, None, value, &unit);
        Ok(DomRoot::upcast(value))
    }
}
