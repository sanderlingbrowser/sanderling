//! The state of built-in iterators and iterator helpers.

use super::primitive::JsString;
use crate::Collect;
use crate::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum IterKind {
    Values,
    Keys,
    Entries,
}

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub enum IteratorState<'scope> {
    Array { target: Option<Value<'scope>>, index: usize, kind: IterKind },
    String { s: JsString<'scope>, pos: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum HelperKind {
    Map,
    Filter,
    Take,
    Drop,
    FlatMap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum HelperState {
    Start,
    Suspended,
    Running,
    Done,
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct IteratorHelper<'scope> {
    pub kind: HelperKind,
    pub state: HelperState,
    pub underlying: crate::IterRecord<'scope>,
    pub f: Value<'scope>,
    pub remaining: f64,
    pub counter: f64,
    pub inner: Option<crate::IterRecord<'scope>>,
}
