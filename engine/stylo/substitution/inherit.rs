/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: `inherit()`, the custom property of the parent element, or of the caller
//! inside of a function.
//! <https://drafts.csswg.org/css-values-5/#inherit-notation>

use super::{
    ArbitraryDeclarationValue, Substitution, SubstitutionParserContext,
    SubstitutionReplacementContext, VarFunction,
};
use crate::custom_properties::VariableValue;
use crate::derives::*;
use crate::properties_and_values::value::ComputedValue as ComputedRegisteredValue;
use cssparser::Parser;
use style_traits::ParseError;

/// `inherit(<custom-property-name>, <declaration-value>?)`, with the syntax of `var()`.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct InheritFunction(pub VarFunction);

impl InheritFunction {
    /// Parses the arguments.
    pub fn parse(
        input: &mut Parser,
        context: &mut SubstitutionParserContext,
    ) -> Result<Self, ParseError> {
        VarFunction::parse(input, context).map(Self)
    }

    /// Replaces the function with the value, or else with the fallback.
    pub fn replace<'a>(
        &'a self,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Result<Substitution<'a>, ()> {
        let computed_context = context.computed_context;
        // The value is not one of this element's, so its style cannot be used for others.
        computed_context
            .rule_cache_conditions
            .borrow_mut()
            .set_uncacheable();
        let name = self.0.replace_name(source, context);
        let value = name.value.and_then(|name| {
            let registration = context.stylist.get_custom_property_registration(&name.0);
            let value = match context.caller {
                Some(caller) => caller.get_var(registration, &name.0),
                None => computed_context
                    .inherited_custom_properties()
                    .get(registration, &name.0),
            };
            value.filter(|value| !is_unfinished(value)).cloned()
        });
        let mut substitution = match value {
            Some(value) => {
                Substitution::from_value(value.to_variable_value(), value.attr_tainted)
            },
            None => context
                .substitute_declaration_value(self.0.fallback.as_ref().ok_or(())?, source)?,
        };
        substitution.attr_tainted |= name.attr_tainted;
        Ok(substitution)
    }

    /// Calls `f` for each arbitrary declaration value nested in the function.
    pub fn for_each_unparsed_value<F>(&self, f: F)
    where
        F: FnMut(&ArbitraryDeclarationValue),
    {
        self.0.for_each_unparsed_value(f)
    }
}

fn is_unfinished(value: &ComputedRegisteredValue) -> bool {
    value
        .as_universal()
        .is_some_and(|value| value.has_references())
}
