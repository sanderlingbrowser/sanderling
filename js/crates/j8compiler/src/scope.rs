use alloc::sync::Arc;
use core::ptr::NonNull;

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, ArrayExpressionElement, ArrowFunctionBody, ArrowFunctionExpression, AssignmentTarget, AssignmentTargetMaybeDefault, AssignmentTargetProperty, BindingIdentifier, BindingPattern,
    CatchClause, ChainElement, Class, ClassElement, Declaration, ExportDefaultDeclarationKind, Expression, ForStatementInit, ForStatementLeft, FormalParameters, Function, MemberExpression,
    MethodDefinitionKind, ObjectPropertyKind, PrivateIdentifier, PropertyKey, PropertyKind, SimpleAssignmentTarget, Statement, VariableDeclaration, VariableDeclarationKind,
};
use oxc_span::Span;
use oxc_syntax::operator::UnaryOperator;

use crate::early::{self, Place, Supers};
use crate::js::{Pieces, stack_address};
use crate::share::{Found, Share, Work};
use crate::names::{Named, Names};

pub(crate) type Key = u64;

const THIS_KEY: Key = 1 << 32;

const NEW_TARGET_KEY: Key = 2 << 32;

const ARGUMENTS_KEY: Key = 3 << 32;

const POSITION_MASK: Key = (1 << 32) - 1;

const ANNEXB_KEY: Key = 4 << 32;

const EVAL_VARS_KEY: Key = 5 << 32;

const OUTER_KEY: Key = 6 << 32;

pub(crate) const THIS: &str = "this";

pub(crate) const NEW_TARGET: &str = "new.target";

pub(crate) const ARGUMENTS: &str = "arguments";

#[derive(Clone, Copy)]
pub(crate) enum DeclKind<'a> {
    This,
    SelfName,
    Param(u16),
    Var,
    Let,
    Const,
    Function(&'a Function<'a>),
    NewTarget,
    Arguments,
}

/// Whether a block has `using` declarations of its own, and whether it waits for any.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Using {
    No,
    Yes,
    Await,
}

impl Using {
    fn of(d: &VariableDeclaration<'_>) -> Self {
        match d.kind {
            VariableDeclarationKind::Using => Self::Yes,
            VariableDeclarationKind::AwaitUsing => Self::Await,
            _ => Self::No,
        }
    }

    pub fn in_list(stmts: &[Statement<'_>]) -> Self {
        let declarations = stmts.iter().filter_map(|s| if let Statement::VariableDeclaration(d) = s { Some(Self::of(d)) } else { None });
        declarations.max().unwrap_or(Self::No)
    }

    pub fn in_init(init: Option<&ForStatementInit<'_>>) -> Self {
        if let Some(ForStatementInit::VariableDeclaration(d)) = init { Self::of(d) } else { Self::No }
    }

    pub fn in_head(left: &ForStatementLeft<'_>) -> Self {
        if let ForStatementLeft::VariableDeclaration(d) = left { Self::of(d) } else { Self::No }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Decl<'a> {
    pub name: &'a str,
    pub key: Key,
    pub kind: DeclKind<'a>,
    pub ready: Option<u32>,
}

impl<'a> Named<'a> for Decl<'a> {
    fn name(&self) -> &'a str {
        self.name
    }
}

/// The declarations of a scope, with what may be wrong with them.
#[derive(Default)]
pub(crate) struct Decls<'a>(pub Names<'a, Decl<'a>>, pub Suspect);

/// What only a full check can tell to be right (see `crate::early`).
#[derive(Default)]
pub(crate) struct Suspect {
    adding: Adding,
    /// A name is declared twice where that may be an error.
    pub twice: bool,
    /// A name is a word strict code may not declare.
    pub strict: bool,
    /// A name is a word that is not always allowed.
    pub always: bool,
}

/// What the declarations being added are.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Adding {
    /// Those of a block: no two of a name.
    #[default]
    Block,
    Parameters,
    /// Those of a function's body, or of a script: here functions are like `var`.
    Body,
    /// Those the program does not write itself.
    Implied,
}

impl Suspect {
    fn word(&mut self, name: &str) {
        match name {
            "let" | "await" => self.always = true,
            _ if early::is_strict_word(name) || matches!(name, "eval" | ARGUMENTS) => self.strict = true,
            _ => {}
        }
    }

    fn again(&mut self, old: DeclKind<'_>, new: DeclKind<'_>) {
        use DeclKind::{Const, Function, Let, NewTarget, Param, SelfName, This, Var};
        self.twice |= match (self.adding, old, new) {
            (Adding::Implied, ..) | (_, This | NewTarget | SelfName, _) => false,
            (Adding::Block | Adding::Parameters, ..) | (_, _, Let | Const) => true,
            (_, Param(_) | Var | Function(_), _) => false,
            (_, _, _) => true,
        };
    }
}

impl<'a> Decls<'a> {
    pub fn key(span: Span) -> Key {
        Key::from(span.start)
    }

    /// `this` of a script or module. No function starts there, as one may at the start of the program.
    pub const PROGRAM_THIS: Key = THIS_KEY | POSITION_MASK;

    pub fn this_key(span: Span) -> Key {
        THIS_KEY | Key::from(span.start)
    }

    fn add(&mut self, d: Decl<'a>) {
        if self.1.adding != Adding::Implied && matches!(d.name.len(), 3..=10) {
            self.1.word(d.name);
        }
        match self.0.get_mut(d.name) {
            Some(e) => {
                self.1.again(e.kind, d.kind);
                if matches!(d.kind, DeclKind::Function(_)) {
                    e.kind = d.kind;
                }
            }
            None => self.0.push(d),
        }
    }

