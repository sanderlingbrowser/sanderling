/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the `@function` rule.
//!
//! <https://drafts.csswg.org/css-mixins-1/#function-rule>

use crate::Atom;
use crate::custom_properties::{Name, VariableValue};
use crate::parser::{Parse, ParserContext};
use crate::properties::{CSSWideKeyword, CustomDeclarationValue, PropertyDeclaration, PropertyDeclarationBlock};
use crate::properties_and_values::rule::{Descriptors as PropertyDescriptors, Inherits, SyntaxDescriptor};
use crate::properties_and_values::value::{
    AllowComputationallyDependent, SpecifiedValue as SpecifiedRegisteredValue,
};
use crate::shared_lock::{
    DeepCloneWithLock, Locked, SharedRwLock, SharedRwLockReadGuard, ToCssWithGuard,
};
use crate::stylesheets::{CssRule, CssRules, MediaRule};
use crate::values::serialize_atom_name;
use cssparser::{Parser, SourceLocation, Token};
use servo_arc::Arc;
use std::fmt::{self, Write};
use std::sync::LazyLock;
use style_traits::{CssStringWriter, CssWriter, ParseError, StyleParseErrorKind, ToCss};

/// The name that the descriptor `result` has among the custom properties of a function. Style sheets
/// cannot write this one.
pub fn result_name() -> &'static Name {
    static NAME: LazyLock<Name> = LazyLock::new(|| Atom::from("\0result"));
    &NAME
}

/// Writes the name of a custom property, or of the descriptor `result`.
pub fn serialize_name<W: Write>(name: &Name, dest: &mut W) -> fmt::Result {
    if name == result_name() {
        return dest.write_str("result");
    }
    dest.write_str("--")?;
    serialize_atom_name(name, dest)
}

fn unspecified() -> ParseError {
    ParseError::custom(StyleParseErrorKind::UnspecifiedError)
}

fn descriptors(syntax: SyntaxDescriptor) -> PropertyDescriptors {
    PropertyDescriptors {
        syntax: Some(syntax),
        inherits: Some(Inherits::True),
        initial_value: None,
    }
}

/// `--name <css-type>? [: <default-value>]?`
#[derive(Clone, Debug)]
pub struct FunctionParameter {
    /// The name without dashes.
    pub name: Name,
    /// What the value has to look like.
    pub descriptors: PropertyDescriptors,
    /// The value, if the caller gives none.
    pub default: Option<Arc<VariableValue>>,
}

/// `@function --name(<parameters>) returns <css-type>`
#[derive(Clone, Debug)]
pub struct FunctionPrelude {
    /// The name without dashes.
    pub name: Name,
    /// The parameters in their order.
    pub parameters: Vec<FunctionParameter>,
    /// What the result has to look like.
    pub returns: PropertyDescriptors,
}

/// Parses a `<css-type>`.
fn parse_type(input: &mut Parser) -> Result<SyntaxDescriptor, ParseError> {
    if input
        .try_parse(|input| input.expect_function_matching("type"))
        .is_ok()
    {
        return input.parse_nested_block(|input| {
            input.skip_whitespace();
            let start = input.position();
            let syntax = SyntaxDescriptor::from_css_parser(input)?;
            let css = input.slice_from(start).trim();
            input.expect_exhausted()?;
            // Keeps what was written, for scripts.
            if css.starts_with(['"', '\'', '*']) {
                return Ok(syntax);
            }
            SyntaxDescriptor::from_str(css, /* save_specified = */ true)
                .map_err(|_| unspecified())
        });
    }
    input.skip_whitespace();
    let start = input.position();
    match *input.next()? {
        Token::Delim('<') => {
            input.expect_ident()?;
            match *input.next_including_whitespace()? {
                Token::Delim('>') => {},
                _ => return Err(unspecified()),
            }
            _ = input.try_parse(|input| match input.next_including_whitespace() {
                Ok(Token::Delim('+' | '#')) => Ok(()),
                _ => Err(()),
            });
        },
        Token::Ident(..) => {},
        _ => return Err(unspecified()),
    }
    SyntaxDescriptor::from_str(input.slice_from(start), /* save_specified = */ true)
        .map_err(|_| unspecified())
}

