/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: calls of functions that style sheets define with `@function`.
//! <https://drafts.csswg.org/css-mixins-1/#using-custom-functions>

use super::{
    ArbitraryDeclarationValue, ReferenceFlags, References, Substitution, SubstitutionArgument,
    SubstitutionFunction, SubstitutionParserContext, SubstitutionReplacementContext,
};
use crate::custom_properties::{ComputedSubstitutionFunctions, Name, VariableValue};
use crate::derives::*;
use crate::properties::CSSWideKeyword;
use crate::properties_and_values::rule::Descriptors as PropertyDescriptors;
use crate::properties_and_values::value::ComputedValue as ComputedRegisteredValue;
use crate::stylesheets::function_rule::{FunctionValue, UsableFunction, result_name};
use crate::stylist::Stylist;
use cssparser::{Delimiter, Parser, TokenSerializationType};
use std::borrow::Cow;
use std::cell::RefCell;
use style_traits::{ParseError, StyleParseErrorKind};

/// How many functions one value may call. Functions that call others several times can otherwise
/// take forever, without ever giving a long value.
const MAX_CALLS: u32 = 10_000;

/// How deep functions may call others. Each level needs stack.
pub(super) const MAX_DEPTH: usize = 32;

/// What this thread works out at the moment. Conditions work out values with a context of their own,
/// so a context cannot know which functions are running.
#[derive(Default)]
struct RunningState {
    depth: usize,
    calls: u32,
    functions: Vec<Name>,
    /// The first of `functions` that is part of a cycle, and with it all after it.
    cycle: Option<usize>,
}

thread_local!(static RUNNING: RefCell<RunningState> = RefCell::default());

/// One step into a function or a value, until it is dropped.
pub(super) struct Running;

impl Running {
    /// Returns nothing if there are `limit` steps already, or if there were too many in all.
    pub(super) fn enter(limit: usize) -> Option<Self> {
        RUNNING.with_borrow_mut(|state| {
            if state.depth == 0 {
                state.calls = 0;
            }
            if state.depth >= limit || state.calls >= MAX_CALLS {
                return None;
            }
            state.depth += 1;
            state.calls += 1;
            Some(Self)
        })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.with_borrow_mut(|state| state.depth -= 1);
    }
}

