//! Properties.

use super::object::JsObject;
use crate::Value;
use crate::{Collect, Mutation};

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub enum Slot<'scope> {
    Data(Value<'scope>),
    Accessor { get: Option<JsObject<'scope>>, set: Option<JsObject<'scope>> },
}

#[derive(Clone, Copy, Debug, Collect)]
pub struct Accessor<'scope> {
    pub get: Option<JsObject<'scope>>,
    pub set: Option<JsObject<'scope>>,
}

impl<'scope> Slot<'scope> {
    pub fn encode(self, mc: &Mutation<'scope>) -> Value<'scope> {
        match self {
            Slot::Data(v) => v,
            Slot::Accessor { get, set } => Value::accessor(mc.alloc(Accessor { get, set })),
        }
    }

    pub fn decode(v: Value<'scope>) -> Self {
        match v.as_accessor() {
            Some(a) => Slot::Accessor { get: a.get().get, set: a.get().set },
            None => Slot::Data(v),
        }
    }
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct Property<'scope> {
    pub slot: Slot<'scope>,
    pub enumerable: bool,
    pub writable: bool,
    pub configurable: bool,
}

impl<'scope> Property<'scope> {
    pub fn data(v: Value<'scope>) -> Self {
        Self { slot: Slot::Data(v), enumerable: true, writable: true, configurable: true }
    }

    pub fn hidden(v: Value<'scope>) -> Self {
        Self { enumerable: false, ..Self::data(v) }
    }

    pub fn value(&self) -> Option<Value<'scope>> {
        match self.slot {
            Slot::Data(v) => Some(v),
            Slot::Accessor { .. } => None,
        }
    }
}
