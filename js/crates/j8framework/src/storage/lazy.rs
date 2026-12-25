use crate::{JsObject, JsStr, Mutation, ObjectData, Property, ScriptInfo, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Lazy {
    FunctionName,
    /// The object a function gives to what `new` makes with it. Most functions are never used so.
    Prototype,
}

impl Lazy {
    const ALL: [Self; 2] = [Self::FunctionName, Self::Prototype];

    pub fn possible(name: &str) -> bool {
        Self::ALL.iter().any(|k| k.key() == name)
    }

    const fn key(self) -> &'static str {
        match self {
            Self::FunctionName => "name",
            Self::Prototype => "prototype",
        }
    }

    pub fn resolve<'scope>(self, holder: JsObject<'scope>, mc: &Mutation<'scope>) -> Value<'scope> {
        let Some(info) = holder.closure().and_then(|c| c.code).map(|c| unsafe { c.info() }) else { return Value::Undefined };
        match self {
            Self::FunctionName => Value::String(JsStr::alloc(mc, &info.name)),
            Self::Prototype => {
                // SAFETY: a function with this has a script, which is there for as long as the function.
                let script = info.script().map(|s| unsafe { s.get::<ScriptInfo<'scope>>() });
                let made = ObjectData::ordinary(mc, script.and_then(|s| s.object_proto.get()), 0);
                made.set_owner(holder.owner());
                made.define(mc, "constructor", Property::hidden(holder.into()));
                Value::Object(made)
            }
        }
    }
}

impl From<Lazy> for u64 {
    fn from(l: Lazy) -> Self {
        l as Self
    }
}

impl TryFrom<u64> for Lazy {
    type Error = u64;

    fn try_from(n: u64) -> Result<Self, u64> {
        usize::try_from(n).ok().and_then(|i| Self::ALL.get(i)).copied().ok_or(n)
    }
}