/// A function that is running, until this is dropped.
struct RunningFunction(#[allow(dead_code)] Running);

impl RunningFunction {
    fn start(name: &Name) -> Option<Self> {
        let running = Running::enter(MAX_DEPTH)?;
        let is_new = RUNNING.with_borrow_mut(|state| {
            if let Some(at) = state.functions.iter().position(|other| other == name) {
                state.cycle = Some(state.cycle.map_or(at, |cycle| cycle.min(at)));
                return false;
            }
            state.functions.push(name.clone());
            true
        });
        is_new.then(|| Self(running))
    }

    /// Whether this function has called itself, maybe through others.
    fn is_in_cycle(&self) -> bool {
        RUNNING.with_borrow(|state| state.cycle.is_some_and(|at| at < state.functions.len()))
    }
}

impl Drop for RunningFunction {
    fn drop(&mut self) {
        RUNNING.with_borrow_mut(|state| {
            state.functions.pop();
            if state.cycle.is_some_and(|at| at >= state.functions.len()) {
                state.cycle = None;
            }
        });
    }
}

/// `--name(<arguments>)`
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct DashedFunction {
    /// The name without dashes.
    pub name: Name,
    /// The arguments.
    pub arguments: Vec<ArbitraryDeclarationValue>,
}

/// What a custom property has inside of a function. Nothing if it has no valid value.
type Value = Option<ComputedRegisteredValue>;

impl DashedFunction {
    /// Parses the arguments, which are separated by commas.
    pub fn parse(
        name: Name,
        input: &mut Parser,
        context: &mut SubstitutionParserContext,
    ) -> Result<Self, ParseError> {
        let mut arguments = Vec::new();
        if !input.is_exhausted() {
            loop {
                let has_braces = {
                    let start = input.state();
                    let has_braces = input.expect_curly_bracket_block().is_ok();
                    input.reset(&start);
                    has_braces
                };
                let (argument, _) = ArbitraryDeclarationValue::parse_free_form(
                    input,
                    context,
                    Delimiter::Comma,
                    /* is_non_strict */ false,
                )?;
                if argument.is_empty() && !has_braces {
                    return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
                }
                arguments.push(argument);
                if input.try_parse(|input| input.expect_comma()).is_err() {
                    break;
                }
            }
        }
        Ok(Self { name, arguments })
    }

    /// Calls `f` for each argument.
    pub fn for_each_unparsed_value<F>(&self, f: F)
    where
        F: FnMut(&ArbitraryDeclarationValue),
    {
        self.arguments.iter().for_each(f)
    }

    /// Replaces the call with the result of the function.
    pub fn replace<'a>(
        &'a self,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Result<Substitution<'a>, ()> {
        let function = context.stylist.lookup_function(&self.name).ok_or(())?;
        if self.arguments.len() > function.prelude.parameters.len() {
            return Err(());
        }

        // The arguments are worked out where the call is.
        let mut scope = Scope {
            function,
            values: context.substitution_functions.clone(),
            parameters: Vec::with_capacity(function.prelude.parameters.len()),
        };
        let mut missing = Vec::new();
        for (at, parameter) in function.prelude.parameters.iter().enumerate() {
            let value = match self.arguments.get(at) {
                Some(argument) => context
                    .substitute_declaration_value(argument, source)
                    .and_then(|substitution| {
                        substitution.into_value(
                            &source.url_data,
                            &parameter.descriptors,
                            context.computed_context,
                            None,
                        )
                    })
                    .ok()
                    .and_then(|value| replace_keyword(value, &parameter.name, context, || None)),
                None if parameter.default.is_none() => return Err(()),
                None => None,
            };
            if value.is_none() {
                missing.push(at);
            }
            scope.set(&parameter.name, value.clone(), context.stylist);
            scope.parameters.push(value);
        }

        let running = RunningFunction::start(&self.name).ok_or(())?;
        for at in missing {
            let parameter = &function.prelude.parameters[at];
            let Some(ref default) = parameter.default else {
                continue;
            };
            let value = scope
                .work_out(default, &parameter.descriptors, Some(&parameter.name), context)
                .0
                .and_then(|value| replace_keyword(value, &parameter.name, context, || None));
            scope.set(&parameter.name, value.clone(), context.stylist);
            scope.parameters[at] = value;
        }
        let result = scope.run(context);
        if running.is_in_cycle() {
            return Err(());
        }
        result
    }
}

/// A value that is only a keyword like `inherit` means the custom property of the caller, or what
/// `initial` gives.
fn replace_keyword(
    value: ComputedRegisteredValue,
    name: &Name,
    context: &SubstitutionReplacementContext,
    initial: impl FnOnce() -> Value,
) -> Value {
    let keyword = value
        .as_universal()
        .and_then(|value| CSSWideKeyword::from_ident(value.css.trim()).ok());
    match keyword {
        None => Some(value),
        Some(CSSWideKeyword::Initial) => initial(),
        Some(_) => value_of_caller(name, context),
    }
}

fn value_of_caller(name: &Name, context: &SubstitutionReplacementContext) -> Value {
    let registration = context.stylist.get_custom_property_registration(name);
    context
        .substitution_functions
        .get_var(registration, name)
        .cloned()
}

/// Replaces what an attribute's value asks for, with the custom properties of `context`.
pub(super) fn replace_in_attribute(
    value: &VariableValue,
    context: &mut SubstitutionReplacementContext,
) -> Option<String> {
    if !value.has_references() {
        return Some(value.css.clone());
    }
    let _running = Running::enter(MAX_DEPTH)?;
    let mut inner = SubstitutionReplacementContext {
        property_id: context.property_id,
        substitution_functions: context.substitution_functions,
        stylist: context.stylist,
        computed_context: context.computed_context,
        attribute_tracker: context.attribute_tracker,
        seen: context.seen.clone(),
        in_function: true,
        caller: context.caller,
        cyclic: Vec::new(),
    };
    let css = inner
        .substitute_variable_value(value, None)
        .ok()?
        .css
        .into_owned();
    context.cyclic.append(&mut inner.cyclic);
    Some(css)
}

impl DashedFunction {
    /// The custom properties of the element that the function asks for, without those in the
    /// arguments, and what else its values depend on.
    pub(crate) fn outer_names(&self, stylist: &Stylist) -> (Vec<Name>, ReferenceFlags) {
        let mut names = Vec::new();
        let mut flags = ReferenceFlags::empty();
        if let Some(function) = stylist.lookup_function(&self.name) {
            collect_outer_names(
                function,
                stylist,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut names,
                &mut flags,
            );
        }
        (names, flags)
    }
}

/// The custom properties as a function sees them: those of its caller, and its own.
struct Scope<'f> {
    function: &'f UsableFunction,
    values: ComputedSubstitutionFunctions,
    /// The arguments or defaults, in the order of the parameters.
    parameters: Vec<Value>,
}

