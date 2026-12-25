//! Early errors, noticed on the walk that resolves names.
//!
//! What the parser lets through may still be an error of syntax: a name declared twice, a `break` with nothing to leave. Telling for certain takes a full
//! check, with the scopes and symbols of the whole program. Nearly every program has none of these errors, nor anything close to one. So the resolver only
//! asks whether there is room for `doubt`: it takes some programs that are right for doubtful, but never one that is wrong for right. Only then is the full
//! check made, and what that says counts.

use alloc::vec::Vec;

use oxc_ast::ast::{
    ArrowFunctionExpression, BindingIdentifier, BindingPattern, CallExpression, Class, ClassElement, Directive, Expression, FormalParameters, Function, IdentifierReference, ImportDeclarationSpecifier,
    LabelIdentifier, LabeledStatement, MethodDefinitionKind, ModuleExportName, NumericLiteral, Program, PropertyKey, Statement, StringLiteral, VariableDeclaration, VariableDeclarationKind,
};
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span};
use oxc_syntax::scope::ScopeFlags;
use rustc_hash::FxHashMap as HashMap;

use crate::names::Names;
use crate::scope::{Decls, LevelKind, Resolver};

/// What of `super` may be used.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Supers {
    #[default]
    None,
    Property,
    /// `super()` too.
    Call,
}

/// Where the walk is, as far as that decides what is an error.
#[derive(Clone, Copy, Default)]
pub(crate) struct Place {
    pub supers: Supers,
    /// In the value of a class field or in a static block.
    pub initializer: bool,
    /// The same, of a static one.
    pub statik: bool,
    /// In the parameters of a function.
    pub params: bool,
    /// In a loop or `switch`.
    pub breaks: bool,
    /// In a loop.
    pub continues: bool,
    /// Right in a generator or an `async` function.
    pub resumable: bool,
}

/// Words that strict code may not use as names.
pub(crate) fn is_strict_word(name: &str) -> bool {
    matches!(name, "implements" | "interface" | "let" | "package" | "private" | "protected" | "public" | "static" | "yield")
}

/// Whether the parameters are nothing but names.
fn is_simple(params: &FormalParameters<'_>) -> bool {
    params.rest.is_none() && params.items.iter().all(|p| p.initializer.is_none() && matches!(p.pattern, BindingPattern::BindingIdentifier(_)))
}

pub(crate) fn is_prototype(key: &PropertyKey<'_>) -> bool {
    match key {
        PropertyKey::StaticIdentifier(id) => id.name == "__proto__",
        PropertyKey::StringLiteral(s) => s.value.as_str() == Some("__proto__"),
        _ => false,
    }
}

/// The functions with a direct `eval` in them or in a function in them, by where their parameters start, and whether one is right in them: only to
/// those can it add variables, and only there names that nobody declares have to be looked for each time.
pub(crate) fn evals(program: &Program<'_>) -> HashMap<u32, bool> {
    let text = program.source_text.as_bytes();
    // With `\u`, a name can be written in other ways
    let mut near: Vec<u32> = [&b"eval"[..], b"\\u"].into_iter().flat_map(|word| memchr::memmem::find_iter(text, word)).map(|at| at as u32).collect();
    if near.is_empty() {
        return HashMap::default();
    }
    near.sort_unstable();
    let mut finder = Evals { near, inside: Vec::new(), found: HashMap::default() };
    finder.visit_program(program);
    finder.found
}

struct Evals {
    /// The only places where there may be one.
    near: Vec<u32>,
    /// The functions around.
    inside: Vec<u32>,
    found: HashMap<u32, bool>,
}

impl Evals {
    fn may_be_in(&self, span: Span) -> bool {
        self.near.get(self.near.partition_point(|&at| at < span.start)).is_some_and(|&at| at < span.end)
    }
}

impl<'a> Visit<'a> for Evals {
    fn visit_statement(&mut self, it: &Statement<'a>) {
        if self.may_be_in(it.span()) {
            walk::walk_statement(self, it);
        }
    }

    fn visit_expression(&mut self, it: &Expression<'a>) {
        if self.may_be_in(it.span()) {
            walk::walk_expression(self, it);
        }
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        self.inside.push(it.params.span.start);
        walk::walk_function(self, it, flags);
        self.inside.pop();
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.inside.push(it.params.span.start);
        walk::walk_arrow_function_expression(self, it);
        self.inside.pop();
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if !it.optional && it.callee.is_specific_id("eval") {
            for &function in &self.inside {
                self.found.entry(function).or_default();
            }
            if let Some(&function) = self.inside.last() {
                self.found.insert(function, true);
            }
        }
        walk::walk_call_expression(self, it);
    }
}

