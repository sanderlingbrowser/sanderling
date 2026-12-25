//! Lexical environments.

use super::object::JsObject;
use crate::{Collect, Mutation, ScopeLocal, ValueCell};
use crate::{SmallStr, Value};
use alloc::boxed::Box;
use alloc::vec::Vec;

pub type JsEnv<'scope> = ScopeLocal<'scope, Env<'scope>>;

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub struct Env<'scope> {
    slots: EnvSlots<'scope>,
    pub parent: Option<JsEnv<'scope>>,
    #[collect(require_static)]
    pub shape: Option<ShapeId>,
    pub extension: Option<JsObject<'scope>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShapeId(pub u32);

const INLINE_SLOTS: usize = 4;

#[derive(Debug, Collect)]
#[collect(no_drop)]
#[repr(C, u8)]
enum EnvSlots<'scope> {
    Inline { len: u8, cells: [ValueCell<'scope>; INLINE_SLOTS] },
    Boxed(Box<[ValueCell<'scope>]>),
}

impl<'scope> EnvSlots<'scope> {
    fn new(n: usize, mut init: impl FnMut(usize) -> Value<'scope>) -> Self {
        match u8::try_from(n) {
            Ok(len) if n <= INLINE_SLOTS => Self::Inline { len, cells: core::array::from_fn(|i| ValueCell::new(if i < n { init(i) } else { Value::Undefined })) },
            _ => Self::Boxed((0..n).map(|i| ValueCell::new(init(i))).collect()),
        }
    }

    #[inline]
    fn cells(&self) -> &[ValueCell<'scope>] {
        match self {
            Self::Inline { len, cells } => &cells[..usize::from(*len)],
            Self::Boxed(b) => b,
        }
    }
}

#[derive(Debug, Default)]
pub struct ContextShape {
    pub kind: ContextKind,
    pub names: Box<[ContextName]>,
}

#[derive(Debug)]
pub struct ContextName {
    pub name: SmallStr,
    pub constant: bool,
    pub lexical: bool,
    pub parameter: Option<u16>,
    pub function_name: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContextKind {
    #[default]
    Function,
    Block,
    Catch,
    With,
    Script,
    Eval,
    Module,
}

impl ContextShape {
    pub fn slot(&self, name: &str) -> Option<(usize, &ContextName)> {
        self.names.iter().enumerate().find(|(_, n)| *n.name == *name)
    }
}

impl<'scope> Env<'scope> {
    pub(crate) const INLINE_SLOTS: usize = INLINE_SLOTS;
    pub(crate) const SLOTS_OFFSET: usize = core::mem::offset_of!(Env<'static>, slots);
    pub(crate) const PARENT_OFFSET: usize = core::mem::offset_of!(Env<'static>, parent);

    pub fn new(slots: Vec<Value<'scope>>, parent: Option<JsEnv<'scope>>) -> Self {
        let n = slots.len();
        let mut values = slots.into_iter();
        Self { slots: EnvSlots::new(n, |_| values.next().unwrap_or_default()), parent, shape: None, extension: None }
    }

    pub fn context(n: usize, init: Value<'scope>, parent: Option<JsEnv<'scope>>, shape: Option<ShapeId>, extension: Option<JsObject<'scope>>) -> Self {
        Self { slots: EnvSlots::new(n, |_| init), parent, shape, extension }
    }

    pub fn len(&self) -> usize {
        self.slots.cells().len()
    }

    /// Whether the variables are in the context's own memory.
    pub(crate) fn is_inline(&self) -> bool {
        matches!(self.slots, EnvSlots::Inline { .. })
    }

    pub fn is_empty(&self) -> bool {
        self.slots.cells().is_empty()
    }

    pub fn alloc(self, mc: &Mutation<'scope>) -> JsEnv<'scope> {
        mc.alloc(self)
    }

    #[inline]
    pub fn load(&self, i: usize) -> Value<'scope> {
        self.slots.cells()[i].get()
    }

    /// Where the value of slot `i` is.
    pub fn place(&self, i: usize) -> *const () {
        core::ptr::from_ref(&self.slots.cells()[i]).cast()
    }

    pub fn values(&self) -> Vec<Value<'scope>> {
        self.slots.cells().iter().map(ValueCell::get).collect()
    }

    #[inline]
    pub fn set(env: JsEnv<'scope>, mc: &Mutation<'scope>, i: usize, v: Value<'scope>) {
        env.get().slots.cells()[i].set(mc, v);
    }
}
