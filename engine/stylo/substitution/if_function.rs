/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the `if()` arbitrary substitution function.
//! https://drafts.csswg.org/css-values-5/#if-notation

use super::dashed::{MAX_DEPTH, Running};
use super::{
    ArbitraryDeclarationValue, EndAt, ReferenceFlags, References, Substitution,
    SubstitutionArgument, SubstitutionFunction, SubstitutionParserContext, SubstitutionReplacementContext, parse_declaration_value_block,
};
use crate::custom_properties::{Name, VariableValue};
use crate::derives::*;
use crate::parser::{Parse, ParserContext};
use crate::queries::FeatureType;
use crate::queries::condition::{Operator, QueryCondition, StyleQuery, StyleQueryTarget};
use crate::stylesheets::CustomMediaEvaluator;
use crate::stylesheets::supports_rule::parse_condition_or_declaration;
use crate::values::computed;
use cssparser::{Delimiter, Parser, Token, match_ignore_ascii_case};
use selectors::kleene_value::KleeneValue;
use std::borrow::Cow;
use std::num;
use style_traits::{ParseError, StyleParseErrorKind};

/// <https://drafts.csswg.org/css-values-5/#typedef-if-condition>
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
enum IfCondition {
    /// `else`
    Else,
    Not(Box<IfCondition>),
    Operation(Box<[IfCondition]>, Operator),
    Style(StyleQuery),
    Media(Box<QueryCondition>),
    /// `supports()`, which never changes.
    Supports(bool),
    /// Something that only later versions of CSS know.
    Unknown,
}

impl Parse for IfCondition {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if input.try_parse(|i| i.expect_ident_matching("else")).is_ok() {
            return Ok(Self::Else);
        }
        Self::parse_expression(context, input)
    }
}

impl IfCondition {
    fn parse_expression(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if input.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
            return Ok(Self::Not(Box::new(Self::parse_test(context, input)?)));
        }
        let first = Self::parse_test(context, input)?;
        let Ok(operator) = input.try_parse(Operator::parse) else {
            return Ok(first);
        };
        let mut conditions = vec![first, Self::parse_test(context, input)?];
        let keyword = match operator {
            Operator::And => "and",
            Operator::Or => "or",
        };
        while input
            .try_parse(|i| i.expect_ident_matching(keyword))
            .is_ok()
        {
            conditions.push(Self::parse_test(context, input)?);
        }
        Ok(Self::Operation(conditions.into_boxed_slice(), operator))
    }

    fn parse_test(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        let start = input.state();
        let known = match *input.next()? {
            Token::ParenthesisBlock => input
                .parse_nested_block(|i| Self::parse_expression(context, i))
                .ok(),
            Token::Function(ref name) => {
                match_ignore_ascii_case! { name,
                    "style" => input.parse_nested_block(|i| {
                        StyleQuery::parse(context, i, FeatureType::Container).map(Self::Style)
                    }).ok(),
                    "media" => input.parse_nested_block(|i| {
                        QueryCondition::parse_in_parenthesis_block(context, i, FeatureType::Media)
                            .map(|condition| Self::Media(Box::new(condition)))
                    }).ok(),
                    "supports" => input.parse_nested_block(|i| {
                        let condition = parse_condition_or_declaration(i)?;
                        let mut context = ParserContext::new(
                            context.stylesheet_origin,
                            context.url_data,
                            Some(crate::stylesheets::CssRuleType::Style),
                            style_traits::ParsingMode::DEFAULT,
                            context.quirks_mode,
                            Cow::Borrowed(&*context.namespaces),
                            None,
                            None,
                            Default::default(),
                        );
                        Ok(Self::Supports(condition.eval(&mut context)))
                    }).ok(),
                    _ => None,
                }
            },
            _ => return Err(ParseError::unexpected_token()),
        };
        if let Some(known) = known {
            return Ok(known);
        }
        input.reset(&start);
        input.next()?;
        input.parse_nested_block(|i| i.expect_no_error_token().map_err(Into::into))?;
        Ok(Self::Unknown)
    }

    fn has_unknown(&self) -> bool {
        match self {
            Self::Else | Self::Supports(..) => false,
            Self::Unknown => true,
            Self::Not(c) => c.has_unknown(),
            Self::Operation(c, _) => c.iter().any(Self::has_unknown),
            Self::Style(c) => {
                let mut has_feature = false;
                c.for_each_feature(&mut |_| has_feature = true);
                !has_feature
            },
            Self::Media(c) => {
                let mut result = false;
                c.visit(&mut |c| result |= matches!(c, QueryCondition::GeneralEnclosed(..)));
                result
            },
        }
    }

    fn for_each_style_query<'q>(&'q self, f: &mut dyn FnMut(&'q StyleQuery)) {
        match self {
            Self::Not(c) => c.for_each_style_query(f),
            Self::Operation(c, _) => c.iter().for_each(|c| c.for_each_style_query(f)),
            Self::Style(c) => f(c),
            Self::Else | Self::Supports(..) | Self::Unknown | Self::Media(..) => {},
        }
    }

    /// Whether the answer says something about an attribute: the condition uses `attr()`, or a
    /// custom property with a value from it.
    fn is_attr_tainted(&self, context: &SubstitutionReplacementContext) -> bool {
        let mut names = Vec::new();
        let mut nested_names = Vec::new();
        let mut tainted = false;
        self.for_each_style_query(&mut |query| {
            query.for_each_feature(&mut |feature| {
                feature.for_each_dependency(&mut |name| names.push(name), &mut |value| {
                    tainted |= value.is_attr_tainted();
                    collect_names(&value.references, &mut nested_names);
                })
            })
        });
        tainted
            || names.iter().chain(&nested_names).any(|name| {
                let registration = context.stylist.get_custom_property_registration(name);
                context
                    .substitution_functions
                    .get_var(registration, name)
                    .is_some_and(|value| value.attr_tainted)
            })
    }

    fn evaluate(&self, context: &mut SubstitutionReplacementContext) -> KleeneValue {
        match self {
            Self::Else => KleeneValue::True,
            Self::Supports(value) => KleeneValue::from(*value),
            Self::Unknown => KleeneValue::Unknown,
            Self::Not(c) => !c.evaluate(context),
            Self::Operation(c, Operator::And) => {
                KleeneValue::any_false(c.iter(), |c| c.evaluate(context))
            },
            Self::Operation(c, Operator::Or) => {
                KleeneValue::any(c.iter(), |c| c.evaluate(context))
            },
            Self::Style(c) => c.matches(
                context.computed_context,
                StyleQueryTarget::Element(context.substitution_functions),
                context.attribute_tracker,
            ),
            // All styles are worked out again when the device changes.
            Self::Media(c) => computed::Context::for_media_query_evaluation(
                context.stylist.device(),
                context.computed_context.quirks_mode,
                |media_context| {
                    c.matches(
                        media_context,
                        &mut CustomMediaEvaluator::none(),
                        context.attribute_tracker,
                    )
                },
            ),
        }
    }
}

