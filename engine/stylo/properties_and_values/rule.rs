/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The [`@property`] at-rule.
//!
//! https://drafts.css-houdini.org/css-properties-values-api-1/#at-property-rule

use super::{
    registry::PropertyRegistration,
    value::{
        AllowComputationallyDependent, ComputedValue as ComputedRegisteredValue,
        SpecifiedValue as SpecifiedRegisteredValue,
    },
};
use crate::custom_properties::{Name as CustomPropertyName, SpecifiedValue};
use crate::derives::*;
use crate::error_reporting::ContextualParseError;
use crate::parser::{Parse, ParserContext};
use crate::properties::PropertyIdRef;
use crate::shared_lock::{SharedRwLockReadGuard, ToCssWithGuard};
use crate::values::{computed, serialize_atom_name};
use cssparser::{BasicParseErrorKind, ParseErrorKind, Parser, RuleBodyParser, SourceLocation};
use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use servo_arc::Arc;
use std::fmt::{self, Write};
use style_traits::{
    CssStringWriter, CssWriter, ParseError, PropertyInheritsParseError,
    StyleParseErrorKind, ToCss,
};
use to_shmem::{SharedMemoryBuilder, ToShmem};

pub use super::syntax::Descriptor as SyntaxDescriptor;
pub use crate::properties::property::{DescriptorId, DescriptorParser, Descriptors};

/// Parse the block inside a `@property` rule.
///
/// Valid `@property` rules result in a registered custom property, as if `registerProperty()` had
/// been called with equivalent parameters.
pub fn parse_property_block(
    context: &ParserContext,
    input: &mut Parser,
    name: PropertyRuleName,
    source_location: SourceLocation,
) -> Result<PropertyRegistration, ParseError> {
    let mut descriptors = Descriptors::default();
    let mut parser = DescriptorParser {
        context,
        descriptors: &mut descriptors,
    };
    let iter = RuleBodyParser::new(input, &mut parser);
    for declaration in iter {
        if !context.error_reporting_enabled() {
            continue;
        }
        if let Err((error, slice, location)) = declaration {
            let error = match error.kind {
                // If the provided string is not a valid syntax string (if it
                // returns failure when consume a syntax definition is called on
                // it), the descriptor is invalid and must be ignored.
                ParseErrorKind::Custom(StyleParseErrorKind::PropertySyntaxField(_)) => {
                    ContextualParseError::UnsupportedValue(slice, error)
                },

                // If the provided string is not a valid inherits string,
                // the descriptor is invalid and must be ignored.
                ParseErrorKind::Custom(StyleParseErrorKind::PropertyInheritsField(_)) => {
                    ContextualParseError::UnsupportedValue(slice, error)
                },

                // Unknown descriptors are invalid and ignored, but do not
                // invalidate the @property rule.
                _ => ContextualParseError::UnsupportedPropertyDescriptor(slice, error),
            };
            context.log_css_error(location, error);
        }
    }

    // Sanderling: as in the newest specification, `syntax` is `*` and `inherits` is `true` if they
    // are missing or not valid.
    // https://drafts.css-houdini.org/css-properties-values-api-1/#the-syntax-descriptor
    let syntax = descriptors
        .syntax
        .get_or_insert_with(|| SyntaxDescriptor::universal().with_string())
        .clone();
    descriptors.inherits.get_or_insert(Inherits::True);

    // Without an initial value, the property has the guaranteed-invalid value.
    if descriptors.initial_value.is_some()
        && PropertyRegistration::validate_initial_value(
            PropertyIdRef::from(&name.0),
            &syntax,
            descriptors.initial_value.as_deref(),
        )
        .is_err()
    {
        return Err(ParseError::from_basic_kind(
            BasicParseErrorKind::AtRuleBodyInvalid,
        ));
    }

    Ok(PropertyRegistration {
        name,
        descriptors,
        url_data: context.url_data.clone(),
        source_location,
    })
}