/// Whether the program needs the full check for what is right in it, outside of functions and blocks.
pub(crate) fn is_doubtful(program: &Program<'_>, module: bool, strict: bool) -> bool {
    if program.directives.iter().any(|d| d.directive.contains('\\')) {
        return true;
    }
    if !module {
        let d = Decls::static_block(&program.body);
        return d.1.twice || d.1.always || (strict && d.1.strict);
    }
    // `var` in blocks and functions declared twice are errors at the top level of a module, unlike in a script
    let mut vars = Decls::default();
    vars.vars(&program.body);
    let mut own = Decls::default();
    let mut exports = Vec::new();
    for s in &program.body {
        match s {
            Statement::ImportDeclaration(i) => {
                for sp in i.specifiers.iter().flatten() {
                    own.imported(match sp {
                        ImportDeclarationSpecifier::ImportSpecifier(x) => &x.local,
                        ImportDeclarationSpecifier::ImportDefaultSpecifier(x) => &x.local,
                        ImportDeclarationSpecifier::ImportNamespaceSpecifier(x) => &x.local,
                    });
                }
            }
            Statement::ExportNamedDeclaration(e) => exports.extend(e.specifiers.iter().map(|sp| &sp.local)),
            Statement::ExportDeclaration(e) => own.exported(&e.declaration),
            Statement::ExportDefaultDeclaration(e) => own.exported_default(&e.declaration),
            _ => {}
        }
        let words = matches!(s, Statement::ImportDeclaration(_) | Statement::ExportNamedDeclaration(_) | Statement::ExportFromDeclaration(_) | Statement::ExportAllDeclaration(_));
        if words && s.span().source_text(program.source_text).contains('\\') {
            return true;
        }
    }
    own.lexical(&program.body);
    let missing = |name: &ModuleExportName<'_>| {
        let name = match name {
            ModuleExportName::IdentifierReference(IdentifierReference { name, .. }) => name.as_str(),
            ModuleExportName::IdentifierName(id) => id.name.as_str(),
            ModuleExportName::StringLiteral(_) => return true,
        };
        own.0.get(name).is_none() && vars.0.get(name).is_none()
    };
    let odd = |d: &Decls<'_>| d.1.always || d.1.strict;
    own.1.twice || odd(&own) || odd(&vars) || own.0.iter().any(|d| vars.0.get(d.name).is_some()) || exports.into_iter().any(missing)
}