    fn ident(id: &'a BindingIdentifier<'a>, kind: DeclKind<'a>) -> Decl<'a> {
        Decl { name: id.name.as_str(), key: Self::key(id.span), kind, ready: None }
    }

    fn lexical_ident(id: &'a BindingIdentifier<'a>, kind: DeclKind<'a>, ready: u32) -> Decl<'a> {
        Decl { ready: Some(ready), ..Self::ident(id, kind) }
    }

    pub(super) fn pattern(&mut self, p: &'a BindingPattern<'a>, kind: DeclKind<'a>, ready: Option<u32>) {
        match p {
            BindingPattern::BindingIdentifier(id) => self.add(Decl { ready, ..Self::ident(id, kind) }),
            BindingPattern::ObjectPattern(o) => {
                o.properties.iter().for_each(|b| self.pattern(&b.value, kind, ready));
                if let Some(r) = &o.rest {
                    self.pattern(&r.argument, kind, ready);
                }
            }
            BindingPattern::ArrayPattern(a) => {
                a.elements.iter().flatten().for_each(|e| self.pattern(e, kind, ready));
                if let Some(r) = &a.rest {
                    self.pattern(&r.argument, kind, ready);
                }
            }
            BindingPattern::AssignmentPattern(a) => self.pattern(&a.left, kind, ready),
        }
    }

    pub(crate) fn declarators(&mut self, d: &'a VariableDeclaration<'a>, kind: DeclKind<'a>) {
        let lexical = matches!(kind, DeclKind::Let | DeclKind::Const);
        for v in &d.declarations {
            self.pattern(&v.id, kind, lexical.then_some(v.span.end));
        }
    }

    pub fn imported(&mut self, id: &'a BindingIdentifier<'a>) {
        self.add(Self::ident(id, DeclKind::Const));
    }

    pub fn exported(&mut self, d: &'a Declaration<'a>) {
        match d {
            Declaration::VariableDeclaration(d) => self.declarators(d, DeclKind::Let),
            Declaration::FunctionDeclaration(f) => f.id.iter().for_each(|id| self.add(Self::ident(id, DeclKind::Let))),
            Declaration::ClassDeclaration(c) => c.id.iter().for_each(|id| self.add(Self::ident(id, DeclKind::Let))),
            _ => {}
        }
    }

    pub fn exported_default(&mut self, d: &'a ExportDefaultDeclarationKind<'a>) {
        let id = match d {
            ExportDefaultDeclarationKind::FunctionDeclaration(f) => &f.id,
            ExportDefaultDeclarationKind::ClassDeclaration(c) => &c.id,
            _ => &None,
        };
        id.iter().for_each(|id| self.add(Self::ident(id, DeclKind::Let)));
    }

    pub fn vars(&mut self, stmts: &'a [Statement<'a>]) {
        for s in stmts {
            self.var_in(s);
        }
    }

    fn var_in(&mut self, s: &'a Statement<'a>) {
        match s {
            Statement::VariableDeclaration(d) if d.kind == VariableDeclarationKind::Var => self.declarators(d, DeclKind::Var),
            Statement::BlockStatement(b) => self.vars(&b.body),
            Statement::IfStatement(i) => {
                self.var_in(&i.consequent);
                if let Some(a) = &i.alternate {
                    self.var_in(a);
                }
            }
            Statement::WhileStatement(w) => self.var_in(&w.body),
            Statement::DoWhileStatement(w) => self.var_in(&w.body),
            Statement::ForStatement(f) => {
                if let Some(ForStatementInit::VariableDeclaration(d)) = &f.init
                    && d.kind == VariableDeclarationKind::Var
                {
                    self.declarators(d, DeclKind::Var);
                }
                self.var_in(&f.body);
            }
            Statement::ForInStatement(f) => {
                if let ForStatementLeft::VariableDeclaration(d) = &f.left
                    && d.kind == VariableDeclarationKind::Var
                {
                    self.declarators(d, DeclKind::Var);
                }
                self.var_in(&f.body);
            }
            Statement::ForOfStatement(f) => {
                if let ForStatementLeft::VariableDeclaration(d) = &f.left
                    && d.kind == VariableDeclarationKind::Var
                {
                    self.declarators(d, DeclKind::Var);
                }
                self.var_in(&f.body);
            }
            Statement::LabeledStatement(l) => self.var_in(&l.body),
            Statement::SwitchStatement(sw) => sw.cases.iter().for_each(|c| self.vars(&c.consequent)),
            Statement::TryStatement(t) => {
                self.vars(&t.block.body);
                if let Some(h) = &t.handler {
                    self.vars(&h.body.body);
                }
                if let Some(f) = &t.finalizer {
                    self.vars(&f.body);
                }
            }
            Statement::WithStatement(w) => self.var_in(&w.body),
            _ => {}
        }
    }

    pub fn lexical(&mut self, stmts: &'a [Statement<'a>]) {
        for s in stmts {
            match s {
                Statement::VariableDeclaration(d) if d.kind == VariableDeclarationKind::Let => self.declarators(d, DeclKind::Let),
                Statement::VariableDeclaration(d) if d.kind != VariableDeclarationKind::Var => self.declarators(d, DeclKind::Const),
                Statement::FunctionDeclaration(f) => {
                    if let Some(id) = &f.id {
                        self.add(Self::ident(id, DeclKind::Function(f)));
                    }
                }
                Statement::ClassDeclaration(c) => {
                    if let Some(id) = &c.id {
                        self.add(Self::lexical_ident(id, DeclKind::Let, c.span.end));
                    }
                }
                _ => {}
            }
        }
    }