/// Adds the names of all custom properties that are referred to, also in nested functions.
fn collect_names(references: &References, names: &mut Vec<Name>) {
    for reference in &references.refs {
        if let SubstitutionFunction::Var(ref function) = reference.function
            && let SubstitutionArgument::Parsed(ref name) = function.name
        {
            names.push(name.0.clone());
        }
        reference
            .function
            .for_each_unparsed_value(|value| collect_names(&value.references, names));
    }
}

/// The condition of one branch.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
enum BranchCondition {
    Parsed(IfCondition),
    /// It only makes sense after functions in it are replaced.
    Unparsed(ArbitraryDeclarationValue),
    Invalid,
}

/// `<if-condition> : <declaration-value>?`
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct IfBranch {
    condition: BranchCondition,
    /// The value, if the condition is true.
    pub value: Option<ArbitraryDeclarationValue>,
}

impl IfBranch {
    fn parse(
        input: &mut Parser,
        context: &mut SubstitutionParserContext,
    ) -> Result<Self, ParseError> {
        input.skip_whitespace();
        let position = |input: &Parser, context: &SubstitutionParserContext| {
            num::NonZeroUsize::new(input.position().byte_index() - context.input_start.byte_index())
                .unwrap()
        };
        let start_position = input.position();
        let start = position(input, context);
        let mut references = References::default();
        let (first_token_type, last_token_type) =
            parse_declaration_value_block(input, context, &mut references, EndAt::Colon)?;
        let end = position(input, context);
        let css = input.slice_from(start_position);
        if css.trim().is_empty() {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        let parsed = Parser::new(css)
            .parse_entirely(|input| IfCondition::parse(context.parser_context, input))
            .ok();
        let condition = match parsed {
            Some(condition) if !references.has_references() || !condition.has_unknown() => {
                BranchCondition::Parsed(condition)
            },
            _ if references.has_references() => {
                BranchCondition::Unparsed(ArbitraryDeclarationValue {
                    start,
                    end,
                    first_token_type,
                    last_token_type,
                    references,
                })
            },
            _ => BranchCondition::Invalid,
        };
        input.expect_colon()?;
        input.skip_whitespace();
        let (value, _) = ArbitraryDeclarationValue::parse_free_form(
            input,
            context,
            Delimiter::None,
            /* is_non_strict */ true,
        )?;
        Ok(Self {
            condition,
            value: Some(value).filter(|value| !value.is_empty()),
        })
    }

    /// The condition, if functions in it have to be replaced before it can be parsed.
    pub fn unparsed_condition(&self) -> Option<&ArbitraryDeclarationValue> {
        match self.condition {
            BranchCondition::Unparsed(ref value) => Some(value),
            _ => None,
        }
    }

    /// Calls `name` for each custom property the condition asks for, and `value` for each value
    /// in it that can have references.
    pub fn for_each_dependency<'q>(
        &'q self,
        name: &mut dyn FnMut(Name),
        value: &mut dyn FnMut(&'q VariableValue),
    ) {
        if let BranchCondition::Parsed(ref condition) = self.condition {
            condition.for_each_style_query(&mut |query| {
                query.for_each_feature(&mut |feature| feature.for_each_dependency(name, value))
            });
        }
    }

    fn condition_flags(&self) -> ReferenceFlags {
        let mut flags = ReferenceFlags::empty();
        self.for_each_dependency(&mut |_| {}, &mut |value| flags |= value.references.flags);
        flags
    }

    /// Whether the condition is true, and whether the answer depends on an attribute.
    pub fn is_true<'a>(
        &'a self,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> (bool, bool) {
        match self.condition {
            BranchCondition::Invalid => (false, false),
            BranchCondition::Parsed(ref condition) => (
                condition.evaluate(context) == KleeneValue::True,
                condition.is_attr_tainted(context),
            ),
            BranchCondition::Unparsed(ref value) => {
                let Ok(substitution) = context.substitute_declaration_value(value, source) else {
                    return (false, false);
                };
                let condition = {
                    let parser_context = context.parser_context(&source.url_data);
                    Parser::new(&substitution.css)
                        .parse_entirely(|input| IfCondition::parse(&parser_context, input))
                };
                let Ok(condition) = condition else {
                    return (false, substitution.attr_tainted);
                };
                (
                    condition.evaluate(context) == KleeneValue::True,
                    substitution.attr_tainted || condition.is_attr_tainted(context),
                )
            },
        }
    }
}

