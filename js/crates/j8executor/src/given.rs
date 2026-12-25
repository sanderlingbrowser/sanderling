//! Functions that only give a variable or a property, as the getters are that a bundler makes for what a file exports. They need no frame.

use j8bytecode::{Insn, Op};
use j8framework::{JsObject, Scope, Value, ValueKind};

use crate::ic::Ic;
use crate::machine::{Gives, Hint};
use crate::{Executor, Loaded};

/// What a function without arguments returns, if that is all it does.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Given {
    from: From,
    /// The instruction that reads a property of that, if one does.
    property: Option<u16>,
}

#[derive(Clone, Copy, Debug)]
enum From {
    This,
    /// Slot `slot` of the context so many steps `up` from the closure's.
    Context { up: u16, slot: u16 },
}

/// What a register holds while the instructions are followed.
#[derive(Clone, Copy)]
enum Held {
    Callee,
    Context(u16),
    Given(Given),
}

impl Given {
    /// The most instructions to look at.
    const MOST: usize = 12;

    pub(crate) fn of(insns: &[Insn]) -> Option<Self> {
        let mut held = [None; 8];
        held[0] = Some(Held::Callee);
        held[1] = Some(Held::Given(Self { from: From::This, property: None }));
        for (pc, w) in insns.iter().enumerate().take(Self::MOST) {
            let [d, x] = [w.d(), w.a()].map(usize::from);
            let new = match (w.op()?, held.get(x).copied().flatten()) {
                (Op::Mov, of) => of?,
                (Op::ContextOf, Some(Held::Callee)) => Held::Context(0),
                (Op::ContextUp, Some(Held::Context(up))) => Held::Context(up.checked_add(w.b())?),
                (Op::LoadContext, Some(Held::Context(up))) => Held::Given(Self { from: From::Context { up, slot: w.b() }, property: None }),
                (Op::GetNamed, Some(Held::Given(Self { from, property: None }))) => Held::Given(Self { from, property: Some(u16::try_from(pc).ok()?) }),
                // What it is for is looked at whenever a value is given.
                (Op::CheckHole, _) if matches!(held.get(d), Some(Some(Held::Given(_)))) => continue,
                (Op::Return, Some(Held::Given(given))) => return Some(given),
                _ => return None,
            };
            *held.get_mut(d)? = Some(new);
        }
        None
    }
}

impl Executor<'_> {
    /// What `getter` returns for `this`, if it did run before, only gives something and need do nothing else for that.
    #[inline]
    pub(crate) fn given<'scope>(&self, a: &Scope<'scope, '_>, getter: JsObject<'scope>, this: JsObject<'scope>) -> Option<Value<'scope>> {
        let closure = getter.closure()?;
        let loaded: &Loaded = self.code(&closure);
        let prepared = loaded.prepared.get()?;
        let given = (*prepared.given.get_or_init(|| Given::of(&loaded.body().code.get()?.insns)))?;
        let from = match given.from {
            From::This => this.into(),
            From::Context { up, slot } => {
                let mut context = closure.env?;
                for _ in 0..up {
                    context = context.parent?;
                }
                context.load(Self::env_index(slot))
            }
        };
        let value = match given.property {
            None => from,
            Some(pc) => {
                let (of, ic) = (from.as_object()?, prepared.property_ic(usize::from(pc)));
                match ic.get(of) {
                    Some(v) => v,
                    // Classes that extend the one with the getter have other shapes.
                    None => {
                        let pc = usize::from(pc);
                        let name = prepared.property_name(self, pc, Self::name_at(loaded, usize::from(loaded.bytecode().insns.get(pc)?.b())));
                        self.lookups.find(a, ic, of, name)?.value()?
                    }
                }
            }
        };
        (!matches!(value.kind(), ValueKind::Uninit)).then_some(value)
    }

    /// `ic` found `getter` for `this`, which only gives something: from now on machine code does that itself, or asks for it before it calls.
    pub(crate) fn note_given(&self, ic: &Ic, getter: JsObject<'_>, this: JsObject<'_>) {
        let known = || {
            let code = getter.closure()?.code?;
            // SAFETY: the closure keeps it.
            let prepared = unsafe { code.get::<Loaded>() }.prepared.get()?;
            let Given { from, property } = (*prepared.given.get()?)?;
            let gives = match (from, property) {
                (From::Context { up, slot }, None) => Gives::Context { up: u8::try_from(up).ok()?, slot: u16::try_from(Self::env_index(slot)).ok()? },
                (From::This, Some(pc)) => {
                    let inner = prepared.property_ic(usize::from(pc));
                    match inner.hint() {
                        Hint::Found { above: 0, slot, bare: false } if inner.is_for(this) => Gives::Own { slot: u16::try_from(slot).ok()? },
                        _ => return None,
                    }
                }
                _ => return None,
            };
            Some((code, gives))
        };
        ic.note_given(known());
    }
}