    pub fn annexb(stmts: &'a [Statement<'a>], outer: Vec<&'a str>) -> Vec<&'a Function<'a>> {
        let mut out = Vec::new();
        let mut stack = alloc::vec![outer];
        for s in stmts {
            Self::annexb_stmt(s, &mut stack, &mut out);
        }
        out
    }

    fn annexb_vars(&mut self, stmts: &'a [Statement<'a>], params: Option<&'a FormalParameters<'a>>) {
        for f in Self::annexb_functions(stmts, params) {
            if let (Some(id), Some(key)) = (&f.id, Self::annexb_key(f)) {
                self.add(Decl { name: id.name.as_str(), key, kind: DeclKind::Var, ready: None });
            }
        }
    }

    pub fn annexb_functions(stmts: &'a [Statement<'a>], params: Option<&'a FormalParameters<'a>>) -> Vec<&'a Function<'a>> {
        let mut top = Self::default();
        top.lexical(stmts);
        let mut outer: Vec<&'a str> = top.0.iter().filter(|d| !matches!(d.kind, DeclKind::Function(_))).map(|d| d.name).collect();
        let mut ps = Self::default();
        for p in params.into_iter().flat_map(|p| p.items.iter()) {
            ps.pattern(&p.pattern, DeclKind::Var, None);
        }
        if let Some(r) = params.and_then(|p| p.rest.as_ref()) {
            ps.pattern(&r.rest.argument, DeclKind::Var, None);
        }
        outer.extend(ps.0.iter().map(|d| d.name));
        let mut found = Self::annexb(stmts, outer);
        found.retain(|f| f.id.as_ref().is_some_and(|id| id.name != ARGUMENTS));
        found
    }

    pub fn annexb_globals(&mut self, hoisted: &[&'a Function<'a>]) {
        for f in hoisted {
            if let (Some(id), Some(key)) = (&f.id, Self::annexb_key(f)) {
                self.add(Decl { name: id.name.as_str(), key, kind: DeclKind::Var, ready: None });
            }
        }
    }

    pub fn annexb_key(f: &Function<'_>) -> Option<Key> {
        f.id.as_ref().map(|id| ANNEXB_KEY | Self::key(id.span))
    }

    fn annexb_stmt(s: &'a Statement<'a>, stack: &mut Vec<Vec<&'a str>>, out: &mut Vec<&'a Function<'a>>) {
        match s {
            Statement::BlockStatement(b) => Self::annexb_block(&[b.body.as_slice()], stack, out),
            Statement::IfStatement(i) => {
                for clause in core::iter::once(&i.consequent).chain(i.alternate.as_ref()) {
                    if matches!(clause, Statement::FunctionDeclaration(_)) {
                        Self::annexb_block(&[core::slice::from_ref(clause)], stack, out);
                    } else {
                        Self::annexb_stmt(clause, stack, out);
                    }
                }
            }
            Statement::WhileStatement(w) => Self::annexb_stmt(&w.body, stack, out),
            Statement::DoWhileStatement(w) => Self::annexb_stmt(&w.body, stack, out),
            Statement::ForStatement(f) => {
                let mut head = Self::default();
                if let Some(ForStatementInit::VariableDeclaration(d)) = &f.init
                    && d.kind != VariableDeclarationKind::Var
                {
                    head.declarators(d, DeclKind::Let);
                }
                stack.push(head.0.iter().map(|d| d.name).collect());
                Self::annexb_stmt(&f.body, stack, out);
                stack.pop();
            }
            Statement::ForInStatement(f) => Self::annexb_loop(&f.left, &f.body, stack, out),
            Statement::ForOfStatement(f) => Self::annexb_loop(&f.left, &f.body, stack, out),
            Statement::LabeledStatement(l) => Self::annexb_stmt(&l.body, stack, out),
            Statement::SwitchStatement(sw) => {
                let cases: Vec<&'a [Statement<'a>]> = sw.cases.iter().map(|c| c.consequent.as_slice()).collect();
                Self::annexb_block(&cases, stack, out);
            }
            Statement::TryStatement(t) => {
                Self::annexb_block(&[t.block.body.as_slice()], stack, out);
                if let Some(h) = &t.handler {
                    let mut names = Self::default();
                    if let Some(p) = &h.param
                        && !matches!(p.pattern, BindingPattern::BindingIdentifier(_))
                    {
                        names.pattern(&p.pattern, DeclKind::Let, None);
                    }
                    stack.push(names.0.iter().map(|d| d.name).collect());
                    Self::annexb_block(&[h.body.body.as_slice()], stack, out);
                    stack.pop();
                }
                if let Some(f) = &t.finalizer {
                    Self::annexb_block(&[f.body.as_slice()], stack, out);
                }
            }
            _ => {}
        }
    }

    fn annexb_loop(left: &'a ForStatementLeft<'a>, body: &'a Statement<'a>, stack: &mut Vec<Vec<&'a str>>, out: &mut Vec<&'a Function<'a>>) {
        let mut head = Self::default();
        if let ForStatementLeft::VariableDeclaration(d) = left
            && d.kind != VariableDeclarationKind::Var
        {
            head.declarators(d, DeclKind::Let);
        }
        stack.push(head.0.iter().map(|d| d.name).collect());
        Self::annexb_stmt(body, stack, out);
        stack.pop();
    }

    fn annexb_block(parts: &[&'a [Statement<'a>]], stack: &mut Vec<Vec<&'a str>>, out: &mut Vec<&'a Function<'a>>) {
        let mut lexical = Self::default();
        for p in parts {
            lexical.lexical(p);
        }
        for f in parts.iter().flat_map(|p| p.iter()).filter_map(|s| match s {
            Statement::FunctionDeclaration(f) if !f.generator && !f.r#async => Some(f),
            _ => None,
        }) {
            let Some(id) = &f.id else { continue };
            let name = id.name.as_str();
            let other_lexical = lexical.0.iter().any(|d| d.name == name && !matches!(d.kind, DeclKind::Function(_)));
            if !other_lexical && !stack.iter().flatten().any(|n| *n == name) {
                out.push(f);
            }
        }
        stack.push(lexical.0.iter().map(|d| d.name).collect());
        for s in parts.iter().flat_map(|p| p.iter()) {
            Self::annexb_stmt(s, stack, out);
        }
        stack.pop();
    }

    pub fn with_scope(name: &'a str, span: Span) -> Self {
        Self(Names::from([Decl { name, key: Self::key(span), kind: DeclKind::Let, ready: None }]), Suspect::default())
    }

    pub fn block(stmts: impl IntoIterator<Item = &'a [Statement<'a>]>) -> Self {
        let mut d = Self::default();
        stmts.into_iter().for_each(|s| d.lexical(s));
        d
    }

    pub fn for_init(init: Option<&'a ForStatementInit<'a>>) -> Self {
        let mut d = Self::default();
        if let Some(ForStatementInit::VariableDeclaration(v)) = init {
            match v.kind {
                VariableDeclarationKind::Let => d.declarators(v, DeclKind::Let),
                VariableDeclarationKind::Var => {}
                _ => d.declarators(v, DeclKind::Const),
            }
        }
        d
    }

    pub fn for_head(left: &'a ForStatementLeft<'a>) -> Self {
        let mut d = Self::default();
        if let ForStatementLeft::VariableDeclaration(v) = left {
            match v.kind {
                VariableDeclarationKind::Let => d.declarators(v, DeclKind::Let),
                VariableDeclarationKind::Var => {}
                _ => d.declarators(v, DeclKind::Const),
            }
        }
        d
    }

    pub fn catch_param(c: &'a CatchClause<'a>) -> Self {
        let mut d = Self::default();
        if let Some(p) = &c.param {
            d.pattern(&p.pattern, DeclKind::Let, None);
        }
        d
    }

    pub fn class_scope(c: &'a Class<'a>, alloc: &'a Allocator) -> Self {
        let mut d = Self::default();
        if let Some(id) = &c.id {
            d.add(Self::lexical_ident(id, DeclKind::Const, c.span.end));
        }
        let hidden = |name, span: Span| Decl { name, key: Self::key(span), kind: DeclKind::Const, ready: None };
        let brands = [Hidden::brand(alloc, c.span, false), Hidden::brand(alloc, c.span, true)];
        for (i, name) in (1..).zip(Hidden::CLASS.into_iter().chain(brands)) {
            d.add(hidden(name, Span::new(c.span.start + i, c.span.start + i)));
        }
        for e in &c.body.body {
            match e {
                ClassElement::MethodDefinition(m) => {
                    if let PropertyKey::PrivateIdentifier(id) = &m.key {
                        d.add(hidden(Hidden::private(alloc, id), id.span));
                    }
                }
                ClassElement::PropertyDefinition(p) => match &p.key {
                    PropertyKey::PrivateIdentifier(id) => d.add(hidden(Hidden::private(alloc, id), id.span)),
                    _ if p.computed => d.add(hidden(Hidden::field_key(alloc, p.span), p.span)),
                    _ => {}
                },
                _ => {}
            }
        }
        d
    }

    pub fn home_object(span: Span) -> Self {
        let mut d = Self::default();
        d.add(Decl { name: Hidden::HOME, key: Self::key(span), kind: DeclKind::Const, ready: None });
        d
    }

    pub fn eval_lexical(stmts: &'a [Statement<'a>]) -> Self {
        let mut d = Self::default();
        d.lexical(stmts);
        d.0 = d.0.iter().filter(|x| matches!(x.kind, DeclKind::Let | DeclKind::Const)).copied().collect();
        d
    }

    pub fn eval_local(stmts: &'a [Statement<'a>], strict: bool) -> Self {
        if strict { Self::static_block(stmts) } else { Self::eval_lexical(stmts) }
    }

    /// A static block, or a script.
    pub fn static_block(stmts: &'a [Statement<'a>]) -> Self {
        let mut d = Self::default();
        d.1.adding = Adding::Body;
        d.vars(stmts);
        d.lexical(stmts);
        d
    }

    pub fn function(
        this: Option<Key>,
        self_name: Option<&'a BindingIdentifier<'a>>,
        params: Option<&'a FormalParameters<'a>>,
        stmts: &'a [Statement<'a>],
        sloppy: bool,
        eval_vars: Option<&'a str>,
    ) -> Self {
        let mut d = Self::default();
        d.1.adding = Adding::Implied;
        if let (Some(name), Some(p)) = (eval_vars, params) {
            d.add(Decl { name, key: EVAL_VARS_KEY | Self::key(p.span), kind: DeclKind::Var, ready: None });
        }
        if let Some(key) = this {
            d.add(Decl { name: THIS, key, kind: DeclKind::This, ready: None });
            d.add(Decl { name: NEW_TARGET, key: NEW_TARGET_KEY | (key & POSITION_MASK), kind: DeclKind::NewTarget, ready: None });
        }
        if let Some(id) = self_name {
            d.add(Self::ident(id, DeclKind::SelfName));
        }
        d.1.adding = Adding::Parameters;
        for (i, p) in params.into_iter().flat_map(|p| p.items.iter()).enumerate() {
            match &p.pattern {
                BindingPattern::BindingIdentifier(id) => d.add(Self::ident(id, DeclKind::Param(u16::try_from(i).unwrap_or(u16::MAX)))),
                pat => d.pattern(pat, DeclKind::Var, None),
            }
        }
        if let Some(r) = params.and_then(|p| p.rest.as_ref()) {
            d.pattern(&r.rest.argument, DeclKind::Var, None);
        }
        d.1.adding = Adding::Body;
        d.vars(stmts);
        d.lexical(stmts);
        d.1.adding = Adding::Implied;
        if sloppy {
            d.annexb_vars(stmts, params);
        }
        if let Some(key) = this {
            d.add(Decl { name: ARGUMENTS, key: ARGUMENTS_KEY | (key & POSITION_MASK), kind: DeclKind::Arguments, ready: None });
        }
        d
    }
}