impl Scope<'_> {
    fn index_of_parameter(&self, name: &Name) -> Option<usize> {
        self.function
            .prelude
            .parameters
            .iter()
            .position(|parameter| parameter.name == *name)
    }

    fn set(&mut self, name: &Name, value: Value, stylist: &Stylist) {
        let registration = stylist.get_custom_property_registration(name);
        match value {
            Some(value) => self.values.insert_var(registration, name, value),
            None => self.values.remove_var(registration, name),
        }
    }

    /// Works out a value inside of the function. `name` is the property it is for. Also returns
    /// which properties were found to refer to themselves.
    fn work_out(
        &self,
        value: &VariableValue,
        descriptors: &PropertyDescriptors,
        name: Option<&Name>,
        context: &mut SubstitutionReplacementContext,
    ) -> (Value, Vec<Name>) {
        let mut inner = SubstitutionReplacementContext {
            property_id: context.property_id,
            substitution_functions: &self.values,
            stylist: context.stylist,
            computed_context: context.computed_context,
            attribute_tracker: context.attribute_tracker,
            seen: name.into_iter().cloned().collect(),
            in_function: true,
            caller: Some(context.substitution_functions),
            cyclic: Vec::new(),
        };
        let result = inner.substitute_variable_value(value, None);
        let cyclic = std::mem::take(&mut inner.cyclic);
        if name.is_some_and(|name| cyclic.contains(name)) {
            return (None, cyclic);
        }
        let value = result.ok().and_then(|mut substitution| {
            substitution.attr_tainted |= value.is_attr_tainted();
            substitution
                .into_value(&value.url_data, descriptors, context.computed_context, None)
                .ok()
        });
        (value, cyclic)
    }

    fn run<'r>(
        mut self,
        context: &mut SubstitutionReplacementContext,
    ) -> Result<Substitution<'r>, ()> {
        let declarations = self.function.declarations.iter();
        let result = declarations
            .clone()
            .find(|declaration| declaration.name == *result_name())
            .ok_or(())?;
        let locals = declarations
            .filter(|declaration| declaration.name != *result_name())
            .map(|declaration| (&declaration.name, &declaration.value));

        // All are set first, as each may refer to those after it.
        let mut unfinished = Vec::new();
        for (name, value) in locals {
            let parameter = self.index_of_parameter(name);
            let initial = || parameter.and_then(|at| self.parameters[at].clone());
            let value = match value {
                FunctionValue::Value(value) => {
                    unfinished.push((name, value, parameter));
                    Some(ComputedRegisteredValue::universal(value.clone()))
                },
                FunctionValue::Keyword(CSSWideKeyword::Initial) => initial(),
                FunctionValue::Keyword(_) => value_of_caller(name, context),
            };
            self.set(name, value, context.stylist);
        }
        let mut finished = Vec::with_capacity(unfinished.len());
        let mut all_cyclic = Vec::new();
        for (name, value, parameter) in unfinished {
            let descriptors = match parameter {
                Some(at) => &self.function.prelude.parameters[at].descriptors,
                None => PropertyDescriptors::unregistered(),
            };
            if !value.has_references() && descriptors.is_universal() {
                continue;
            }
            let (value, mut cyclic) = self.work_out(value, descriptors, Some(name), context);
            all_cyclic.append(&mut cyclic);
            let value = value.and_then(|value| {
                replace_keyword(value, name, context, || {
                    parameter.and_then(|at| self.parameters[at].clone())
                })
            });
            finished.push((name, value));
        }
        for (name, value) in finished {
            let value = value.filter(|_| !all_cyclic.contains(name));
            self.set(name, value, context.stylist);
        }

        let result = match result.value {
            FunctionValue::Value(ref value) => value,
            // The property that uses the function gets the keyword.
            FunctionValue::Keyword(keyword) => {
                return Ok(Substitution::new(
                    Cow::Borrowed(keyword.to_str()),
                    TokenSerializationType::Other,
                    TokenSerializationType::Other,
                    false,
                ));
            },
        };
        let value = self
            .work_out(result, &self.function.prelude.returns, None, context)
            .0
            .ok_or(())?;
        let VariableValue {
            css,
            first_token_type,
            last_token_type,
            ..
        } = value.to_variable_value();
        Ok(Substitution::new(
            Cow::Owned(css),
            first_token_type,
            last_token_type,
            value.attr_tainted,
        ))
    }
}