impl FunctionParameter {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        let name = Atom::from(
            crate::custom_properties::parse_name(input.expect_ident()?.as_ref())
                .map_err(|_| unspecified())?,
        );
        let syntax = input
            .try_parse(parse_type)
            .unwrap_or_else(|_| SyntaxDescriptor::universal());
        let default = if input.try_parse(|input| input.expect_colon()).is_ok() {
            input.skip_whitespace();
            let value = if input
                .try_parse(|input| input.expect_curly_bracket_block())
                .is_ok()
            {
                input.parse_nested_block(|input| VariableValue::parse(context, input))?
            } else {
                VariableValue::parse(context, input)?
            };
            if !syntax.is_universal() && !value.has_references() {
                SpecifiedRegisteredValue::parse(
                    &mut Parser::new(&value.css),
                    &syntax,
                    &value.url_data,
                    AllowComputationallyDependent::Yes,
                    Default::default(),
                    None,
                )?;
            }
            Some(Arc::new(value))
        } else {
            None
        };
        input.expect_exhausted()?;
        Ok(Self {
            name,
            descriptors: descriptors(syntax),
            default,
        })
    }
}

impl Parse for FunctionPrelude {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        let name = match *input.next()? {
            Token::Function(ref name) => Atom::from(
                crate::custom_properties::parse_name(name.as_ref()).map_err(|_| unspecified())?,
            ),
            _ => return Err(unspecified()),
        };
        let parameters = input.parse_nested_block(|input| {
            if input.is_exhausted() {
                return Ok(Vec::new());
            }
            input.parse_comma_separated(|input| FunctionParameter::parse(context, input))
        })?;
        for (at, parameter) in parameters.iter().enumerate() {
            if parameters[..at]
                .iter()
                .any(|other| other.name == parameter.name)
            {
                return Err(unspecified());
            }
        }
        let returns = if input
            .try_parse(|input| input.expect_ident_matching("returns"))
            .is_ok()
        {
            parse_type(input)?
        } else {
            SyntaxDescriptor::universal()
        };
        input.expect_exhausted()?;
        Ok(Self {
            name,
            parameters,
            returns: descriptors(returns),
        })
    }
}

impl ToCss for FunctionPrelude {
    fn to_css<W: Write>(&self, dest: &mut CssWriter<W>) -> fmt::Result {
        fn write_type<W: Write>(
            descriptors: &PropertyDescriptors,
            before: &str,
            dest: &mut CssWriter<W>,
        ) -> fmt::Result {
            let Some(syntax) = descriptors
                .syntax
                .as_ref()
                .filter(|syntax| !syntax.is_universal())
            else {
                return Ok(());
            };
            dest.write_str(before)?;
            let text = syntax.specified_string().unwrap_or("*");
            if text.contains('|') {
                dest.write_str("type(")?;
                dest.write_str(text)?;
                return dest.write_char(')');
            }
            dest.write_str(text)
        }

        serialize_name(&self.name, dest)?;
        dest.write_char('(')?;
        for (at, parameter) in self.parameters.iter().enumerate() {
            if at != 0 {
                dest.write_str(", ")?;
            }
            serialize_name(&parameter.name, dest)?;
            write_type(&parameter.descriptors, " ", dest)?;
            if let Some(ref default) = parameter.default {
                dest.write_str(": ")?;
                default.to_css(dest)?;
            }
        }
        dest.write_char(')')?;
        write_type(&self.returns, " returns ", dest)
    }
}

/// A `@function` rule.
#[derive(Debug)]
pub struct FunctionRule {
    /// What stands before the block.
    pub prelude: FunctionPrelude,
    /// Declarations and conditional rules.
    pub rules: Arc<Locked<CssRules>>,
    /// Where the rule is.
    pub source_location: SourceLocation,
}

impl ToCssWithGuard for FunctionRule {
    fn to_css(&self, guard: &SharedRwLockReadGuard, dest: &mut CssStringWriter) -> fmt::Result {
        dest.write_str("@function ")?;
        self.prelude.to_css(&mut CssWriter::new(dest))?;
        let rules = self.rules.read_with(guard);
        if !rules
            .0
            .iter()
            .all(|rule| matches!(rule, CssRule::NestedDeclarations(..)))
        {
            return rules.to_css_block(guard, dest);
        }
        dest.write_str(" { ")?;
        for rule in &rules.0 {
            rule.to_css(guard, dest)?;
            dest.write_char(' ')?;
        }
        dest.write_char('}')
    }
}

