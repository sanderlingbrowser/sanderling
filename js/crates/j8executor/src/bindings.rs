//! Where the imports of modules are, for machine code: the modules' tables hold them behind some checks.

use alloc::boxed::Box;
use core::cell::Cell;

use j8framework::{Env, ResolvedBinding, Scope, Value, ValueKind};

use crate::ExecutionData;
use crate::lookups::spread;

/// What a binding is asked for by: the address of the code, and the number of the import.
type Asked = (usize, usize);

#[derive(Clone, Copy)]
enum Place {
    /// In a slot of the module's variables.
    Slot(*const Env<'static>, u16),
    /// An object that stands for a module.
    Module(u64),
}

/// Where an instruction that reads an import found it.
pub struct Import {
    /// See [`j8framework::Mutation::generation`]: after a collection the address is no good.
    generation: Cell<u64>,
    /// The address of the variable's value, or of `module`.
    place: Cell<usize>,
    /// The object that stands for the module, if the import is one.
    module: Cell<u64>,
}

impl Default for Import {
    fn default() -> Self {
        Self { generation: Cell::new(u64::MAX), place: Cell::new(0), module: Cell::new(0) }
    }
}

/// The layout, for machine code.
impl Import {
    pub const SIZE: usize = size_of::<Self>();
    pub const GENERATION: usize = core::mem::offset_of!(Self, generation);
    pub const PLACE: usize = core::mem::offset_of!(Self, place);
}

/// A binding that was there the last time. All addresses in it are only good until a collection.
#[derive(Clone, Copy)]
struct Binding {
    asked: Asked,
    /// The address of the context, as modules belong to one.
    context: usize,
    /// See [`j8framework::Mutation::generation`].
    generation: u64,
    place: Place,
}

/// A table with a place for each binding, which the last one there has.
#[derive(Default)]
pub struct Bindings(Cell<Option<Box<[Cell<Option<Binding>>]>>>);

// SAFETY: the addresses are only used by the thread that runs the collector's heap, after a look at the generation.
unsafe impl Send for Binding {}

impl Bindings {
    const SIZE: usize = 1 << 10;

    /// The code goes.
    pub fn forget(&self) {
        self.0.set(None);
    }

    /// The binding `asked` for, which `resolve` finds if it is not in the table. None if it has no value yet.
    #[inline]
    fn get<'scope>(&self, a: &Scope<'scope, '_>, asked: Asked, resolve: impl FnOnce() -> Option<ResolvedBinding<'scope>>) -> Option<Value<'scope>> {
        let at = spread(asked.0, asked.1 as u64, Self::SIZE);
        let context = core::ptr::from_ref(a.context.get()).addr();
        // SAFETY: only this thread looks at the table, and the reference is gone before anything is written there.
        let known = unsafe { (*self.0.as_ptr()).as_ref().and_then(|table| table[at].get()) };
        let place = match known.filter(|b| (b.asked, b.context, b.generation) == (asked, context, a.mc.generation())) {
            Some(b) => b.place,
            None => self.keep(a, at, asked, resolve()?)?,
        };
        let value = match place {
            // SAFETY: nothing was collected since the binding was resolved, and whoever asks holds the module.
            Place::Slot(env, slot) => unsafe { (*env.cast::<Env<'scope>>()).load(usize::from(slot)) },
            // SAFETY: as above.
            Place::Module(bits) => unsafe { Value::from_bits(bits) },
        };
        (!matches!(value.kind(), ValueKind::Uninit)).then_some(value)
    }

    #[cold]
    fn keep<'scope>(&self, a: &Scope<'scope, '_>, at: usize, asked: Asked, binding: ResolvedBinding<'scope>) -> Option<Place> {
        let place = match binding {
            ResolvedBinding::Slot(env, slot) => Place::Slot(core::ptr::from_ref(env.get()).cast(), slot),
            ResolvedBinding::Namespace(m) => Place::Module(Value::from(a.modules().get(m as usize)?.namespace?).bits()),
        };
        // SAFETY: as in `get`.
        let table = unsafe { &mut *self.0.as_ptr() };
        let table = table.get_or_insert_with(|| (0..Self::SIZE).map(|_| Cell::new(None)).collect());
        table[at].set(Some(Binding { asked, context: core::ptr::from_ref(a.context.get()).addr(), generation: a.mc.generation(), place }));
        Some(place)
    }

    /// The import `index` of the module that the code `prepared` is of, for its instruction `pc`, which keeps its place.
    pub fn import<'scope>(&self, a: &Scope<'scope, '_>, prepared: &ExecutionData, pc: usize, index: usize) -> Option<Value<'scope>> {
        let binding = a.modules().get(prepared.module.get()? as usize)?.imports.get(index).copied()?;
        let value = self.get(a, (core::ptr::from_ref(prepared).addr(), index), || Some(binding))?;
        let import = &prepared.imports[prepared.feedback[pc] as usize];
        import.module.set(value.bits());
        import.place.set(match binding {
            ResolvedBinding::Slot(env, slot) => env.get().place(usize::from(slot)).addr(),
            ResolvedBinding::Namespace(_) => import.module.as_ptr().addr(),
        });
        import.generation.set(a.mc.generation());
        Some(value)
    }
}