/// Adds the custom properties of the element that a call of `function` can ask for. Those that
/// belong to functions are in `own`, and functions that were looked at in `seen`: each is looked at
/// only once, or functions that call others several times could take forever.
fn collect_outer_names(
    function: &UsableFunction,
    stylist: &Stylist,
    own: &mut Vec<Name>,
    seen: &mut Vec<Name>,
    names: &mut Vec<Name>,
    flags: &mut ReferenceFlags,
) {
    if seen.contains(&function.prelude.name) {
        return;
    }
    seen.push(function.prelude.name.clone());
    let own_before = own.len();
    own.extend(
        function
            .prelude
            .parameters
            .iter()
            .map(|parameter| parameter.name.clone()),
    );
    own.extend(
        function
            .declarations
            .iter()
            .map(|declaration| declaration.name.clone()),
    );
    for parameter in &function.prelude.parameters {
        if let Some(ref default) = parameter.default {
            collect_names(&default.references, stylist, own, seen, names, flags);
        }
    }
    for declaration in &function.declarations {
        match declaration.value {
            FunctionValue::Value(ref value) => {
                collect_names(&value.references, stylist, own, seen, names, flags);
            },
            FunctionValue::Keyword(_) => names.push(declaration.name.clone()),
        }
    }
    own.truncate(own_before);
}

fn collect_names(
    references: &References,
    stylist: &Stylist,
    own: &mut Vec<Name>,
    seen: &mut Vec<Name>,
    names: &mut Vec<Name>,
    flags: &mut ReferenceFlags,
) {
    *flags |= references.flags;
    let mut add = |name: &Name, own: &[Name]| {
        if !own.contains(name) && !names.contains(name) {
            names.push(name.clone());
        }
    };
    let mut called = Vec::new();
    for reference in &references.refs {
        match reference.function {
            SubstitutionFunction::Var(ref function) => {
                if let SubstitutionArgument::Parsed(ref name) = function.name {
                    add(&name.0, own);
                }
            },
            // The caller can be the element, also where the name is one of the function.
            SubstitutionFunction::Inherit(ref function) => {
                if let SubstitutionArgument::Parsed(ref name) = function.0.name {
                    add(&name.0, &[]);
                }
            },
            SubstitutionFunction::If(ref function) => {
                let mut values = Vec::new();
                for branch in &function.branches {
                    branch.for_each_dependency(&mut |name| add(&name, own), &mut |value| {
                        values.push(value)
                    });
                }
            },
            SubstitutionFunction::Dashed(ref function) => {
                called.extend(stylist.lookup_function(&function.name));
            },
            _ => {},
        }
    }
    for reference in &references.refs {
        reference.function.for_each_unparsed_value(|value| {
            collect_names(&value.references, stylist, own, seen, names, flags)
        });
    }
    for function in called {
        collect_outer_names(function, stylist, own, seen, names, flags);
    }
}

/// Whether there is a call of such a function in `css`, or something that looks like it.
pub(crate) fn may_have_dashed_function(css: &str) -> bool {
    css.match_indices("--").any(|(at, _)| {
        let rest = &css[at + 2..];
        let end = rest
            .find(|c: char| c.is_ascii() && !matches!(c, '-' | '_' | '\\' | '0'..='9' | 'a'..='z' | 'A'..='Z'))
            .unwrap_or(rest.len());
        end > 0 && rest[end..].starts_with('(')
    })
}