impl DeepCloneWithLock for FunctionRule {
    fn deep_clone_with_lock(&self, lock: &SharedRwLock, guard: &SharedRwLockReadGuard) -> Self {
        Self {
            prelude: self.prelude.clone(),
            rules: Arc::new(
                lock.wrap(
                    self.rules
                        .read_with(guard)
                        .deep_clone_with_lock(lock, guard),
                ),
            ),
            source_location: self.source_location,
        }
    }
}

impl to_shmem::ToShmem for FunctionRule {
    fn to_shmem(&self, _: &mut to_shmem::SharedMemoryBuilder) -> to_shmem::Result<Self> {
        Err("ToShmem failed for FunctionRule: cannot handle @function rules".into())
    }
}

/// The value of a declaration in a function.
#[derive(Clone, Debug)]
pub enum FunctionValue {
    /// A list of tokens.
    Value(Arc<VariableValue>),
    /// A keyword like `inherit`.
    Keyword(CSSWideKeyword),
}

/// A declaration in a function.
#[derive(Clone, Debug)]
pub struct FunctionDeclaration {
    /// The custom property, or [`result_name`].
    pub name: Name,
    /// Its value.
    pub value: FunctionValue,
}

/// A function as it is used for working out values, without locks.
#[derive(Clone, Debug)]
pub struct UsableFunction {
    /// What stands before the block.
    pub prelude: FunctionPrelude,
    /// The declarations that count on this device. Each name is there only once.
    pub declarations: Vec<FunctionDeclaration>,
}

impl UsableFunction {
    /// Collects what is in `rule`. `is_effective` says if a media query is true.
    pub fn new(
        rule: &FunctionRule,
        guard: &SharedRwLockReadGuard,
        is_effective: &mut dyn FnMut(&MediaRule) -> bool,
    ) -> Self {
        let mut declarations = Vec::new();
        visit(
            &rule.rules.read_with(guard).0,
            guard,
            is_effective,
            &mut |block| collect(block, &mut declarations),
        );
        Self {
            prelude: rule.prelude.clone(),
            declarations,
        }
    }
}

impl FunctionRule {
    /// Calls `f` for the `@media` rules. Those inside of another one only if `f` returns true.
    pub fn visit_media_rules(
        &self,
        guard: &SharedRwLockReadGuard,
        f: &mut dyn FnMut(&MediaRule) -> bool,
    ) {
        visit(&self.rules.read_with(guard).0, guard, f, &mut |_| {});
    }
}

fn visit(
    rules: &[CssRule],
    guard: &SharedRwLockReadGuard,
    is_effective: &mut dyn FnMut(&MediaRule) -> bool,
    f: &mut dyn FnMut(&PropertyDeclarationBlock),
) {
    for rule in rules {
        match rule {
            CssRule::NestedDeclarations(rule) => {
                f(rule.read_with(guard).block.read_with(guard));
            },
            CssRule::Media(rule) => {
                if is_effective(rule) {
                    visit(&rule.rules.read_with(guard).0, guard, is_effective, f);
                }
            },
            CssRule::Supports(rule) if rule.enabled => {
                visit(&rule.rules.read_with(guard).0, guard, is_effective, f);
            },
            // Container queries in functions are not supported yet, so they are never true.
            _ => {},
        }
    }
}

fn collect(block: &PropertyDeclarationBlock, declarations: &mut Vec<FunctionDeclaration>) {
    for declaration in block.declarations() {
        let PropertyDeclaration::Custom(declaration) = declaration else {
            continue;
        };
        let value = match declaration.value {
            CustomDeclarationValue::Unparsed(ref value) => FunctionValue::Value(value.clone()),
            CustomDeclarationValue::CSSWideKeyword(keyword) => FunctionValue::Keyword(keyword),
            CustomDeclarationValue::Parsed(..) => continue,
        };
        declarations.retain(|other| other.name != declaration.name);
        declarations.push(FunctionDeclaration {
            name: declaration.name.clone(),
            value,
        });
    }
}