pub(crate) struct Hidden;

impl Hidden {
    pub const HOME: &str = ".home_object";
    pub const STATIC_HOME: &str = ".static_home_object";
    pub const THIS_FUNCTION: &str = ".this_function";
    pub const EVAL_HOME: &str = ".eval_home";
    pub const EVAL_BRAND: &str = ".eval_brand";
    pub const EVAL_FIELDS: &str = ".eval_fields";
    pub const FIELDS: &str = ".instance_members_initializer";
    pub const CLASS: [&str; 3] = [Self::HOME, Self::STATIC_HOME, Self::FIELDS];

    pub fn brand(alloc: &Allocator, class: Span, statik: bool) -> &str {
        alloc.alloc_str(&format!("{}@{}", if statik { ".static_brand" } else { ".brand" }, class.start))
    }

    pub const CATCH: &str = ".catch";

    pub fn eval_vars<'a>(alloc: &'a Allocator, params: &FormalParameters<'_>) -> &'a str {
        alloc.alloc_str(&format!("%with@eval@{}", params.span.start))
    }

    pub fn with(alloc: &Allocator, span: Span) -> &str {
        alloc.alloc_str(&format!("%with@{}", span.start))
    }

    pub fn is_with(name: &str) -> bool {
        name.starts_with("%with@")
    }

    pub fn private<'a>(alloc: &'a Allocator, id: &PrivateIdentifier<'_>) -> &'a str {
        alloc.alloc_str(&format!("#{}", id.name.as_str()))
    }

    pub fn field_key(alloc: &Allocator, span: Span) -> &str {
        alloc.alloc_str(&format!("%key@{}", span.start))
    }
}

#[derive(Clone)]
pub(crate) struct Level<'a> {
    func: u32,
    pub(super) kind: LevelKind,
    pub(super) names: Arc<Names<'a, (&'a str, Key)>>,
    /// `this` as code at this level sees it: its own, else the one of the level around it
    this: Option<Key>,
    /// every name is in `captured` and `used`; the levels around it are then marked too
    captured: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LevelKind {
    /// Where `var` declares.
    Var,
    /// A block or the head of a loop: `var` in it may not have one of its names.
    Block,
    /// The parameter of a `catch` that is one name, which `var` may have too.
    Catch,
}

/// The walk over a program that finds out where its names lead, and whether anything in it needs a closer look for early errors (see `crate::early`).
pub(crate) struct Resolver<'a> {
    pub(super) levels: Vec<Level<'a>>,
    pub(super) funcs: u32,
    pub(super) func: u32,
    alloc: &'a Allocator,
    pub captured: HashSet<Key>,
    pub used: HashSet<Key>,
    pub(super) strict: bool,
    /// The functions with a direct `eval` in them (see `crate::early::evals`).
    pub(super) evals: Arc<HashMap<u32, bool>>,
    pub eval_fns: HashMap<u32, bool>,
    pub eval_this: HashSet<Key>,
    pub suspends: HashMap<u32, u32>,
    pub suspend_count: u32,
    pub(super) async_generator: bool,
    pub(super) text: &'a str,
    pub(super) place: Place,
    /// The labels here, and whether they are of loops.
    pub(super) labels: Vec<(&'a str, bool)>,
    /// There may be an early error: only a full check can tell.
    pub doubt: bool,
    /// How often names of loops and blocks are assigned, by where they are declared.
    pub(super) writes: HashMap<Key, u32>,
    /// Where to leave parts of the program for other threads.
    pub(super) share: Option<NonNull<Share>>,
    /// Whether anything was left there.
    pub(super) shared: bool,
    /// Parameters that `arguments` may share its elements with, by the key of `arguments`, where other threads still look for that.
    arguments: Vec<(Key, Vec<Key>)>,
    /// The most native stack that walks took so far.
    pub(super) stack_before: usize,
    /// The native stack that this one took before it got here, on another thread.
    pub(super) stack_outer: usize,
    /// The symbols assigned in exactly one place (`for` counters, see `Compiler::counter`).
    pub written_once: HashSet<u32>,
    /// Where the native stack ended at first, and at its deepest.
    pub(super) stack: (usize, usize),
}

/// What is around a program.
pub(crate) struct Outer<'a, 'd> {
    pub this: Key,
    pub local: Option<&'d Decls<'a>>,
    /// The names of the scopes, the innermost first, when they have `this` too.
    pub names: Option<&'d [Vec<&'a str>]>,
}

impl<'a> Resolver<'a> {
    pub(super) fn new(text: &'a str, alloc: &'a Allocator, strict: bool) -> Self {
        Self {
            levels: Vec::new(),
            funcs: 0,
            func: 0,
            alloc,
            captured: HashSet::default(),
            used: HashSet::default(),
            strict,
            evals: Arc::default(),
            eval_fns: HashMap::default(),
            eval_this: HashSet::default(),
            suspends: HashMap::default(),
            suspend_count: 0,
            async_generator: false,
            text,
            place: Place::default(),
            labels: Vec::new(),
            doubt: false,
            writes: HashMap::default(),
            share: None,
            shared: false,
            arguments: Vec::new(),
            stack_before: 0,
            stack_outer: 0,
            written_once: HashSet::default(),
            stack: (stack_address(), usize::MAX),
        }
    }

