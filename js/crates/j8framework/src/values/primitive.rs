//! Heap primitives and regular expressions.

use crate::{Collect, ScopeLocal};
use alloc::boxed::Box;

pub type JsString<'scope> = ScopeLocal<'scope, crate::JsStr<'scope>>;

#[derive(Debug, Collect)]
#[collect(require_static)]
pub struct SymbolData {
    pub description: Option<Box<str>>,
    pub private: bool,
}

pub type JsSymbol<'scope> = ScopeLocal<'scope, SymbolData>;

/// A BigInt and what the heap counts for its digits.
#[derive(Debug, Collect)]
#[collect(require_static)]
pub struct BigIntData(pub num_bigint::BigInt, #[expect(dead_code, reason = "held for what dropping it gives back")] pub(crate) Option<crate::ExternalCharge>);

pub type JsBigInt<'scope> = ScopeLocal<'scope, BigIntData>;

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct RegExpData<'scope> {
    pub source: JsString<'scope>,
    pub flags: JsString<'scope>,
    pub compiled: ScopeLocal<'scope, crate::Static<Box<dyn core::any::Any + Send + Sync>>>,
    pub legacy: bool,
}
