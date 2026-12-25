//! Coroutines, promise reactions and jobs.

use super::env::JsEnv;
use super::object::JsObject;
use crate::Value;
use crate::{Collect, ScopeLocal};
use alloc::boxed::Box;
use alloc::vec::Vec;

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub struct Suspended<'scope> {
    pub closure: Value<'scope>,
    pub params: Vec<Value<'scope>>,
    pub regs: Vec<Value<'scope>>,
    pub context: Option<JsEnv<'scope>>,
    pub continuation: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum CoroutineState {
    Suspended,
    Running,
    Completed,
}

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub struct Coroutine<'scope> {
    pub state: CoroutineState,
    pub frame: Suspended<'scope>,
    pub mode: crate::Resume,
    pub input: Value<'scope>,
    pub waiting: Waiting<'scope>,
    pub settlement: Settlement<'scope>,
    pub promise: Option<JsObject<'scope>>,
    pub requests: Option<alloc::collections::VecDeque<Request<'scope>>>,
}

impl<'scope> Coroutine<'scope> {
    pub fn new(closure: Value<'scope>, promise: Option<JsObject<'scope>>, async_generator: bool) -> Self {
        Self {
            state: CoroutineState::Running,
            frame: Suspended { closure, params: Vec::new(), regs: Vec::new(), context: None, continuation: 0 },
            mode: crate::Resume::Next,
            input: Value::Undefined,
            waiting: Waiting::Nothing,
            settlement: Settlement::Nothing,
            promise,
            requests: async_generator.then(alloc::collections::VecDeque::new),
        }
    }
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub enum Waiting<'scope> {
    Nothing,
    Await(Value<'scope>),
    Yield(Value<'scope>),
    Return,
    Rethrow,
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub enum Settlement<'scope> {
    Nothing,
    Resolved(Value<'scope>),
    Rejected(Value<'scope>),
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct Request<'scope> {
    pub mode: crate::Resume,
    pub value: Value<'scope>,
    pub promise: JsObject<'scope>,
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub enum Settled<'scope> {
    Pending,
    Fulfilled(Value<'scope>),
    Rejected(Value<'scope>),
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub enum Reaction<'scope> {
    Then {
        on_fulfilled: Value<'scope>,
        on_rejected: Value<'scope>,
        capability: Option<Capability<'scope>>,
    },
    Await {
        coroutine: JsObject<'scope>,
    },
    Host {
        hook: HostHook<'scope>,
    },
    /// The body of module `module` is an async function: goes on with the modules that wait for it.
    Module {
        module: u32,
    },
}

pub struct HostReaction(pub Box<HostReactionFn>);

pub type HostReactionFn = dyn for<'g, 'x> FnOnce(&mut crate::Scope<'g, 'x>, Value<'g>, bool) -> Result<(), crate::Error> + Send + Sync;

impl HostReaction {
    pub fn new(f: impl for<'g, 'x> FnOnce(&mut crate::Scope<'g, 'x>, Value<'g>, bool) -> Result<(), crate::Error> + Send + Sync + 'static) -> Self {
        Self(Box::new(f))
    }
}

impl core::fmt::Debug for HostReaction {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("HostReaction")
    }
}

pub type HostHook<'scope> = ScopeLocal<'scope, crate::Static<j8lockfree::AtomicRefCell<Option<HostReaction>>>>;

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct Capability<'scope> {
    pub promise: Value<'scope>,
    pub resolve: Value<'scope>,
    pub reject: Value<'scope>,
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub enum Job<'scope> {
    Reaction {
        reaction: Reaction<'scope>,
        value: Value<'scope>,
        rejected: bool,
    },
    Thenable {
        promise: JsObject<'scope>,
        thenable: Value<'scope>,
        then: Value<'scope>,
    },
    Import {
        #[collect(require_static)]
        module: u32,
        promise: JsObject<'scope>,
    },
    Cleanup {
        registry: JsObject<'scope>,
        held: Value<'scope>,
    },
}