/// Sanderling: parses what is after the name in `@property --name <length>: 10px;`.
/// https://drafts.css-houdini.org/css-properties-values-api-1/#shorthand
pub fn parse_property_statement(
    context: &ParserContext,
    input: &mut Parser,
    name: PropertyRuleName,
) -> Result<PropertyRegistration, ParseError> {
    let location = input.current_source_location();
    let invalid = || ParseError::from_basic_kind(BasicParseErrorKind::AtRuleBodyInvalid);
    let syntax = if input.try_parse(|i| i.expect_function_matching("type")).is_ok() {
        input.parse_nested_block(|i| {
            if i.try_parse(|i| i.expect_string().map(|_| ())).is_ok() {
                return Err(invalid());
            }
            let syntax = SyntaxDescriptor::from_css_parser(i)?;
            i.expect_exhausted()?;
            Ok(syntax)
        })?
    } else if input.try_parse(|i| i.expect_delim('<')).is_ok() {
        // One type alone needs no `type()`.
        let data_type = input.expect_ident_cloned()?;
        input.expect_delim('>')?;
        let mut text = format!("<{}>", &*data_type);
        for multiplier in ['+', '#'] {
            if input.try_parse(|i| i.expect_delim(multiplier)).is_ok() {
                text.push(multiplier);
                break;
            }
        }
        SyntaxDescriptor::from_str(&text, /* save_specified = */ false)
            .map_err(|error| ParseError::custom(StyleParseErrorKind::PropertySyntaxField(error)))?
    } else {
        SyntaxDescriptor::universal()
    };
    let initial_value = if input.try_parse(|i| i.expect_colon()).is_ok() {
        input.skip_whitespace();
        Some(Arc::new(SpecifiedValue::parse(context, input)?))
    } else {
        None
    };
    input.expect_exhausted()?;
    if initial_value.is_some()
        && PropertyRegistration::validate_initial_value(
            PropertyIdRef::from(&name.0),
            &syntax,
            initial_value.as_deref(),
        )
        .is_err()
    {
        return Err(invalid());
    }
    Ok(PropertyRegistration::of_statement(
        name,
        syntax,
        initial_value,
        context,
        location,
    ))
}

/// Errors that can happen when registering a property.
#[allow(missing_docs)]
pub enum PropertyRegistrationError {
    NoInitialValue,
    InvalidInitialValue,
    InitialValueNotComputationallyIndependent,
}

impl PropertyRegistration {
    /// Sanderling: what a rule without a block registers.
    pub fn of_statement(
        name: PropertyRuleName,
        syntax: SyntaxDescriptor,
        initial_value: Option<InitialValue>,
        context: &ParserContext,
        source_location: SourceLocation,
    ) -> Self {
        Self {
            name,
            descriptors: Descriptors {
                syntax: Some(syntax.with_string()),
                inherits: Some(Inherits::True),
                initial_value,
            },
            url_data: context.url_data.clone(),
            source_location,
        }
    }

    /// Measure heap usage.
    pub fn size_of(&self, _: &SharedRwLockReadGuard, ops: &mut MallocSizeOfOps) -> usize {
        MallocSizeOf::size_of(self, ops)
    }

    /// Computes the value of the computationally independent initial value.
    pub fn compute_initial_value(
        &self,
        computed_context: &computed::Context,
    ) -> Result<ComputedRegisteredValue, ()> {
        let Some(ref initial) = self.descriptors.initial_value else {
            return Err(());
        };

        if self.descriptors.is_universal() {
            return Ok(ComputedRegisteredValue::universal(Arc::clone(initial)));
        }

        let mut input = Parser::new(initial.css_text());
        input.skip_whitespace();

        match SpecifiedRegisteredValue::compute(
            &mut input,
            &self.descriptors,
            &self.url_data,
            computed_context,
            AllowComputationallyDependent::No,
            /* attr_taint */ Default::default(),
            Some(PropertyIdRef::Custom(&self.name.0)),
        ) {
            Ok(computed) => Ok(computed),
            Err(_) => Err(()),
        }
    }

