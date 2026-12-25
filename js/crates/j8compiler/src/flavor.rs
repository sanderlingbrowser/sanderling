//! What kind of function is being compiled.

use j8bytecode::FunctionKind;
use oxc_ast::ast::{Class, Directive, Expression, Function as AstFunction, Statement};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Normal,
    Arrow,
    Method,
    Getter,
    Setter,
    Constructor {
        derived: bool,
    },
    Initializer {
        statik: bool,
    },
}

#[derive(Clone, Copy, Default)]
pub struct Flavor {
    pub kind: Kind,
    pub generator: bool,
    pub asynchronous: bool,
    pub strict: bool,
    pub statik: bool,
}

impl From<(&AstFunction<'_>, Kind)> for Flavor {
    fn from((f, kind): (&AstFunction<'_>, Kind)) -> Self {
        let strict = f.body.as_ref().is_some_and(|b| Self::use_strict(&b.directives));
        Self { kind, generator: f.generator, asynchronous: f.r#async, strict, statik: false }
    }
}

impl From<Kind> for Flavor {
    fn from(kind: Kind) -> Self {
        Self { kind, ..Self::default() }
    }
}

impl Flavor {
    pub fn use_strict(directives: &[Directive<'_>]) -> bool {
        directives.iter().any(|d| d.directive.as_str() == "use strict")
    }

    pub fn v8_kind(self, default: bool) -> FunctionKind {
        let (g, a, s) = (self.generator, self.asynchronous, self.statik);
        match self.kind {
            Kind::Arrow if a => FunctionKind::AsyncArrowFunction,
            Kind::Arrow => FunctionKind::ArrowFunction,
            Kind::Getter if s => FunctionKind::StaticGetterFunction,
            Kind::Getter => FunctionKind::GetterFunction,
            Kind::Setter if s => FunctionKind::StaticSetterFunction,
            Kind::Setter => FunctionKind::SetterFunction,
            Kind::Constructor { derived: false } if default => FunctionKind::DefaultBaseConstructor,
            Kind::Constructor { derived: true } if default => FunctionKind::DefaultDerivedConstructor,
            Kind::Constructor { derived: false } => FunctionKind::BaseConstructor,
            Kind::Constructor { derived: true } => FunctionKind::DerivedConstructor,
            Kind::Initializer { statik: false } => FunctionKind::ClassMembersInitializerFunction,
            Kind::Initializer { statik: true } => FunctionKind::ClassStaticInitializerFunction,
            Kind::Method => match (g, a, s) {
                (true, true, false) => FunctionKind::AsyncConciseGeneratorMethod,
                (true, true, true) => FunctionKind::StaticAsyncConciseGeneratorMethod,
                (true, false, false) => FunctionKind::ConciseGeneratorMethod,
                (true, false, true) => FunctionKind::StaticConciseGeneratorMethod,
                (false, true, false) => FunctionKind::AsyncConciseMethod,
                (false, true, true) => FunctionKind::StaticAsyncConciseMethod,
                (false, false, false) => FunctionKind::ConciseMethod,
                (false, false, true) => FunctionKind::StaticConciseMethod,
            },
            Kind::Normal => match (g, a) {
                (true, true) => FunctionKind::AsyncGeneratorFunction,
                (true, false) => FunctionKind::GeneratorFunction,
                (false, true) => FunctionKind::AsyncFunction,
                (false, false) => FunctionKind::NormalFunction,
            },
        }
    }
}

#[derive(Clone, Copy)]
pub enum Body<'a> {
    Statements(&'a [Statement<'a>]),
    Expression(&'a Expression<'a>),
    Fields { class: &'a Class<'a>, statik: bool },
    DefaultConstructor { derived: bool },
}