impl<'a> Resolver<'a> {
    /// Goes into a function, or something like one. Gives what to `move_back` to.
    pub(super) fn move_to(&mut self, place: Place) -> (Place, Vec<(&'a str, bool)>) {
        (core::mem::replace(&mut self.place, place), core::mem::take(&mut self.labels))
    }

    pub(super) fn move_back(&mut self, (place, labels): (Place, Vec<(&'a str, bool)>)) {
        self.place = place;
        self.labels = labels;
    }

    /// A name that is used, not declared.
    #[inline(never)]
    pub(super) fn word(&mut self, name: &str) {
        match name {
            "await" => self.doubt = true,
            "arguments" => self.doubt |= self.place.initializer,
            _ => self.doubt |= self.strict && is_strict_word(name),
        }
    }

    /// The name of a function, which its own strictness decides about too.
    pub(super) fn name(&mut self, id: Option<&BindingIdentifier<'_>>) {
        if let Some(id) = id {
            let name = id.name.as_str();
            self.doubt |= matches!(name, "let" | "await") || (self.strict && (is_strict_word(name) || matches!(name, "eval" | "arguments")));
        }
    }

    pub(super) fn directives(&mut self, ds: &[Directive<'_>], params: Option<&FormalParameters<'_>>) {
        for d in ds {
            self.doubt |= d.directive.contains('\\') || (d.directive.as_str() == "use strict" && !params.is_none_or(is_simple));
        }
    }

    /// The parts of a class that are not walked.
    pub(super) fn class_parts(&mut self, c: &Class<'_>) {
        let mut constructors = 0;
        self.doubt |= !c.decorators.is_empty();
        for e in &c.body.body {
            self.doubt |= match e {
                ClassElement::MethodDefinition(m) => {
                    constructors += usize::from(m.kind == MethodDefinitionKind::Constructor);
                    !m.decorators.is_empty()
                }
                ClassElement::PropertyDefinition(p) => !p.decorators.is_empty(),
                ClassElement::StaticBlock(_) => false,
                _ => true,
            };
        }
        self.doubt |= constructors > 1;
    }

    /// The name of a property, not computed.
    pub(super) fn key(&mut self, key: &PropertyKey<'_>) {
        match key {
            PropertyKey::StringLiteral(s) => self.string(s),
            PropertyKey::NumericLiteral(n) => self.number(n),
            _ => {}
        }
    }

    /// Octal escapes are errors in strict code.
    pub(super) fn string(&mut self, s: &StringLiteral<'_>) {
        // As long as its value, but for the quotes: nothing in it is escaped
        if !self.strict || s.span.size() as usize == s.value.len() + 2 {
            return;
        }
        let mut bytes = s.span.source_text(self.text).bytes().peekable();
        while let Some(b) = bytes.next() {
            if b == b'\\' {
                self.doubt |= match bytes.next() {
                    Some(b'0') => bytes.peek().is_some_and(u8::is_ascii_digit),
                    Some(b'1'..=b'9') => true,
                    _ => false,
                };
            }
        }
    }

    pub(super) fn number(&mut self, n: &NumericLiteral<'_>) {
        if self.strict
            && let Some(raw) = &n.raw
        {
            let b = raw.as_bytes();
            self.doubt |= b.len() > 1 && b[0] == b'0' && b[1].is_ascii_digit();
        }
    }

    /// A name that is given a value.
    pub(super) fn assigned(&mut self, name: &str) {
        self.doubt |= self.strict && matches!(name, "eval" | "arguments");
        if let Some((key, LevelKind::Block)) = self.look_up(name) {
            *self.writes.entry(key).or_default() += 1;
        }
    }

    pub(super) fn callee(&mut self, e: &'a Expression<'a>) {
        self.doubt |= matches!(e, Expression::Super(_)) && self.place.supers != Supers::Call;
        self.expr(e);
    }

    pub(super) fn deleted(&mut self, e: &Expression<'_>) {
        self.doubt |= match e.get_inner_expression() {
            Expression::Identifier(_) => self.strict,
            Expression::PrivateFieldExpression(_) => true,
            Expression::ChainExpression(c) => matches!(c.expression, oxc_ast::ast::ChainElement::PrivateFieldExpression(_)),
            _ => false,
        };
    }

    /// `await` or `yield`.
    pub(super) fn suspends_here(&mut self) {
        self.doubt |= self.place.params || self.place.statik;
    }

    /// The body of a loop.
    pub(super) fn body(&mut self, s: &'a Statement<'a>) {
        self.doubt |= matches!(s, Statement::FunctionDeclaration(_));
        let place = self.place;
        (self.place.breaks, self.place.continues) = (true, true);
        self.statement(s);
        self.place = place;
    }

    pub(super) fn labeled(&mut self, l: &'a LabeledStatement<'a>) {
        let name = l.label.name.as_str();
        let mut body = &l.body;
        while let Statement::LabeledStatement(inner) = body {
            body = &inner.body;
        }
        self.word(name);
        self.doubt |= matches!(body, Statement::FunctionDeclaration(_)) || self.labels.iter().any(|&(other, _)| other == name);
        self.labels.push((name, body.is_iteration_statement()));
        self.statement(&l.body);
        self.labels.pop();
    }

    /// `break`, or `continue` when `again`.
    pub(super) fn jump(&mut self, label: Option<&LabelIdentifier<'_>>, again: bool) {
        let known = match label {
            Some(label) => self.labels.iter().any(|&(name, is_loop)| label.name == name && (is_loop || !again)),
            None if again => self.place.continues,
            None => self.place.breaks,
        };
        self.doubt |= !known;
    }

    /// `var` may not have a name that a block around it declares.
    pub(super) fn variables(&mut self, d: &'a VariableDeclaration<'a>) {
        match d.kind {
            VariableDeclarationKind::Var => {
                if self.levels.last().is_some_and(|l| l.kind != LevelKind::Var) {
                    for v in &d.declarations {
                        self.hoisted(&v.id);
                    }
                }
            }
            VariableDeclarationKind::Let | VariableDeclarationKind::Const => {}
            _ => self.doubt = true,
        }
    }

    fn hoisted(&mut self, p: &'a BindingPattern<'a>) {
        let mut names = Decls::default();
        names.pattern(p, crate::scope::DeclKind::Var, None);
        let blocks = self.levels.iter().rev().take_while(|l| l.kind != LevelKind::Var).filter(|l| l.kind == LevelKind::Block);
        self.doubt |= blocks.map(|l| &l.names).any(|declared| names.0.iter().any(|d| Names::get(declared, d.name).is_some()));
    }
}