/// Data specific to an `if()` function.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct IfFunction {
    /// The branches, of which the first true one is used.
    pub branches: Vec<IfBranch>,
}

impl IfFunction {
    /// Parses `if( [ <if-branch> ; ]* <if-branch> ;? )`.
    pub fn parse(
        input: &mut Parser,
        context: &mut SubstitutionParserContext,
    ) -> Result<Self, ParseError> {
        let mut branches = vec![IfBranch::parse(input, context)?];
        while input.try_parse(|input| input.expect_semicolon()).is_ok() {
            if input.is_exhausted() {
                break;
            }
            branches.push(IfBranch::parse(input, context)?);
        }
        Ok(Self { branches })
    }

    /// What the conditions refer to.
    pub fn condition_flags(&self) -> ReferenceFlags {
        let mut flags = ReferenceFlags::empty();
        for branch in &self.branches {
            flags |= branch.condition_flags();
        }
        flags
    }

    /// Replaces the function with the value of the first true branch.
    pub fn replace<'a>(
        &'a self,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Result<Substitution<'a>, ()> {
        // A condition can ask for a value that has this function in it.
        let _running = Running::enter(MAX_DEPTH).ok_or(())?;
        let mut attr_tainted = false;
        for branch in &self.branches {
            let (is_true, tainted) = branch.is_true(source, context);
            attr_tainted |= tainted;
            if !is_true {
                continue;
            }
            let mut substitution = match branch.value {
                Some(ref value) => context.substitute_declaration_value(value, source)?,
                None => Substitution::default(),
            };
            substitution.attr_tainted |= attr_tainted;
            return Ok(substitution);
        }
        Err(())
    }

    /// Calls `f` for each arbitrary declaration value nested in the function.
    pub fn for_each_unparsed_value<F>(&self, mut f: F)
    where
        F: FnMut(&ArbitraryDeclarationValue),
    {
        for branch in &self.branches {
            if let Some(value) = branch.unparsed_condition() {
                f(value);
            }
            if let Some(ref value) = branch.value {
                f(value);
            }
        }
    }
}