    /// `evals` are the functions with a direct `eval`. Other threads may help when `levels` tells how deeply the program nests.
    pub fn script(text: &'a str, stmts: &'a [Statement<'a>], alloc: &'a Allocator, scopes: Outer<'a, '_>, strict: bool, evals: HashMap<u32, bool>, levels: Option<usize>) -> Self {
        let threads = if levels.is_some() { Pieces::threads(text) } else { 0 };
        let mut r = Self::new(text, alloc, strict);
        r.evals = Arc::new(evals);
        r.enter(scopes);
        if threads == 0 {
            r.statements(stmts);
        } else {
            r.walk_with(threads, levels.unwrap_or_default(), stmts);
        }
        r.written_once = r.writes.iter().filter(|&(_, &n)| n == 1).filter_map(|(&key, _)| u32::try_from(key).ok()).collect();
        r
    }

    fn enter(&mut self, scopes: Outer<'a, '_>) {
        let mut n = 0;
        for level in scopes.names.unwrap_or(&[]).iter().rev() {
            let names = level.iter().map(|&name| {
                n += 1;
                (name, OUTER_KEY | n)
            });
            self.level(u32::MAX, LevelKind::Var, names.collect());
        }
        if scopes.names.is_none() {
            self.level(0, LevelKind::Var, Names::from([(THIS, scopes.this)]));
        }
        if let Some(d) = scopes.local {
            self.push(d, LevelKind::Var);
        }
    }

    /// Adds what a part of the program has, that another walk went over.
    pub(super) fn merge(&mut self, found: Found) {
        self.eval_fns.extend(found.eval_fns);
        self.eval_this.extend(found.eval_this);
        self.doubt |= found.doubt;
        // Only the code of the program itself, outside of any function, is counted here: see `may_split`
        self.suspend_count += found.suspend_count;
        self.stack_before = self.stack_before.max(found.stack);
        if self.used.len() < found.used.len() {
            let mine = core::mem::replace(&mut self.used, found.used);
            self.used.extend(mine);
        } else {
            self.used.extend(found.used);
        }
        self.captured.extend(found.captured);
        self.suspends.extend(found.suspends);
        for (key, n) in found.writes {
            *self.writes.entry(key).or_default() += n;
        }
        self.arguments.extend(found.arguments);
    }

    /// What this walk found, for the one that goes on with it.
    pub(super) fn found(self) -> Found {
        Found {
            stack: self.stack_used(),
            eval_fns: self.eval_fns,
            eval_this: self.eval_this,
            doubt: self.doubt,
            suspend_count: self.suspend_count,
            used: self.used,
            captured: self.captured,
            suspends: self.suspends,
            writes: self.writes,
            arguments: self.arguments,
        }
    }

    /// After the last `merge`.
    pub(super) fn settle(&mut self) {
        for (key, parameters) in core::mem::take(&mut self.arguments) {
            if self.used.contains(&key) {
                self.captured.extend(parameters);
            }
        }
    }

    /// The native stack the walk took, which tells how deeply the code really nests.
    pub fn stack_used(&self) -> usize {
        self.stack_before.max(self.stack_outer + self.stack.0.saturating_sub(self.stack.1))
    }

    fn enter_suspends(&mut self, generator: bool, asynchronous: bool) -> (u32, bool) {
        let outer = (self.suspend_count, self.async_generator);
        self.suspend_count = u32::from(generator);
        self.async_generator = generator && asynchronous;
        outer
    }

    fn leave_suspends(&mut self, params: &FormalParameters<'_>, resumable: bool, outer: (u32, bool)) {
        if resumable {
            self.suspends.insert(params.span.start, self.suspend_count);
        }
        (self.suspend_count, self.async_generator) = outer;
    }

    fn push(&mut self, d: &Decls<'a>, kind: LevelKind) {
        self.doubt |= d.1.twice || d.1.always || (self.strict && d.1.strict);
        self.level(self.func, kind, d.0.iter().map(|d| (d.name, d.key)).collect());
    }

    fn level(&mut self, func: u32, kind: LevelKind, names: Names<'a, (&'a str, Key)>) {
        let own = names.get(THIS).map(|&(_, key)| key);
        let this = own.or_else(|| self.levels.last().and_then(|l| l.this));
        self.levels.push(Level { func, kind, names: Arc::new(names), this, captured: false });
    }

    /// Notes a function with a direct `eval` in it.
    fn can_eval(&mut self, params: &FormalParameters<'_>) -> bool {
        let function = params.span.start;
        let Some(&directly) = self.evals.get(&function) else { return false };
        self.eval_fns.insert(function, directly);
        true
    }

    fn reference(&mut self, name: &str) {
        self.look_up(name);
    }

    /// Notes a use of `name`. Gives what it is, with the kind of scope that declares it, when the program does.
    pub(super) fn look_up(&mut self, name: &str) -> Option<(Key, LevelKind)> {
        if matches!(name.len(), 3..=10) {
            self.word(name);
        }
        let mut dynamic = false;
        for l in self.levels.iter().rev() {
            if let Some(&(_, key)) = l.names.get(name) {
                if dynamic || l.func != self.func {
                    self.captured.insert(key);
                }
                self.used.insert(key);
                return Some((key, l.kind));
            }
            if let Some(&(w, key)) = l.names.first()
                && Hidden::is_with(w)
            {
                if l.func != self.func {
                    self.captured.insert(key);
                }
                self.used.insert(key);
                dynamic = true;
            }
        }
        None
    }

    fn capture_eval_context(&mut self) {
        if let Some(key) = self.levels.last().and_then(|l| l.this) {
            self.eval_this.insert(key);
        }
        self.capture_all();
    }

    /// Each level is walked once: a file with `eval` in every function would else pay functions × names.
    fn capture_all(&mut self) {
        for l in self.levels.iter_mut().rev().take_while(|l| !l.captured) {
            l.captured = true;
            for &(_, key) in &*l.names {
                self.captured.insert(key);
                self.used.insert(key);
            }
        }
    }

    fn enter_function(&mut self, d: &Decls<'a>) -> u32 {
        self.funcs += 1;
        let outer = self.func;
        self.func = self.funcs;
        self.push(d, LevelKind::Var);
        outer
    }

    fn leave_function(&mut self, outer: u32) {
        self.levels.pop();
        self.func = outer;
    }

    /// `supers` is what of `super` a method may use.
    fn function(&mut self, f: &'a Function<'a>, self_name: bool, supers: Supers) {
        if self.leave_to_others(f.span, f.generator || f.r#async) {
            self.share(Work::Function(f, self_name, supers));
        } else {
            self.function_here(f, self_name, supers);
        }
    }