    /// Performs syntax validation as per the initial value descriptor.
    /// https://drafts.css-houdini.org/css-properties-values-api-1/#initial-value-descriptor
    pub fn validate_initial_value(
        property_id: PropertyIdRef,
        syntax: &SyntaxDescriptor,
        initial_value: Option<&SpecifiedValue>,
    ) -> Result<(), PropertyRegistrationError> {
        use crate::properties::CSSWideKeyword;
        // If the value of the syntax descriptor is the universal syntax definition, then the
        // initial-value descriptor is optional. If omitted, the initial value of the property is
        // the guaranteed-invalid value.
        if syntax.is_universal() && initial_value.is_none() {
            return Ok(());
        }

        // Otherwise, if the value of the syntax descriptor is not the universal syntax definition,
        // the following conditions must be met for the @property rule to be valid:

        // The initial-value descriptor must be present.
        let Some(initial) = initial_value else {
            return Err(PropertyRegistrationError::NoInitialValue);
        };

        // A value that references the environment or other variables is not computationally
        // independent.
        if initial.has_references() {
            return Err(PropertyRegistrationError::InitialValueNotComputationallyIndependent);
        }

        let mut input = Parser::new(initial.css_text());
        input.skip_whitespace();

        // The initial-value cannot include CSS-wide keywords.
        if input.try_parse(CSSWideKeyword::parse).is_ok() {
            return Err(PropertyRegistrationError::InitialValueNotComputationallyIndependent);
        }

        match SpecifiedRegisteredValue::parse(
            &mut input,
            syntax,
            &initial.url_data,
            AllowComputationallyDependent::No,
            /* attr_taint */ Default::default(),
            Some(property_id),
        ) {
            Ok(_) => {},
            Err(_) => return Err(PropertyRegistrationError::InvalidInitialValue),
        }

        Ok(())
    }
}

impl ToCssWithGuard for PropertyRegistration {
    /// <https://drafts.css-houdini.org/css-properties-values-api-1/#serialize-a-csspropertyrule>
    fn to_css(&self, _guard: &SharedRwLockReadGuard, dest: &mut CssStringWriter) -> fmt::Result {
        dest.write_str("@property ")?;
        self.name.to_css(&mut CssWriter::new(dest))?;
        dest.write_str(" { ")?;
        self.descriptors.to_css(&mut CssWriter::new(dest))?;
        dest.write_char('}')
    }
}

impl ToShmem for PropertyRegistration {
    fn to_shmem(&self, _builder: &mut SharedMemoryBuilder) -> to_shmem::Result<Self> {
        Err(String::from(
            "ToShmem failed for PropertyRule: cannot handle @property rules",
        ))
    }
}

/// A custom property name wrapper that includes the `--` prefix in its serialization
#[derive(Clone, Debug, PartialEq, MallocSizeOf)]
pub struct PropertyRuleName(pub CustomPropertyName);

impl ToCss for PropertyRuleName {
    fn to_css<W: Write>(&self, dest: &mut CssWriter<W>) -> fmt::Result {
        dest.write_str("--")?;
        serialize_atom_name(&self.0, dest)
    }
}

/// <https://drafts.css-houdini.org/css-properties-values-api-1/#inherits-descriptor>
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToCss, ToShmem)]
pub enum Inherits {
    /// `true` value for the `inherits` descriptor
    True,
    /// `false` value for the `inherits` descriptor
    False,
}

impl Parse for Inherits {
    fn parse(_context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        // FIXME(bug 1927012): Remove `return` from try_match_ident_ignore_ascii_case so the closure
        // can be removed.
        let result: Result<Inherits, ParseError> = (|| {
            try_match_ident_ignore_ascii_case! { input,
                "true" => Ok(Inherits::True),
                "false" => Ok(Inherits::False),
            }
        })();
        if result.is_err() {
            Err(ParseError::custom(
                StyleParseErrorKind::PropertyInheritsField(
                    PropertyInheritsParseError::InvalidInherits,
                ),
            ))
        } else {
            result
        }
    }
}

/// Specifies the initial value of the custom property registration represented by the @property
/// rule, controlling the property’s initial value.
///
/// The SpecifiedValue is wrapped in an Arc to avoid copying when using it.
pub type InitialValue = Arc<SpecifiedValue>;

impl Parse for InitialValue {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        input.skip_whitespace();
        Ok(Arc::new(SpecifiedValue::parse(context, input)?))
    }
}

impl Descriptors {
    /// Returns descriptors for an unregistered property.
    #[inline]
    pub fn unregistered() -> &'static Self {
        static UNREGISTERED: Descriptors = Descriptors {
            inherits: Some(Inherits::True),
            syntax: Some(SyntaxDescriptor::universal()),
            initial_value: None,
        };
        &UNREGISTERED
    }

    /// Whether this property inherits.
    pub fn inherits(&self) -> bool {
        self.inherits != Some(Inherits::False)
    }

    /// Whether this property uses universal syntax.
    pub fn is_universal(&self) -> bool {
        self.syntax.as_ref().is_none_or(|s| s.is_universal())
    }
}