    pub(super) fn function_here(&mut self, f: &'a Function<'a>, self_name: bool, supers: Supers) {
        let Some(body) = &f.body else { return };
        let saved = self.strict;
        self.strict = saved || body.directives.iter().any(|d| d.directive.as_str() == "use strict");
        self.directives(&body.directives, Some(&f.params));
        self.name(f.id.as_ref());
        let eval = self.can_eval(&f.params);
        let vars = (eval && !self.strict).then(|| Hidden::eval_vars(self.alloc, &f.params));
        let d = Decls::function(Some(Decls::this_key(f.span)), if self_name { f.id.as_ref() } else { None }, Some(&f.params), &body.statements, !self.strict, vars);
        let outer = self.enter_function(&d);
        let suspends = self.enter_suspends(f.generator, f.r#async);
        if eval {
            self.capture_all();
        }
        let place = self.move_to(Place { supers, resumable: f.generator || f.r#async, ..Place::default() });
        let shared = core::mem::take(&mut self.shared);
        self.params(&f.params);
        self.statements(&body.statements);
        self.move_back(place);
        self.leave_suspends(&f.params, f.generator || f.r#async, suspends);
        let simple = f.params.rest.is_none() && f.params.items.iter().all(|i| i.initializer.is_none() && matches!(i.pattern, BindingPattern::BindingIdentifier(_)));
        let args_key = ARGUMENTS_KEY | (Decls::this_key(f.span) & POSITION_MASK);
        if !self.strict && simple {
            let parameters = d.0.iter().filter(|d| matches!(d.kind, DeclKind::Param(_))).map(|d| d.key);
            if self.used.contains(&args_key) {
                self.captured.extend(parameters);
            } else if self.shared {
                self.arguments.push((args_key, parameters.collect()));
            }
        }
        self.shared |= shared;
        self.leave_function(outer);
        self.strict = saved;
    }

    fn arrow(&mut self, a: &'a ArrowFunctionExpression<'a>) {
        if self.leave_to_others(a.span, a.r#async) {
            self.share(Work::Arrow(a));
        } else {
            self.arrow_here(a);
        }
    }

    pub(super) fn arrow_here(&mut self, a: &'a ArrowFunctionExpression<'a>) {
        let stmts: &'a [Statement<'a>] = match &a.body {
            ArrowFunctionBody::FunctionBody(b) => &b.statements,
            _ => &[],
        };
        let saved = self.strict;
        if let ArrowFunctionBody::FunctionBody(b) = &a.body {
            self.strict = saved || b.directives.iter().any(|d| d.directive.as_str() == "use strict");
            self.directives(&b.directives, Some(&a.params));
        }
        let eval = self.can_eval(&a.params);
        let vars = (eval && !self.strict).then(|| Hidden::eval_vars(self.alloc, &a.params));
        let d = Decls::function(None, None, Some(&a.params), stmts, !self.strict, vars);
        let outer = self.enter_function(&d);
        let suspends = self.enter_suspends(false, a.r#async);
        if eval {
            self.capture_all();
        }
        let place = self.move_to(Place { params: false, breaks: false, continues: false, resumable: a.r#async, statik: self.place.statik && !a.r#async, ..self.place });
        self.params(&a.params);
        match &a.body {
            ArrowFunctionBody::FunctionBody(_) => self.statements(stmts),
            e => {
                if let Some(e) = e.as_expression() {
                    self.expr(e);
                }
            }
        }
        self.move_back(place);
        self.leave_suspends(&a.params, a.r#async, suspends);
        self.leave_function(outer);
        self.strict = saved;
    }

    fn class(&mut self, c: &'a Class<'a>) {
        let saved = self.strict;
        self.strict = true;
        self.class_body(c);
        self.strict = saved;
    }

    fn class_body(&mut self, c: &'a Class<'a>) {
        if let Some(h) = &c.heritage {
            self.expr(&h.expression);
        }
        self.class_parts(c);
        self.push(&Decls::class_scope(c, self.alloc), LevelKind::Var);
        for e in &c.body.body {
            match e {
                ClassElement::MethodDefinition(m) => {
                    if m.computed
                        && let Some(k) = m.key.as_expression()
                    {
                        self.expr(k);
                    } else {
                        self.key(&m.key);
                    }
                    let call = m.kind == MethodDefinitionKind::Constructor && c.heritage.is_some();
                    self.function(&m.value, false, if call { Supers::Call } else { Supers::Property });
                }
                ClassElement::PropertyDefinition(p) if p.computed => {
                    if let Some(k) = p.key.as_expression() {
                        self.expr(k);
                    }
                }
                _ => {}
            }
        }
        for (statik, key) in [(false, Decls::this_key(c.body.span)), (true, Decls::this_key(c.span))] {
            let outer = self.enter_function(&Decls::function(Some(key), None, None, &[], false, None));
            let place = self.move_to(Place { supers: Supers::Property, initializer: true, statik, ..Place::default() });
            for e in &c.body.body {
                match e {
                    ClassElement::PropertyDefinition(p) if p.r#static == statik => {
                        match &p.key {
                            PropertyKey::PrivateIdentifier(id) => self.reference(Hidden::private(self.alloc, id)),
                            _ if p.computed => self.reference(Hidden::field_key(self.alloc, p.span)),
                            key => self.key(key),
                        }
                        if let Some(v) = &p.value {
                            self.expr(v);
                        }
                    }
                    ClassElement::StaticBlock(b) if statik => self.scoped_as(LevelKind::Var, &Decls::static_block(&b.body), |r| r.statements(&b.body)),
                    _ => {}
                }
            }
            self.move_back(place);
            self.leave_function(outer);
        }
        self.levels.pop();
    }

    fn private_reference(&mut self, id: &PrivateIdentifier<'_>) {
        let name = format!("#{}", id.name.as_str());
        self.doubt |= self.look_up(&name).is_none();
    }

    fn params(&mut self, p: &'a FormalParameters<'a>) {
        self.place.params = true;
        for i in &p.items {
            if let Some(e) = &i.initializer {
                self.expr(e);
            }
            self.pattern(&i.pattern);
        }
        if let Some(r) = &p.rest {
            self.pattern(&r.rest.argument);
        }
        self.place.params = false;
    }

    fn pattern(&mut self, p: &'a BindingPattern<'a>) {
        match p {
            BindingPattern::BindingIdentifier(_) => {}
            BindingPattern::ObjectPattern(o) => {
                for b in &o.properties {
                    if b.computed
                        && let Some(k) = b.key.as_expression()
                    {
                        self.expr(k);
                    } else {
                        self.key(&b.key);
                    }
                    self.pattern(&b.value);
                }
                if let Some(r) = &o.rest {
                    self.pattern(&r.argument);
                }
            }
            BindingPattern::ArrayPattern(a) => {
                a.elements.iter().flatten().for_each(|e| self.pattern(e));
                if let Some(r) = &a.rest {
                    self.pattern(&r.argument);
                }
            }
            BindingPattern::AssignmentPattern(a) => {
                self.pattern(&a.left);
                self.expr(&a.right);
            }
        }
    }

    fn target(&mut self, t: &'a AssignmentTarget<'a>) {
        match t {
            AssignmentTarget::ArrayAssignmentTarget(a) => {
                for e in a.elements.iter().flatten() {
                    self.maybe_default(e);
                }
                if let Some(r) = &a.rest {
                    self.target(&r.target);
                }
            }
            AssignmentTarget::ObjectAssignmentTarget(o) => {
                for p in &o.properties {
                    match p {
                        AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(i) => {
                            self.assigned(i.binding.name.as_str());
                            if let Some(e) = &i.init {
                                self.expr(e);
                            }
                        }
                        AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) => {
                            if p.computed
                                && let Some(k) = p.name.as_expression()
                            {
                                self.expr(k);
                            } else {
                                self.key(&p.name);
                            }
                            self.maybe_default(&p.binding);
                        }
                    }
                }
                if let Some(r) = &o.rest {
                    self.target(&r.target);
                }
            }
            t => {
                if let Some(s) = t.as_simple_assignment_target() {
                    self.simple_target(s);
                }
            }
        }
    }

    fn maybe_default(&mut self, e: &'a AssignmentTargetMaybeDefault<'a>) {
        match e {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(d) => {
                self.target(&d.binding);
                self.expr(&d.init);
            }
            t => {
                if let Some(t) = t.as_assignment_target() {
                    self.target(t);
                }
            }
        }
    }

    fn argument(&mut self, a: &'a Argument<'a>) {
        match a {
            Argument::SpreadElement(s) => self.expr(&s.argument),
            a => {
                if let Some(e) = a.as_expression() {
                    self.expr(e);
                }
            }
        }
    }

    fn chain(&mut self, c: &'a ChainElement<'a>) {
        match c {
            ChainElement::CallExpression(call) => {
                self.callee(&call.callee);
                call.arguments.iter().for_each(|a| self.argument(a));
            }
            c => {
                if let Some(m) = c.as_member_expression() {
                    match m {
                        MemberExpression::StaticMemberExpression(m) => self.expr(&m.object),
                        MemberExpression::ComputedMemberExpression(m) => {
                            self.expr(&m.object);
                            self.expr(&m.expression);
                        }
                        MemberExpression::PrivateFieldExpression(m) => {
                            self.private_reference(&m.field);
                            self.expr(&m.object);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn statements(&mut self, stmts: &'a [Statement<'a>]) {
        self.disposes(Using::in_list(stmts));
        if self.may_split(stmts) {
            self.split(stmts);
            return;
        }
        self.statements_here(stmts);
    }

    /// The wait at the end of a block with `await using`.
    fn disposes(&mut self, using: Using) {
        if using == Using::Await {
            self.suspends_here();
            self.suspend_count += 1;
        }
    }

    pub(super) fn statements_here(&mut self, stmts: &'a [Statement<'a>]) {
        for s in stmts {
            self.statement(s);
        }
    }

    fn scoped(&mut self, d: &Decls<'a>, f: impl FnOnce(&mut Self)) {
        self.scoped_as(LevelKind::Block, d, f);
    }

    fn scoped_as(&mut self, kind: LevelKind, d: &Decls<'a>, f: impl FnOnce(&mut Self)) {
        self.push(d, kind);
        f(self);
        self.levels.pop();
    }

    fn clause(&mut self, s: &'a Statement<'a>) {
        if matches!(s, Statement::FunctionDeclaration(_)) {
            self.doubt |= self.strict;
            let one = core::slice::from_ref(s);
            self.scoped(&Decls::block([one]), |r| r.statements(one));
        } else {
            self.statement(s);
        }
    }

    pub(super) fn statement(&mut self, s: &'a Statement<'a>) {
        self.stack.1 = self.stack.1.min(stack_address());
        match s {
            Statement::ExpressionStatement(e) => self.expr(&e.expression),
            Statement::VariableDeclaration(d) => self.declaration(d),
            Statement::FunctionDeclaration(f) => {
                if !self.strict
                    && let Some(key) = Decls::annexb_key(f)
                {
                    self.used.insert(key);
                }
                self.function(f, false, Supers::None);
            }
            Statement::ClassDeclaration(c) => self.class(c),
            Statement::ExportDeclaration(e) => match &e.declaration {
                Declaration::VariableDeclaration(v) => self.declaration(v),
                Declaration::FunctionDeclaration(f) => self.function(f, false, Supers::None),
                Declaration::ClassDeclaration(c) => self.class(c),
                _ => {}
            },
            Statement::ExportDefaultDeclaration(e) => match &e.declaration {
                ExportDefaultDeclarationKind::FunctionDeclaration(f) => self.function(f, false, Supers::None),
                ExportDefaultDeclarationKind::ClassDeclaration(c) => self.class(c),
                other => {
                    if let Some(x) = other.as_expression() {
                        self.expr(x);
                    }
                }
            },
            Statement::BlockStatement(b) => self.scoped(&Decls::block([b.body.as_slice()]), |r| r.statements(&b.body)),
            Statement::IfStatement(i) => {
                self.expr(&i.test);
                self.clause(&i.consequent);
                if let Some(a) = &i.alternate {
                    self.clause(a);
                }
            }
            Statement::WhileStatement(w) => {
                self.expr(&w.test);
                self.body(&w.body);
            }
            Statement::DoWhileStatement(w) => {
                self.body(&w.body);
                self.expr(&w.test);
            }
            Statement::ForStatement(f) => self.scoped(&Decls::for_init(f.init.as_ref()), |r| {
                r.disposes(Using::in_init(f.init.as_ref()));
                match &f.init {
                    Some(ForStatementInit::VariableDeclaration(d)) => r.declaration(d),
                    Some(init) => {
                        if let Some(e) = init.as_expression() {
                            r.expr(e);
                        }
                    }
                    None => {}
                }
                f.test.iter().chain(&f.update).for_each(|e| r.expr(e));
                r.body(&f.body);
            }),
            Statement::ForInStatement(f) => self.for_each(&f.left, &f.right, &f.body),
            Statement::ForOfStatement(f) => {
                if f.r#await {
                    self.suspends_here();
                    self.suspend_count += 2;
                }
                self.for_each(&f.left, &f.right, &f.body);
            }
            Statement::WithStatement(w) => {
                self.doubt |= self.strict || matches!(w.body, Statement::FunctionDeclaration(_));
                self.expr(&w.object);
                let hidden = Hidden::with(self.alloc, w.span);
                self.scoped(&Decls::with_scope(hidden, w.span), |r| r.statement(&w.body));
            }
            Statement::LabeledStatement(l) => self.labeled(l),
            Statement::BreakStatement(b) => self.jump(b.label.as_ref(), false),
            Statement::ContinueStatement(c) => self.jump(c.label.as_ref(), true),
            Statement::SwitchStatement(sw) => {
                self.expr(&sw.discriminant);
                self.scoped(&Decls::block(sw.cases.iter().map(|c| c.consequent.as_slice())), |r| {
                    let breaks = core::mem::replace(&mut r.place.breaks, true);
                    for c in &sw.cases {
                        if let Some(t) = &c.test {
                            r.expr(t);
                        }
                        r.statements(&c.consequent);
                    }
                    r.place.breaks = breaks;
                });
            }
            Statement::ReturnStatement(r) => {
                if let Some(e) = &r.argument {
                    self.suspend_count += u32::from(self.async_generator);
                    self.expr(e);
                }
            }
            Statement::ThrowStatement(t) => self.expr(&t.argument),
            Statement::TryStatement(t) => {
                self.scoped(&Decls::block([t.block.body.as_slice()]), |r| r.statements(&t.block.body));
                if let Some(c) = &t.handler {
                    let simple = matches!(&c.param, Some(p) if matches!(p.pattern, BindingPattern::BindingIdentifier(_)));
                    let caught = Decls::catch_param(c);
                    self.scoped_as(if simple { LevelKind::Catch } else { LevelKind::Block }, &caught, |r| {
                        if let Some(p) = &c.param {
                            r.pattern(&p.pattern);
                        }
                        let d = Decls::block([c.body.body.as_slice()]);
                        r.doubt |= caught.0.iter().any(|c| d.0.get(c.name).is_some());
                        r.scoped(&d, |r| r.statements(&c.body.body));
                    });
                }
                if let Some(f) = &t.finalizer {
                    self.scoped(&Decls::block([f.body.as_slice()]), |r| r.statements(&f.body));
                }
            }
            _ => {}
        }
    }

    fn for_each(&mut self, left: &'a ForStatementLeft<'a>, right: &'a Expression<'a>, body: &'a Statement<'a>) {
        self.expr(right);
        self.disposes(Using::in_head(left));
        self.scoped(&Decls::for_head(left), |r| {
            match left {
                ForStatementLeft::VariableDeclaration(d) => {
                    r.doubt |= d.declarations.iter().any(|v| v.init.is_some());
                    r.declaration(d);
                }
                t => {
                    if let Some(t) = t.as_assignment_target() {
                        r.target(t);
                    }
                }
            }
            r.body(body);
        });
    }

    fn declaration(&mut self, d: &'a VariableDeclaration<'a>) {
        self.variables(d);
        for v in &d.declarations {
            self.pattern(&v.id);
            if let Some(e) = &v.init {
                self.expr(e);
            }
        }
    }

    fn simple_target(&mut self, t: &'a SimpleAssignmentTarget<'a>) {
        match t {
            SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => self.assigned(id.name.as_str()),
            t => match t.as_member_expression() {
                Some(MemberExpression::StaticMemberExpression(m)) => self.expr(&m.object),
                Some(MemberExpression::ComputedMemberExpression(m)) => {
                    self.expr(&m.object);
                    self.expr(&m.expression);
                }
                Some(MemberExpression::PrivateFieldExpression(m)) => {
                    self.private_reference(&m.field);
                    self.expr(&m.object);
                }
                None => {}
            },
        }
    }

    #[expect(clippy::too_many_lines, reason = "one arm per expression kind")]
    pub(super) fn expr(&mut self, e: &'a Expression<'a>) {
        self.stack.1 = self.stack.1.min(stack_address());
        match e {
            Expression::Identifier(id) => self.reference(id.name.as_str()),
            Expression::ThisExpression(_) => self.reference(THIS),
            Expression::Super(_) => {
                self.doubt |= self.place.supers == Supers::None;
                self.reference(THIS);
            }
            Expression::StringLiteral(s) => self.string(s),
            Expression::NumericLiteral(n) => self.number(n),
            Expression::FunctionExpression(f) => self.function(f, true, Supers::None),
            Expression::ArrowFunctionExpression(a) => self.arrow(a),
            Expression::ClassExpression(c) => self.class(c),
            Expression::NewExpression(n) => {
                self.doubt |= matches!(n.callee, Expression::Super(_));
                self.expr(&n.callee);
                n.arguments.iter().for_each(|a| self.argument(a));
            }
            Expression::ParenthesizedExpression(p) => self.expr(&p.expression),
            Expression::UnaryExpression(u) => {
                if u.operator == UnaryOperator::Delete {
                    self.deleted(&u.argument);
                }
                self.expr(&u.argument);
            }
            Expression::BinaryExpression(b) => {
                self.expr(&b.left);
                self.expr(&b.right);
            }
            Expression::LogicalExpression(b) => {
                self.expr(&b.left);
                self.expr(&b.right);
            }
            Expression::ConditionalExpression(c) => {
                self.expr(&c.test);
                self.expr(&c.consequent);
                self.expr(&c.alternate);
            }
            Expression::SequenceExpression(s) => s.expressions.iter().for_each(|e| self.expr(e)),
            Expression::TemplateLiteral(t) => t.expressions.iter().for_each(|e| self.expr(e)),
            Expression::AssignmentExpression(a) => {
                self.target(&a.left);
                self.expr(&a.right);
            }
            Expression::ChainExpression(c) => self.chain(&c.expression),
            Expression::NewTarget(_) => self.reference(NEW_TARGET),
            Expression::ImportExpression(i) => {
                self.expr(&i.source);
                if let Some(o) = &i.options {
                    self.expr(o);
                }
            }
            Expression::TaggedTemplateExpression(t) => {
                self.expr(&t.tag);
                t.quasi.expressions.iter().for_each(|e| self.expr(e));
            }
            Expression::YieldExpression(y) => {
                self.suspends_here();
                self.suspend_count += if y.delegate && self.async_generator { 4 } else { 1 };
                if let Some(a) = &y.argument {
                    self.expr(a);
                }
            }
            Expression::AwaitExpression(a) => {
                self.suspends_here();
                self.suspend_count += 1;
                self.expr(&a.argument);
            }
            Expression::UpdateExpression(u) => self.simple_target(&u.argument),
            Expression::CallExpression(c) => {
                if !c.optional && c.callee.is_specific_id("eval") {
                    self.capture_eval_context();
                }
                self.callee(&c.callee);
                c.arguments.iter().for_each(|a| self.argument(a));
            }
            Expression::StaticMemberExpression(m) => self.expr(&m.object),
            Expression::PrivateFieldExpression(m) => {
                self.private_reference(&m.field);
                self.expr(&m.object);
            }
            Expression::PrivateInExpression(p) => {
                self.private_reference(&p.left);
                self.expr(&p.right);
            }
            Expression::ComputedMemberExpression(m) => {
                self.expr(&m.object);
                self.expr(&m.expression);
            }
            Expression::ObjectExpression(o) => {
                let mut prototype = false;
                for p in &o.properties {
                    match p {
                        ObjectPropertyKind::ObjectProperty(p) => {
                            if let Some(k) = p.key.as_expression() {
                                self.expr(k);
                            }
                            let method = p.method || p.kind != PropertyKind::Init;
                            if !method && early::is_prototype(&p.key) {
                                self.doubt |= prototype;
                                prototype = true;
                            }
                            match &p.value {
                                Expression::FunctionExpression(f) if method => self.function(f, true, Supers::Property),
                                value => self.expr(value),
                            }
                        }
                        ObjectPropertyKind::SpreadProperty(s) => self.expr(&s.argument),
                    }
                }
            }
            Expression::ArrayExpression(a) => {
                for el in &a.elements {
                    match el {
                        ArrayExpressionElement::SpreadElement(s) => self.expr(&s.argument),
                        el => {
                            if let Some(e) = el.as_expression() {
                                self.expr(e);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
