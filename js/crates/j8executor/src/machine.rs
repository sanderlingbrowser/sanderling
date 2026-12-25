//! Machine code for JavaScript that runs on the interpreter's own frames.
//!
//! The registers stay where the interpreter has them, in the frame's window, and nothing else holds a value while
//! anything but the machine code itself runs. So the collector, exceptions, generators and the debugger see the same
//! frames as before, and at any instruction that begins one of the machine code's entries either can take over from the
//! other: the entries' handlers ([`crate::ExecutionData::handlers`]) lead into the machine code, and what that does not
//! do itself it asks the interpreter for, one instruction at a time ([`MachineCtx::steps`]).
//!
//! The machine code refers to nothing by address: what belongs to the function it reaches through its context.

#[path = "callback.rs"]
pub(crate) mod callback;

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::cell::Cell;

use j8bytecode::{Code, Insn, Op, Table};
use j8framework::{Error, JsObject, Places, Scope, ValueBits, ValueKind};
use j8lockfree::OnceBox;

use crate::bindings;
use crate::jit::Shelf;
use crate::lookups::Found;
use crate::{Budget, ExecutionData, Executor, Flow, Frame, Loaded, NO_IC, State, ic, interp};

#[cfg(all(windows, target_arch = "x86_64"))]
macro_rules! native {
    ($(#[$m:meta])* $v:vis fn $name:ident[$($g:tt)*]($($p:tt)*) -> $ret:ty $body:block) => { $(#[$m])* $v extern "sysv64" fn $name<$($g)*>($($p)*) -> $ret $body };
    (type $name:ident = fn($($p:ty),*) -> $ret:ty;) => { pub type $name = unsafe extern "sysv64" fn($($p),*) -> $ret; };
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
macro_rules! native {
    ($(#[$m:meta])* $v:vis fn $name:ident[$($g:tt)*]($($p:tt)*) -> $ret:ty $body:block) => { $(#[$m])* $v extern "C" fn $name<$($g)*>($($p)*) -> $ret $body };
    (type $name:ident = fn($($p:ty),*) -> $ret:ty;) => { pub type $name = unsafe extern "C" fn($($p),*) -> $ret; };
}
native! { type Step = fn(*mut MachineCtx, u32) -> u32; }
native! { type Call = fn(*mut MachineCtx, u32, u32, u32, u32) -> usize; }
native! { type Leave = fn(*mut MachineCtx, u32, u32) -> usize; }
native! { type Find = fn(*mut MachineCtx, u32, u64) -> u64; }
native! { type Answer = fn(*mut MachineCtx, u64, u64) -> u64; }
native! { type Import = fn(*mut MachineCtx, u32) -> u64; }
native! { type SameText = fn(*const (), *const ()) -> u32; }
native! { type Launch = fn(*mut MachineCtx, *mut u64, u32, *const ExecutionData, Enter) -> (); }

/// Where the machine code of a function begins. It takes the context, the number of the entry (or [`Machine::CALLED`]) and the function's
/// data, in a convention of its own that only [`Launcher`] and machine code know: the window is in a register that they keep for it. It
/// returns [`MachineCtx::NEXT`] and the function's result if that has returned, and [`MachineCtx::LEAVE`] if its callers are to do so too,
/// as the executor is to go on with whatever frame runs then.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Enter(core::num::NonZeroUsize);

/// What machine code reaches the interpreter through: its first argument.
#[repr(C)]
pub struct MachineCtx {
    /// `Budget::tick`.
    tick: *mut isize,
    /// The frame that runs, and the one that machine code was entered for: that one returns to no other machine code.
    frame: *mut Frame,
    floor: *mut Frame,
    /// Where the room for frames ends, and where the native stack is to.
    frames: *const Frame,
    stack: usize,
    /// The end of the registers in use. It only grows until the machine code is left: a caller may use more than what it calls.
    top: *mut u64,
    /// The last function that machine code called, and its context as a value: see [`InContext`].
    known: InContext,
    callees: *const Callee,
    /// See [`Launcher::call`].
    call: usize,
    construct: usize,
    getter: usize,
    direct: usize,
    direct_far: usize,
    open: usize,
    /// By operation code: see [`Executor::machine_step`].
    steps: *const Step,
    helpers: *const Helpers,
    /// See [`Self::CAREFUL`].
    careful: usize,
    /// What the last careful call or return came to, and once the machine code is left by a return, the function's result.
    came: u64,
    /// What `typeof` gives, by number: see [`Self::TYPES`].
    types: *const j8framework::JsString<'static>,
    /// The strings of one ASCII character, by its code: see [`Self::CHARS`].
    chars: *const j8framework::JsString<'static>,
    /// [`j8framework::Views`], and the number they are to have.
    views: *const j8framework::Views,
    moves: *const u64,
    /// The same for [`Places`].
    places: *const Places,
    changes: *const u64,
    walk: *const j8framework::Walk,
    exe: *const (),
    a: *mut (),
    st: *mut (),
    budget: *mut (),
    generation: u64,
    /// Where memory for objects comes from, and what is noted in each: see [`j8framework::Mutation::owner`].
    room: *const j8framework::paragc::Tlab,
    owner: u16,
    /// The first of all registers, and of all frames.
    regs: *const u64,
    bottom: *const Frame,
    /// The prototype of strings.
    text: *const j8framework::JsObject<'static>,
    /// That of arrays.
    list: *const j8framework::JsObject<'static>,
    /// The objects with the variables of scripts, and with the other global ones.
    scope: *const j8framework::JsObject<'static>,
    global: *const j8framework::JsObject<'static>,
    /// Where the registers of a frame may end: see [`Self::MERGED`].
    limit: *const u64,
    /// What a call goes to: by which number to enter that, and its data.
    number: u32,
    prepared: *const ExecutionData,
    /// The code to go on with, and where, when the last instruction went to another frame that has some.
    next: Option<(Enter, u32)>,
    /// What the last instruction came to, if the machine code had to leave there.
    left: Option<Result<Flow<'static>, Error>>,
}

/// The layout of the context, and what [`Step`]s return.
impl MachineCtx {
    pub const TICK: usize = core::mem::offset_of!(Self, tick);
    pub const GENERATION: usize = core::mem::offset_of!(Self, generation);
    pub const FRAME: usize = core::mem::offset_of!(Self, frame);
    pub const FLOOR: usize = core::mem::offset_of!(Self, floor);
    pub const ROOM: usize = core::mem::offset_of!(Self, room);
    pub const OWNER: usize = core::mem::offset_of!(Self, owner);
    pub const FRAMES: usize = core::mem::offset_of!(Self, frames);
    pub const STACK: usize = core::mem::offset_of!(Self, stack);
    pub const TOP: usize = core::mem::offset_of!(Self, top);
    pub const REGS: usize = core::mem::offset_of!(Self, regs);
    pub const KNOWN: usize = core::mem::offset_of!(Self, known);
    pub const PREPARED: usize = core::mem::offset_of!(Self, prepared);
    pub const VIEWS: usize = core::mem::offset_of!(Self, views);
    pub const MOVES: usize = core::mem::offset_of!(Self, moves);
    pub const PLACES: usize = core::mem::offset_of!(Self, places);
    pub const CHANGES: usize = core::mem::offset_of!(Self, changes);
    pub const WALK: usize = core::mem::offset_of!(Self, walk);
    pub const STEPS: usize = core::mem::offset_of!(Self, steps);
    pub const HELPERS: usize = core::mem::offset_of!(Self, helpers);
    /// Where the address of machine code is that calls a [`Step`] or one of the [`Helpers`] and leaves all registers as they were, so that
    /// what hardly ever happens costs nothing when it does not. What was returned is then at [`Self::CAME`].
    pub const CAREFUL: usize = core::mem::offset_of!(Self, careful);
    pub const CAME: usize = core::mem::offset_of!(Self, came);
    pub const NUMBER: usize = core::mem::offset_of!(Self, number);
    /// Where the address of the prototype of strings is.
    pub const TEXT: usize = core::mem::offset_of!(Self, text);
    /// Where that of arrays is.
    pub const LIST: usize = core::mem::offset_of!(Self, list);
    /// Where the addresses of the objects with the global variables are.
    pub const SCOPE: usize = core::mem::offset_of!(Self, scope);
    pub const GLOBAL: usize = core::mem::offset_of!(Self, global);
    pub const LIMIT: usize = core::mem::offset_of!(Self, limit);
    /// So many registers there are after those of each frame that machine code runs in, for the functions that were merged into that.
    pub const MERGED: usize = 512;
    pub const CALLEES: usize = core::mem::offset_of!(Self, callees);
    /// Where the addresses are of what makes calls: see [`Launcher::call`].
    pub const CALL: usize = core::mem::offset_of!(Self, call);
    pub const CONSTRUCT: usize = core::mem::offset_of!(Self, construct);
    pub const GETTER: usize = core::mem::offset_of!(Self, getter);
    pub const DIRECT: usize = core::mem::offset_of!(Self, direct);
    pub const DIRECT_FAR: usize = core::mem::offset_of!(Self, direct_far);
    pub const OPEN: usize = core::mem::offset_of!(Self, open);
    /// The strings "undefined", "boolean", "number", "string", "symbol", "bigint", "function" and "object".
    pub const TYPES: usize = core::mem::offset_of!(Self, types);
    /// Where the address of the strings of one ASCII character is.
    pub const CHARS: usize = core::mem::offset_of!(Self, chars);
    /// What a call counts for in the budget, with its return.
    pub const TURNS: i64 = 2 * Self::TURN as i64;
    /// The instruction is done, go on with the next.
    pub const NEXT: u32 = 0;
    /// Return at once.
    pub const LEAVE: u32 = 1;
    /// The instruction is done and it jumped.
    pub const JUMPED: u32 = 2;
}

impl MachineCtx {
    /// The context for machine code that runs `st`.
    #[inline]
    fn new<'scope>(exe: &Executor<'_>, launcher: &Launcher, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, prepared: &ExecutionData, budget: &mut Budget<'_>) -> Self {
        Self {
            tick: &raw mut budget.tick,
            frame: core::ptr::null_mut(),
            floor: core::ptr::null_mut(),
            frames: core::ptr::null(),
            stack: 0,
            top: core::ptr::null_mut(),
            known: InContext::NONE,
            callees: core::ptr::null(),
            call: launcher.call,
            construct: launcher.construct,
            getter: launcher.getter,
            direct: launcher.direct,
            direct_far: launcher.direct_far,
            open: launcher.open,
            steps: STEPS.as_ptr(),
            helpers: &raw const HELPERS,
            careful: launcher.careful,
            came: 0,
            types: a.context.type_names.as_ptr().cast(),
            chars: a.context.chars.as_ptr().cast(),
            text: (&raw const a.context.string_proto).cast(),
            list: (&raw const a.context.array_proto).cast(),
            scope: (&raw const a.context.script_scope).cast(),
            global: (&raw const a.context.global).cast(),
            views: &raw const *exe.views,
            places: exe.lookups.places(),
            changes: Places::changes(),
            walk: &raw const exe.lookups.walk,
            moves: j8framework::Views::moves(),
            exe: core::ptr::from_ref(exe).cast(),
            a: core::ptr::from_mut(a).cast(),
            generation: a.mc.generation(),
            room: a.mc.gc_scope().room(),
            owner: a.mc.owner(),
            budget: core::ptr::from_mut(budget).cast(),
            st: core::ptr::from_mut(st).cast(),
            regs: core::ptr::null(),
            bottom: core::ptr::null(),
            limit: core::ptr::null(),
            number: 0,
            prepared,
            next: None,
            left: None,
        }
    }

    /// So many frames there is always room for after the last one: those of the functions merged into the one that runs, each into the next.
    pub const SPARE: usize = 4;
    /// What a call or a return counts for in the budget.
    const TURN: isize = 8;
    /// The most of the native stack that calls take before they begin anew, and how much is left of it for others at the least.
    const STACK_ROOM: usize = 128 << 10;
    const SHARE: usize = 4;

    /// Another frame runs now: goes on with its machine code, if it has some for where it is.
    #[inline]
    fn turn(&mut self, exe: &Executor<'_>, a: &Scope<'_, '_>, st: &mut State<'_>, budget: &mut Budget<'_>) -> bool {
        budget.tick -= Self::TURN;
        if !exe.goes_on(budget) || a.mc.generation() != self.generation {
            return false;
        }
        let f = st.f_mut();
        // SAFETY: a frame's code lives until a collection, after which the generation is another.
        let Some(next) = unsafe { f.loaded.get() }.prepared().heat.entry(f.pc) else { return false };
        f.insn = f.pc;
        f.pc += 1;
        self.next = Some(next);
        true
    }

    /// The execution that runs. Machine code opens and closes frames by itself, which the execution learns here.
    ///
    /// # Safety
    /// Nobody else uses it, and the scope is the one that `run_machine` had.
    #[inline]
    unsafe fn state<'a, 'scope>(&self) -> &'a mut State<'scope> {
        // SAFETY: the caller's. All frames and registers up to the last ones are written.
        unsafe {
            let st = &mut *self.st.cast::<State<'scope>>();
            let frames = self.frame.offset_from_unsigned(st.frames.as_ptr()) + 1;
            st.frames.set_len(frames);
            st.regs.set_len(self.top.cast_const().offset_from_unsigned(self.regs));
            st
        }
    }

    /// Takes over the frames and registers that the executor left; false if they are elsewhere now, or there is too little room for more.
    #[inline]
    fn follows(&mut self, st: &mut State<'_>) -> bool {
        // SAFETY: there are as many registers.
        let used = unsafe { self.top.cast_const().offset_from_unsigned(self.regs) };
        if st.regs.len() < used {
            st.regs.resize(used, j8framework::Value::Undefined);
        }
        let last: *mut Frame = st.f_mut();
        self.frame = last;
        self.top = st.regs.as_mut_ptr_range().end.cast();
        st.regs.capacity() - st.regs.len() >= Self::MERGED && st.frames.capacity() - st.frames.len() >= Self::SPARE && core::ptr::eq(self.regs, st.regs.as_ptr().cast()) && core::ptr::eq(self.bottom, st.frames.as_ptr())
    }

    /// How many frames there may be before machine code is to ask for more, which leaves room for [`Self::SPARE`].
    #[inline]
    pub(crate) fn room(st: &mut State<'_>) -> usize {
        if st.frames.capacity() - st.frames.len() < Self::SPARE {
            st.frames.reserve(2 * Self::SPARE);
        }
        (st.frames.capacity() - Self::SPARE).min((crate::STACK_LIMIT - 1).saturating_sub(st.outer))
    }

    /// Where the registers of a frame may end, so that there are [`Self::MERGED`] after them. They do now.
    #[inline]
    pub(crate) fn limit(st: &mut State<'_>) -> usize {
        if st.regs.capacity() - st.regs.len() < Self::MERGED {
            st.regs.reserve(2 * Self::MERGED);
        }
        st.regs.capacity() - Self::MERGED
    }

    /// The function that runs.
    #[inline]
    fn running<'a>(&self) -> (&'a Loaded, &'a ExecutionData) {
        // SAFETY: a frame's code lives as long as the frame.
        let loaded: &Loaded = unsafe { (*self.frame).loaded.get() };
        (loaded, loaded.prepared())
    }

    /// Enters the machine code at `enter` for the frame that runs. When this returns it is to be entered again, or the interpreter goes on.
    ///
    /// # Safety
    /// It is the machine code of that frame's function, with that entry.
    unsafe fn launch(&mut self, exe: &Executor<'_>, a: &Scope<'_, '_>, launcher: &Launcher, (enter, number): (Enter, u32)) {
        // SAFETY: the caller's. The window is as large as the code says, and all it is given lives until it returns. Until then only it
        // uses what this refers to.
        unsafe {
            let st = &mut *self.st.cast::<State<'_>>();
            let room = Self::room(st);
            let own = exe.tier.is_none() && exe.debug.is_none() && !a.profiler.is_enabled();
            let frames = st.frames.as_mut_ptr();
            self.callees = exe.callees.of(self.generation);
            self.bottom = frames;
            self.frames = frames.add(if own { room } else { 0 });
            self.frame = frames.add(st.frames.len() - 1);
            self.floor = self.frame;
            let (here, left) = a.stack_left();
            self.stack = here - (left / Self::SHARE).min(Self::STACK_ROOM);
            let limit = Self::limit(st);
            let regs = st.regs.as_mut_ptr();
            self.regs = regs.cast_const().cast();
            self.limit = regs.cast_const().add(limit).cast();
            self.top = regs.add(st.regs.len()).cast();
            self.known = InContext::NONE;
            let window = regs.add((*self.frame).base).cast();
            let prepared = self.running().1;
            // It is left from the executor's functions only, which bring the execution up to date.
            (launcher.launch)(self, window, number, prepared, enter);
        }
    }
}

/// What else machine code calls.
#[repr(C)]
pub struct Helpers {
    /// Whether two strings, given by address, have the same text: 1 or 0.
    same_text: SameText,
    /// Calls what is in the first register of a window: given the instruction, the window, the number of arguments and the register for the
    /// result. What it returns is [`MachineCtx::NEXT`], [`MachineCtx::LEAVE`] or the code to go to, for [`MachineCtx::NUMBER`] and
    /// [`MachineCtx::PREPARED`].
    call: Call,
    /// Constructs with what is in a window; as `call`.
    construct: Call,
    /// Runs a [`Op::GetNamed`] that found a getter the last time: given the instruction, the register with the object, how many registers
    /// the running function has, after which the getter's are to be, and the rest as `call`.
    getter: Call,
    /// The property that a [`Op::GetNamed`] or [`Op::CallNamed`] is for in an object, given the instruction and the object's address; [`ValueBits::UNINIT`] if it takes more to find.
    find: Find,
    /// The import that an [`Op::LoadModule`] is for, or [`ValueBits::UNINIT`].
    import: Import,
    /// Returns what is in a register: given the instruction and the register. Gives [`MachineCtx::NEXT`] if that is to machine code, and then
    /// what is returned is at [`MachineCtx::CAME`].
    leave: Leave,
    /// The global variable that an [`Op::LoadGlobal`] or [`Op::CallGlobal`] is for, or [`ValueBits::UNINIT`] if it takes more to find.
    global: Import,
    /// As `global` for the instruction of a merged function, whose data is given too.
    global_of: Find,
    /// Looks at the callee of a [`Site`] again, after a collection or the first time: given its number and the first register of the call's window.
    site: Leave,
    /// Opens the frame that a merged function runs without, for the interpreter to go on there: given the function's instruction and the number of the site.
    apart: Leave,
    /// Has the interpreter go on at the instruction it is given, which the machine code does not have: see [`Source::is_unrun`].
    stray: Step,
    /// Has the interpreter go on after the instruction it is given, which it has just done as that met something the machine code is not made for:
    /// see [`Source::trusts`].
    missed: Step,
    /// Notes that, before the interpreter runs an instruction that may go on in another function.
    misses: Step,
    /// The place among [`j8framework::Views`] of a typed array, given the instruction and the value, if the `length` that the instruction is for is
    /// that array's own; 0 if it takes more to find.
    length: Find,
    /// Puts the elements of the last argument in its place, for [`Op::CallSpread`]: given the first register of the call's window and the number of
    /// arguments, gives how many there are then, or [`Helpers::NOT_SPREAD`] if the interpreter is to run the instruction.
    spread: Leave,
    /// What the [`j8framework::QuickFn`] gives of the native function in the first register of a call's window, given the number of arguments and
    /// that register's address; [`ValueBits::UNINIT`] if the call has to be made.
    quick: Find,
    /// What each of [`j8framework::Asks`] gives for a map or set and a key; [`ValueBits::UNINIT`] if the call has to be made.
    answers: [Answer; j8framework::Asks::ALL.len()],
    /// Looks for what [`ic::Reaches`] is about again, given the address of the table; what it gives means nothing.
    reach: Find,
    /// Looks at the function that a [`Direct`] is to go to, given the first register of its window and the address of the call. As [`Self::reach`].
    direct: Find,
}

impl Helpers {
    /// With this, the register of the object that a getter is called for says that the getter and the object are in their places in the getter's window.
    pub const IN_PLACE: u32 = 1 << 31;
    pub const SAME_TEXT: usize = core::mem::offset_of!(Self, same_text);
    pub const CALL: usize = core::mem::offset_of!(Self, call);
    pub const CONSTRUCT: usize = core::mem::offset_of!(Self, construct);
    pub const GETTER: usize = core::mem::offset_of!(Self, getter);
    pub const FIND: usize = core::mem::offset_of!(Self, find);
    pub const IMPORT: usize = core::mem::offset_of!(Self, import);
    pub const LEAVE: usize = core::mem::offset_of!(Self, leave);
    pub const GLOBAL: usize = core::mem::offset_of!(Self, global);
    pub const GLOBAL_OF: usize = core::mem::offset_of!(Self, global_of);
    pub const SITE: usize = core::mem::offset_of!(Self, site);
    pub const APART: usize = core::mem::offset_of!(Self, apart);
    pub const STRAY: usize = core::mem::offset_of!(Self, stray);
    pub const MISSED: usize = core::mem::offset_of!(Self, missed);
    pub const MISSES: usize = core::mem::offset_of!(Self, misses);
    pub const LENGTH: usize = core::mem::offset_of!(Self, length);
    pub const SPREAD: usize = core::mem::offset_of!(Self, spread);
    pub const QUICK: usize = core::mem::offset_of!(Self, quick);
    pub const ANSWERS: usize = core::mem::offset_of!(Self, answers);
    pub const DIRECT: usize = core::mem::offset_of!(Self, direct);
    pub const REACH: usize = core::mem::offset_of!(Self, reach);
    pub const NOT_SPREAD: u32 = u32::MAX;
}

static HELPERS: Helpers = Helpers { same_text, call: Executor::machine_call, construct: Executor::machine_construct, getter: Executor::machine_getter, find: Executor::machine_find, import, leave: Executor::machine_return, global, global_of, site: Executor::machine_site, apart: Executor::machine_apart, stray: Executor::machine_stray, missed: Executor::machine_missed, misses: Executor::machine_misses, length: Executor::machine_length, spread: Executor::machine_spread, quick: Executor::machine_quick, answers: [answer::<0>, answer::<1>, answer::<2>, answer::<3>, answer::<4>, answer::<5>, answer::<6>, answer::<7>, answer::<8>], reach, direct };

native! {
    /// See [`Helpers::answers`]: the one with number `WHICH`. It runs no script, collects nothing and changes nothing that a script can see.
    fn answer[const WHICH: usize](_ctx: *mut MachineCtx, this: u64, key: u64) -> u64 {
        // SAFETY: the machine code's, which gives values.
        let (this, key) = unsafe { (j8framework::Value::from_bits(this), j8framework::Value::from_bits(key)) };
        const { j8framework::Asks::ALL[WHICH] }.answer(this, key).map_or(ValueBits::UNINIT, j8framework::Value::bits)
    }
}


native! {
    fn global[](ctx: *mut MachineCtx, pc: u32) -> u64 {
        // SAFETY: the machine code's.
        let (a, (_, prepared)) = unsafe { (&*(*ctx).a.cast::<Scope<'_, '_>>(), (*ctx).running()) };
        prepared.global_ic(pc as usize).find(a.mc, a.context.script_scope, a.context.global).map_or(ValueBits::UNINIT, j8framework::Value::bits)
    }
}

native! {
    fn reach[](ctx: *mut MachineCtx, _pc: u32, table: u64) -> u64 {
        // SAFETY: the machine code's, which has the address from its job; what is there lives as long as the function.
        unsafe { ic::Reaches::renew((*(*ctx).a.cast::<Scope<'_, '_>>()).mc, table as usize) };
        0
    }
}

native! {
    fn direct[](ctx: *mut MachineCtx, win: u32, call: u64) -> u64 {
        // SAFETY: the machine code's: the call is one of its own, and the window, a register of the last frame's, has a function in it.
        unsafe {
            let ctx = &*ctx;
            let callee = *ctx.regs.add((*ctx.frame).base + win as usize).cast::<j8framework::Value<'_>>();
            (*core::ptr::with_exposed_provenance::<Direct>(call as usize)).look(&*ctx.exe.cast::<Executor<'_>>(), callee);
        }
        0
    }
}

native! {
    fn global_of[](ctx: *mut MachineCtx, pc: u32, prepared: u64) -> u64 {
        // SAFETY: the machine code's, which got the address from the site of the function.
        let (a, prepared) = unsafe { (&*(*ctx).a.cast::<Scope<'_, '_>>(), &*core::ptr::with_exposed_provenance::<ExecutionData>(prepared as usize)) };
        prepared.global_ic(pc as usize).find(a.mc, a.context.script_scope, a.context.global).map_or(ValueBits::UNINIT, j8framework::Value::bits)
    }
}

native! {
    fn import[](ctx: *mut MachineCtx, pc: u32) -> u64 {
        // SAFETY: the machine code's.
        let (exe, a, (loaded, prepared)) = unsafe { (&*(*ctx).exe.cast::<Executor<'_>>(), &*(*ctx).a.cast::<Scope<'_, '_>>(), (*ctx).running()) };
        let index = !loaded.bytecode().insns[pc as usize].imm32();
        exe.bindings.import(a, prepared, pc as usize, index as usize).map_or(ValueBits::UNINIT, j8framework::Value::bits)
    }
}

native! {
    fn same_text[](x: *const (), y: *const ()) -> u32 {
        // SAFETY: machine code gives the addresses of two strings, and nothing collects before this returns.
        let [x, y] = [x, y].map(|s| unsafe { &*s.cast::<j8framework::JsStr<'_>>() });
        u32::from(x == y)
    }
}

/// The machine code that is not of any function.
pub struct Launcher {
    launch: Launch,
    /// See [`MachineCtx::CAREFUL`].
    careful: usize,
    /// These make the calls that [`Helpers::call`] and those after it are for, and return as the called function does. They take what the
    /// helper does. The window is then the called function's, whether it ran or not.
    call: usize,
    construct: usize,
    getter: usize,
    /// Makes a call that is a [`Direct`], given its address.
    direct: usize,
    /// Does so when it is not as the last time.
    direct_far: usize,
    /// Opens the frame of a merged function, given the address of its [`Site`]. The window is that function's then.
    open: usize,
}

impl Launcher {
    /// How many functions there are.
    pub const CODES: usize = 8;

    /// # Safety
    /// They are the addresses of what the fields of this say, in that order, and are there for good.
    pub unsafe fn new([launch, careful, call, construct, getter, direct, direct_far, open]: [usize; Self::CODES]) -> Self {
        // SAFETY: the caller's.
        Self { launch: unsafe { core::mem::transmute::<usize, Launch>(launch) }, careful, call, construct, getter, direct, direct_far, open }
    }
}

/// The machine code of a function.
pub struct Machine {
    enter: Enter,
    launcher: &'static Launcher,
    /// By instruction: by which number it is entered there, or [`Machine::NO_ENTRY`].
    entries: Box<[u16]>,
    sites: Box<[Site]>,
    #[expect(dead_code, reason = "held, not read")]
    memory: Box<dyn core::any::Any + Send + Sync>,
}

impl Machine {
    const NO_ENTRY: u16 = u16::MAX;
    /// In place of the number of an entry: the function begins, and its registers but the parameters it was given hold anything.
    pub const CALLED: u32 = 0;

    /// `entries`: the instructions it can be entered at, sorted; it is told which by its place there, from 1. `sites`: the calls that it has the callee's
    /// code for, by the number it knows them by. None if there are too many entries.
    ///
    /// # Safety
    /// `enter` is machine code in `memory` that keeps to what is said above, for `launcher`.
    pub unsafe fn new(launcher: &'static Launcher, enter: usize, entries: &[u32], sites: Box<[Site]>, memory: Box<dyn core::any::Any + Send + Sync>) -> Option<Self> {
        let enter = Enter(core::num::NonZeroUsize::new(enter)?);
        let mut numbers = alloc::vec![Self::NO_ENTRY; *entries.last()? as usize + 1];
        for (number, &pc) in (1..Self::NO_ENTRY).zip(entries) {
            numbers[pc as usize] = number;
        }
        (entries.len() < usize::from(Self::NO_ENTRY)).then(|| Self { enter, launcher, entries: numbers.into(), sites, memory })
    }
}

/// Whether some bytecode is the one that was merged.
type Same = Arc<dyn Fn(&Code) -> bool + Send + Sync>;

/// A call that machine code has the callee's instructions for: it runs them on the call's window without a frame, as long as each has its
/// common case. What it goes by is the code of the function that is called, so that all closures of that one are good.
#[repr(C)]
pub struct Site {
    /// The callee's, as in its closures, if it may be merged.
    code: Cell<Option<j8framework::Code>>,
    /// When `code` was found, as [`MachineCtx::GENERATION`].
    generation: Cell<u64>,
    ics: Cell<*const ic::Ic>,
    strings: Cell<*const j8framework::KeptString>,
    /// The callee's data.
    data: Cell<*const ExecutionData>,
    /// How often the instructions were left for a frame.
    left: Cell<u32>,
    /// How many other functions were called here since the last collection.
    others: Cell<u32>,
    /// The call, and which site before this one the function was merged at that makes it; 0 if it is the one that has the machine code.
    pc: u32,
    up: u32,
    opens: Opens,
    /// The bytecode that was merged, once it is known.
    merged: OnceBox<Arc<Code>>,
    /// The last function that was found to have `code`, as a value, and where what it is made up of is; [`Callee::NONE`] since the last collection.
    callee: Cell<u64>,
    closure: Cell<usize>,
    /// Whether some bytecode is the same as that, before it is.
    same: Option<Same>,
}

// SAFETY: only the thread that runs the function looks at the cells.
unsafe impl Send for Site {}
unsafe impl Sync for Site {}

impl Site {
    pub const SIZE: usize = size_of::<Self>();
    pub const CODE: usize = core::mem::offset_of!(Self, code);
    pub const GENERATION: usize = core::mem::offset_of!(Self, generation);
    pub const ICS: usize = core::mem::offset_of!(Self, ics);
    pub const STRINGS: usize = core::mem::offset_of!(Self, strings);
    pub const DATA: usize = core::mem::offset_of!(Self, data);
    pub const CALLEE: usize = core::mem::offset_of!(Self, callee);
    pub const CLOSURE: usize = core::mem::offset_of!(Self, closure);
    pub const UP: usize = core::mem::offset_of!(Self, up);
    /// As for [`Direct`].
    pub const CALLER: usize = core::mem::offset_of!(Self, opens) + Opens::AFTER;
    pub const HEADER: usize = core::mem::offset_of!(Self, opens) + Opens::SIDE;
    pub const WIN: usize = core::mem::offset_of!(Self, opens) + Opens::WIN;
    pub const END: usize = core::mem::offset_of!(Self, opens) + Opens::END;
    pub const RET: usize = core::mem::offset_of!(Self, opens) + Opens::RET;

    /// Leaving takes longer than calling: after so many times that is over.
    const LEAVES: u32 = 500;
    /// The other functions to see before the right one is no longer waited for.
    const OTHERS: u32 = 16;

    fn with(pc: u32, merged: OnceBox<Arc<Code>>, same: Option<Same>, up: u32, opens: Opens) -> Self {
        Self {
            code: Cell::new(None),
            generation: Cell::new(u64::MAX),
            ics: Cell::new(core::ptr::null()),
            strings: Cell::new(core::ptr::null()),
            data: Cell::new(core::ptr::null()),
            left: Cell::new(0),
            others: Cell::new(0),
            pc,
            up,
            opens,
            merged,
            callee: Cell::new(Callee::NONE),
            closure: Cell::new(0),
            same,
        }
    }

    /// For the call `pc` of a function with the bytecode `code`, in that with `caller`, which was merged at the site `up` before this one unless that is 0.
    pub fn new(pc: u32, code: Arc<Code>, caller: &Code, up: u32) -> Self {
        let opens = Opens::new(pc, Self::window(caller, pc), u32::try_from(Executor::getter_window(&code)).unwrap_or(0));
        let merged = OnceBox::default();
        merged.get_or_init(|| code);
        Self::with(pc, merged, None, up, opens)
    }

    /// The first register of the window of the call `pc`, the number of arguments and the register for the result.
    fn window(caller: &Code, pc: u32) -> [u32; 3] {
        let call = caller.insns[pc as usize];
        let [d, argc, win] = [call.d(), call.a(), call.b()].map(u32::from);
        match call.op() {
            Some(Op::GetNamed) => [u32::try_from(Executor::getter_window(caller)).unwrap_or(0), 0, d],
            Some(Op::SetNamed | Op::SetNamedSloppy) => [u32::try_from(Executor::getter_window(caller)).unwrap_or(0), 1, u32::from(caller.unread())],
            Some(Op::Call) => [win, argc, d],
            _ => [win, argc, win],
        }
    }

    /// For a function whose bytecode is only known when it is called: `same` says whether it is the one.
    pub fn later(pc: u32, same: Same) -> Self {
        Self::with(pc, OnceBox::default(), Some(same), 0, Opens::new(pc, [0; 3], 0))
    }

    /// The same call for newer machine code of the function.
    fn again(&self) -> Self {
        let merged = OnceBox::default();
        if let Some(code) = self.merged.get() {
            merged.get_or_init(|| Arc::clone(code));
        }
        Self::with(self.pc, merged, self.same.clone(), self.up, self.opens.clone())
    }

    fn is_for(&self, code: &Arc<Code>) -> bool {
        match (self.merged.get(), &self.same) {
            (Some(merged), _) => Arc::ptr_eq(merged, code),
            (None, Some(same)) => same(code) && Arc::ptr_eq(self.merged.get_or_init(|| Arc::clone(code)), code),
            (None, None) => false,
        }
    }
}

/// What a function's machine code finds out about another that it calls: see [`Loaded::direct`].
pub struct CallLayout;

impl CallLayout {
    /// Of the function: where its machine code is, or 0 if it cannot be called without the executor, whether it wants an object as `this`, and its data.
    pub const DIRECT: usize = core::mem::offset_of!(Loaded, direct);
    pub const WRAPS_THIS: usize = core::mem::offset_of!(Loaded, wraps_this);
    pub const DATA: usize = core::mem::offset_of!(Loaded, prepared);
    /// Of the data: how many registers there are, the address of the first cache, of the number of the name that the first is for, of the first string and [`bindings::Import`], and that of the first [`Site`].
    pub const REGISTERS: usize = core::mem::offset_of!(ExecutionData, heat) + core::mem::offset_of!(Heat, registers);
    pub const ICS: usize = core::mem::offset_of!(ExecutionData, ics) + Table::<ic::Ic>::START;
    pub const NAMES: usize = core::mem::offset_of!(ExecutionData, names) + Table::<Cell<crate::lookups::Name>>::START;
    pub const STRINGS: usize = core::mem::offset_of!(ExecutionData, strings) + Table::<j8framework::KeptString>::START;
    pub const IMPORTS: usize = core::mem::offset_of!(ExecutionData, imports) + Table::<bindings::Import>::START;
    pub const GLOBALS: usize = core::mem::offset_of!(ExecutionData, globals) + Table::<ic::GlobalIc>::START;
    pub const IMAGES: usize = core::mem::offset_of!(ExecutionData, images) + Table::<j8framework::Image>::START;
    pub const SITES: usize = core::mem::offset_of!(ExecutionData, heat) + core::mem::offset_of!(Heat, sites);

    /// Of a [`Callee`], one of a table with so many: its place there is the function's value, shifted by one and by the other of these and combined.
    pub const CALLEE: usize = size_of::<Callee>();
    pub const CALLEES: usize = Callees::SIZE;
    pub const PLACE: [i64; 2] = [4, 14];
    pub const CALLEE_WORD: usize = core::mem::offset_of!(Callee, word);
    pub const CALLEE_DIRECT: usize = core::mem::offset_of!(Callee, direct);
    pub const CALLEE_DATA: usize = core::mem::offset_of!(Callee, data);
    pub const CALLEE_CODE: usize = core::mem::offset_of!(Callee, code);
    pub const CALLEE_FUNC: usize = core::mem::offset_of!(Callee, func);
    pub const CALLEE_REGISTERS: usize = core::mem::offset_of!(Callee, registers);
    pub const CALLEE_WRAPS_THIS: usize = core::mem::offset_of!(Callee, wraps_this);
    pub const CALLEE_KNOWN: usize = core::mem::offset_of!(Callee, known);

    /// Of a frame, whose fields are words but the function's number and whether it constructs.
    pub const FRAME: usize = size_of::<Frame>();
    pub const FUNC: usize = core::mem::offset_of!(Frame, func);
    pub const LOADED: usize = core::mem::offset_of!(Frame, loaded);
    pub const PC: usize = core::mem::offset_of!(Frame, pc);
    pub const INSN: usize = core::mem::offset_of!(Frame, insn);
    pub const BASE: usize = core::mem::offset_of!(Frame, base);
    pub const TOP: usize = core::mem::offset_of!(Frame, top);
    pub const RET: usize = core::mem::offset_of!(Frame, ret);
    pub const SIDE: usize = core::mem::offset_of!(Frame, side);
    pub const ARGC: usize = core::mem::offset_of!(Frame, argc);
    pub const CONSTRUCT: usize = core::mem::offset_of!(Frame, construct);
    /// What `SIDE` is in the common case.
    pub const NO_HEADER: usize = Frame::NO_HEADER;
}

/// These are next to each other in [`Opens`] too, and whether a frame constructs is above the function's number in one word.
const _: () = assert!(size_of::<Callee>() == 64 && size_of::<Direct>() == 128 && size_of::<InContext>() == 16);
const _: () = assert!(
    CallLayout::INSN == CallLayout::PC + 8 && CallLayout::ARGC == CallLayout::SIDE + 8 && CallLayout::CONSTRUCT == CallLayout::FUNC + 4 && CallLayout::FRAME == CallLayout::FUNC + 8,
);

/// A function, as a value, or [`Callee::NONE`], and the context it was made in, as a value too: every function begins with a look for that, which
/// would be three places in memory one after the other. It is copied as one from what is known of a call, so that it takes a store more for each.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct InContext {
    function: u64,
    context: u64,
}

impl InContext {
    const NONE: Self = Self { function: Callee::NONE, context: ValueBits::UNDEFINED };
    pub const FUNCTION: usize = core::mem::offset_of!(Self, function);
    pub const CONTEXT: usize = core::mem::offset_of!(Self, context);

    fn of(callee: j8framework::Value<'_>, closure: &j8framework::Closure<'_>) -> Self {
        closure.env.map_or(Self::NONE, |env| Self { function: callee.bits(), context: j8framework::Value::context(env).bits() })
    }
}

/// A function that machine code called, with all it takes to call it again: from the function that would be five places in memory one after the other.
#[repr(C, align(64))]
struct Callee {
    /// The function, as a value, or [`Callee::NONE`].
    word: u64,
    /// The rest is as in [`CallLayout`].
    direct: u64,
    data: u64,
    code: u64,
    func: u32,
    registers: u16,
    wraps_this: bool,
    known: InContext,
}

impl Callee {
    /// No value.
    const NONE: u64 = u64::MAX;
}

/// A call of machine code, with all it takes to make it as long as it goes to the same function.
#[repr(C, align(64))]
pub struct Direct {
    /// The function, as a value, or [`Callee::NONE`].
    word: Cell<u64>,
    /// As in [`Callee`].
    enter: Cell<usize>,
    data: Cell<*const ExecutionData>,
    code: Cell<Option<j8framework::Code>>,
    /// As a whole word, so that it is at once that a frame does not construct.
    func: Cell<u64>,
    /// How often it was another function since the last collection.
    others: Cell<u32>,
    known: Cell<InContext>,
    opens: Opens,
}

/// What of a call goes into the frame that it opens, as that has it: see [`Direct::CALLER`] and [`Direct::HEADER`].
#[repr(C)]
#[derive(Clone)]
struct Opens {
    /// The instruction after the call, and the call.
    after: u64,
    pc: u64,
    /// [`Frame::NO_HEADER`], and the number of arguments.
    side: u64,
    argc: u64,
    /// From the first register of the caller: where the window starts, where the callee's registers end, and where the result goes.
    win: u64,
    end: Cell<u64>,
    ret: u64,
}

impl Opens {
    const AFTER: usize = core::mem::offset_of!(Self, after);
    const PC: usize = core::mem::offset_of!(Self, pc);
    const SIDE: usize = core::mem::offset_of!(Self, side);
    const ARGC: usize = core::mem::offset_of!(Self, argc);
    const WIN: usize = core::mem::offset_of!(Self, win);
    const END: usize = core::mem::offset_of!(Self, end);
    const RET: usize = core::mem::offset_of!(Self, ret);

    /// For a callee with so many registers.
    fn new(pc: u32, [win, argc, ret]: [u32; 3], registers: u32) -> Self {
        let [pc, win, argc, ret, registers] = [pc, win, argc, ret, registers].map(u64::from);
        Self { after: pc + 1, pc, side: Frame::NO_HEADER as u64, argc, win, end: Cell::new(win + registers), ret }
    }
}

// SAFETY: as for `Site`.
unsafe impl Send for Direct {}
unsafe impl Sync for Direct {}

impl Direct {
    pub const WORD: usize = core::mem::offset_of!(Self, word);
    pub const ENTER: usize = core::mem::offset_of!(Self, enter);
    pub const DATA: usize = core::mem::offset_of!(Self, data);
    pub const CODE: usize = core::mem::offset_of!(Self, code);
    pub const FUNC: usize = core::mem::offset_of!(Self, func);
    /// Where the call has what is copied to a frame two words at a time, and the words of it.
    pub const CALLER: usize = core::mem::offset_of!(Self, opens) + Opens::AFTER;
    pub const HEADER: usize = core::mem::offset_of!(Self, opens) + Opens::SIDE;
    pub const PC: usize = core::mem::offset_of!(Self, opens) + Opens::PC;
    pub const ARGC: usize = core::mem::offset_of!(Self, opens) + Opens::ARGC;
    pub const WIN: usize = core::mem::offset_of!(Self, opens) + Opens::WIN;
    pub const END: usize = core::mem::offset_of!(Self, opens) + Opens::END;
    pub const RET: usize = core::mem::offset_of!(Self, opens) + Opens::RET;
    pub const OTHERS: usize = core::mem::offset_of!(Self, others);
    pub const KNOWN: usize = core::mem::offset_of!(Self, known);
    pub const SIZE: usize = size_of::<Self>();
    /// So many others are looked at before it is taken to be a call of many functions.
    pub const MANY: u32 = 16;

    fn new(pc: u32, w: Insn) -> Self {
        let [win, argc] = [w.b(), w.a()].map(u32::from);
        let (enter, data, code, func, others) = (Cell::new(0), Cell::new(core::ptr::null()), Cell::new(None), Cell::new(0), Cell::new(0));
        // A method's result takes its place.
        let ret = if w.op() == Some(Op::Call) { u32::from(w.d()) } else { win };
        Self { word: Cell::new(Callee::NONE), enter, data, code, func, others, known: Cell::new(InContext::NONE), opens: Opens::new(pc, [win, argc, ret], 0) }
    }

    fn forget(&self) {
        self.word.set(Callee::NONE);
        self.known.set(InContext::NONE);
        self.others.set(0);
    }

    /// The function in the call's window is the one to go to from now on, if nothing but its frame has to be made for it.
    fn look(&self, exe: &Executor<'_>, callee: j8framework::Value<'_>) {
        self.others.set(self.others.get() + 1);
        let Some(closure) = callee.as_object().and_then(|o| o.closure()) else { return };
        let loaded = exe.code(&closure);
        let (Some(enter), Some(prepared)) = (loaded.direct.get().filter(|_| !loaded.wraps_this.get()), loaded.prepared.get()) else { return };
        // Machine code that is still called is to stay, though nobody but this sees it.
        prepared.heat.used.set(true);
        self.enter.set(enter.0.get());
        self.data.set(core::ptr::from_ref(prepared));
        self.code.set(closure.code);
        self.func.set(closure.func.0.into());
        self.known.set(InContext::of(callee, &closure));
        self.opens.end.set(self.opens.win + u64::from(prepared.heat.registers.get()));
        self.word.set(callee.bits());
    }
}

/// The functions that machine code called since the last collection: only machine code looks at them.
#[derive(Default)]
pub(crate) struct Callees {
    /// The calls of functions with machine code. Those that go leave theirs here for a while.
    calls: core::cell::RefCell<Vec<Arc<[Direct]>>>,
    generation: Cell<u64>,
    table: core::cell::OnceCell<Box<[core::cell::UnsafeCell<Callee>]>>,
}

impl Callees {
    const SIZE: usize = 1 << 10;

    /// The table for `generation`.
    fn of(&self, generation: u64) -> *const Callee {
        if self.generation.replace(generation) != generation {
            // SAFETY: no machine code runs, or what does goes on only after it was entered again.
            unsafe { self.forget() };
        }
        self.table.get_or_init(|| (0..Self::SIZE).map(|_| Self::none().into()).collect()).as_ptr().cast()
    }

    /// Lets go of what is known of the functions: their code may go.
    ///
    /// # Safety
    /// No machine code is reading it.
    pub(crate) unsafe fn forget(&self) {
        for callee in self.table.get().into_iter().flatten() {
            // SAFETY: the caller's.
            unsafe { *callee.get() = Self::none() };
        }
        let mut calls = self.calls.borrow_mut();
        calls.retain(|calls| Arc::strong_count(calls) > 1);
        calls.iter().flat_map(|calls| &**calls).for_each(Direct::forget);
    }

    fn none() -> Callee {
        Callee { word: Callee::NONE, direct: 0, data: 0, code: 0, func: 0, registers: 0, wraps_this: false, known: InContext::NONE }
    }
}

/// How a property instruction found what it last looked for, for the compiler to make code for that only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    /// It has not run, or found something else.
    None,
    /// Data property `slot` of the object or of the prototype so many steps `above` it. `bare` if the object itself had no properties at all, as most arrays, maps and sets.
    Found { above: u8, slot: u32, bare: bool },
    /// A store added data property `slot`. If it was an assignment, there was none with the name in the `depth` prototypes of the object. `bare` as before.
    Adds { depth: u8, slot: u32, bare: bool },
    /// Data property `slot` of the prototype of strings, for a string.
    Text { slot: u32 },
    /// A getter or setter, in `slot` of the object or of the prototype so many steps `above` it.
    Accessor { above: u8, slot: u32 },
    /// The getter for the length of typed arrays.
    Length,
    /// Another getter that only reads something, so that it needs no call.
    Reads,
    /// A getter of a script, in `slot` of the object or of the prototype so many steps `above` it, that only does what `gives` says.
    Given { above: u8, slot: u16, gives: Gives },
    /// An export of the module that the object stands for.
    Export,
}

/// What a getter of a script does, if that takes no call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gives {
    /// It returns data property `slot` of the object itself.
    Own { slot: u16 },
    /// It returns slot `slot` of the context so many steps `up` from its own.
    Context { up: u8, slot: u16 },
}

/// A function to compile, for any thread.
pub struct MachineJob {
    pub source: Source,
    /// The functions that its calls went to and that may be merged into it, each after the one that calls it.
    pub callees: Vec<Called>,
    /// Where the machine code is to go as well.
    pub shelf: Option<Arc<dyn Shelf>>,
    /// How many sites the function has from earlier machine code: those of this one are numbered from there.
    pub sites: usize,
    /// The address of what it finds in prototypes, see [`ic::Reaches`], or 0.
    pub reaches: usize,
    /// The address of the calls it makes by itself, each a [`Direct`], and which these are, sorted: the function, 0 for this one and else the place
    /// among `callees` and one, and the instruction.
    pub calls: (usize, Vec<(u32, u32)>),
    made: Arc<OnceBox<Option<Machine>>>,
}

/// A function that a call went to.
pub struct Called {
    /// The instruction, and the place among [`MachineJob::callees`] of the function that it is of, unless it is the one that is compiled.
    pub pc: u32,
    pub by: Option<usize>,
    /// Whether what was called there was bound functions of it.
    pub bound: bool,
    pub source: Source,
}

/// The bytecode of a function, and what its instructions found when they ran.
pub struct Source {
    pub code: Arc<Code>,
    /// By instruction: its place among the caches of its kind, or `u32::MAX`.
    pub caches: Box<[u32]>,
    /// By place among the property caches.
    pub hints: Box<[Hint]>,
    /// By place among the instructions that read or write elements: the kind of typed array, as a number.
    pub kinds: Box<[u8]>,
    /// By place among the instructions for global variables: whether the variable was found where machine code finds it.
    pub globals: Box<[bool]>,
    /// By place among the instructions that make something: what the memory of that is like.
    pub images: Box<[j8framework::Form]>,
    /// The calls that were not made while the function noted whom it calls.
    pub idle: Box<[u32]>,
    /// The numbers of the names of the properties that instructions read, if the machine code is for this run only.
    names: Box<[(u32, crate::lookups::Name)]>,
    /// The calls that so far went to one method of a map or set that only looks something up, by instruction.
    asks: Box<[(u32, j8framework::Asks)]>,
    /// The instructions that have not run, sorted.
    unrun: Box<[u32]>,
    /// By place among the property caches: what the machine code can go by, if it may take for granted that things stay as they were and leave if not.
    shapes: Box<[Option<ic::Shapes>]>,
    /// As that, for objects of several shapes.
    cases: Box<[Vec<ic::Case>]>,
    /// See [`ic::Ic::is_varied`].
    varied: Box<[bool]>,
    /// Whether it may, and the instructions for which it was wrong, sorted.
    trusts: bool,
    missed: Box<[u32]>,
}

/// Whether machine code takes for granted that objects have the shapes they had. Off, it is what it was before it did that.
static TRUSTS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Sets whether functions compiled from now on take for granted that objects have the shapes they had, and leave their machine code if not.
pub fn set_trusts(yes: bool) {
    TRUSTS.store(yes, core::sync::atomic::Ordering::Relaxed);
}

impl Source {
    /// `kept`: where the function that is compiled keeps what its machine code has in it, if that may be anything of this heap.
    fn new(exe: &Executor<'_>, loaded: &Loaded, prepared: &ExecutionData, kept: Option<&mut crate::Relied>) -> Self {
        let trusts = kept.is_some();
        let (mut shapes, mut cases) = (Vec::new(), Vec::new());
        if let Some(kept) = kept {
            let mut missed = alloc::collections::BTreeSet::new();
            for &pc in prepared.heat.missed.borrow().iter() {
                if matches!(loaded.bytecode().insns[pc as usize].op(), Some(Op::GetNamed | Op::SetNamed | Op::SetNamedSloppy | Op::DefineNamed | Op::CallNamed)) {
                    missed.insert(prepared.feedback[pc as usize]);
                }
            }
            let calls: alloc::collections::BTreeMap<_, _> = prepared.calls.get().into_iter().flatten().filter(|(pc, _)| loaded.bytecode().insns[*pc as usize].op() == Some(Op::CallNamed)).map(|(pc, seen)| (prepared.feedback[*pc as usize], seen.asks())).collect();
            for (ic, i) in prepared.ics.iter().zip(0..) {
                let one = ic.shapes(kept, calls.get(&i).copied()).filter(|_| !missed.contains(&i));
                cases.push(if one.is_some() { Vec::new() } else { ic.cases(kept) });
                shapes.push(one);
            }
        }
        Self {
            shapes: shapes.into(),
            cases: cases.into(),
            varied: prepared.ics.iter().map(ic::Ic::is_varied).collect(),
            trusts,
            missed: prepared.heat.missed.borrow().iter().copied().collect(),
            code: loaded.shared_bytecode(),
            caches: prepared.feedback.iter().copied().collect(),
            hints: prepared.ics.iter().map(ic::Ic::hint).collect(),
            kinds: prepared.kinds.iter().map(Cell::get).collect(),
            globals: prepared.globals.iter().map(ic::GlobalIc::is_data).collect(),
            images: prepared.images.iter().map(j8framework::Image::form).collect(),
            idle: prepared.calls.get().into_iter().flatten().filter(|(_, seen)| seen.seen() == ic::CallSeen::None).map(|(pc, _)| *pc).collect(),
            names: if trusts { Self::names(exe, loaded) } else { Box::default() },
            asks: prepared.calls.get().into_iter().flatten().filter_map(|(pc, seen)| Some((*pc, seen.asks()?))).collect(),
            unrun: prepared.unrun().collect(),
        }
    }

    /// Whether the global variable that the instruction at `pc` is for was found where machine code finds it.
    pub fn is_plain_global(&self, pc: usize) -> bool {
        self.cache(pc).and_then(|i| self.globals.get(i as usize)).is_some_and(|&plain| plain)
    }

    /// What the property instruction at `pc` may go by.
    pub fn shapes(&self, pc: usize) -> Option<&ic::Shapes> {
        self.shapes.get(self.cache(pc)? as usize)?.as_ref().filter(|_| self.trusts(pc))
    }

    /// What the property instruction at `pc` finds in objects of one of a few shapes, if that is not always the same one. It may meet others.
    pub fn cases(&self, pc: usize) -> &[ic::Case] {
        self.cache(pc).and_then(|i| self.cases.get(i as usize)).map_or(&[], |cases| cases)
    }

    /// Whether the property instruction at `pc` met objects of more shapes than [`Self::cases`] tells apart.
    pub fn is_varied(&self, pc: usize) -> bool {
        self.cache(pc).and_then(|i| self.varied.get(i as usize)).is_some_and(|&varied| varied)
    }

    /// Whether to leave the machine code when the instruction at `pc` meets something else than it is made for, rather than to go on after it with
    /// less known.
    pub fn trusts(&self, pc: usize) -> bool {
        self.trusts && u32::try_from(pc).is_ok_and(|pc| self.missed.binary_search(&pc).is_err())
    }

    /// Whether the machine code may take anything for granted, see [`Self::trusts`].
    pub fn guesses(&self) -> bool {
        self.trusts
    }

    fn names(exe: &Executor<'_>, loaded: &Loaded) -> Box<[(u32, crate::lookups::Name)]> {
        let insns = loaded.bytecode().insns.iter().zip(0..);
        insns.filter_map(|(w, pc)| Some((pc, exe.lookups.name(Executor::name_at(loaded, Self::name_read(*w)?))))).collect()
    }

    /// The constant with the name of the property that `w` reads.
    fn name_read(w: Insn) -> Option<usize> {
        match w.op()? {
            Op::GetNamed | Op::GetNamedSuper => Some(usize::from(w.b())),
            Op::CallNamed => Some(usize::from(w.d())),
            _ => None,
        }
    }

    /// The name of the property that the instruction at `pc` reads, by the number that [`j8framework::Shared`] has it by.
    pub fn shared_name(&self, pc: usize) -> Option<u32> {
        let at = u32::try_from(pc).ok()?;
        let (_, name) = self.names[self.names.binary_search_by_key(&at, |&(pc, _)| pc).ok()?];
        let Some(j8bytecode::Constant::String(text)) = self.code.constants.get(Self::name_read(self.code.insns[pc])?) else { return None };
        (name.0 != 0 && name.0 < j8framework::Shared::NAMES && &**text != "length").then_some(name.0)
    }

    /// What the call at `pc`, so far always the same method of a map or set, only looks up.
    pub fn asks(&self, pc: usize) -> Option<j8framework::Asks> {
        let pc = u32::try_from(pc).ok()?;
        self.asks.binary_search_by_key(&pc, |&(pc, _)| pc).ok().map(|i| self.asks[i].1)
    }

    /// Whether the instruction at `pc` has not run, though the interpreter has run the function for a while: then it is not worth compiling.
    pub fn is_unrun(&self, pc: usize) -> bool {
        u32::try_from(pc).is_ok_and(|pc| self.unrun.binary_search(&pc).is_ok())
    }
}

impl ExecutionData {
    /// The instructions that have not run since [`Self::watch`].
    fn unrun(&self) -> impl Iterator<Item = u32> {
        self.handlers.iter().zip(0..).filter(|(h, _)| h.get() == interp::HandlerIndex::UNRUN).map(|(_, pc)| pc)
    }

    /// From now on it is known which instructions ran.
    fn watch(&self) {
        self.handlers.iter().for_each(|h| h.set(interp::HandlerIndex::UNRUN));
    }
}

impl MachineJob {
    /// What tells it from others that wait.
    pub fn key(&self) -> usize {
        Self::key_of(&self.made)
    }

    fn key_of(made: &Arc<OnceBox<Option<Machine>>>) -> usize {
        Arc::as_ptr(made).addr()
    }

    /// The answer, given once: none if the function stays with the interpreter.
    pub fn install(&self, machine: Option<Machine>) {
        let mut machine = Some(machine);
        self.made.get_or_init(|| machine.take().unwrap_or_default());
    }
}

/// How far a function is on its way to machine code.
#[derive(Default)]
pub(crate) enum Stage {
    /// It did not run yet.
    #[default]
    New,
    Interpreted,
    Asked(Arc<OnceBox<Option<Machine>>>),
    Made,
    Never,
}

/// Counts what a function runs until it is worth compiling.
#[repr(C)]
pub(crate) struct Heat {
    /// Of the machine code, once it is made.
    enter: Cell<Option<Enter>>,
    /// The registers it has at least, its parameters among them.
    registers: Cell<u16>,
    pub(crate) count: Cell<u32>,
    /// How often it was hot and not compiled out of patience.
    waits: Cell<u8>,
    /// How often it was looked for the machine code that it was asked for.
    looks: Cell<u8>,
    entries: Cell<*const [u16]>,
    sites: Cell<*const Site>,
    stage: core::cell::RefCell<Stage>,
    /// How often the machine code came to an instruction that it does not have, and how many of these there were when it was asked for.
    strays: Cell<u32>,
    unrun: Cell<usize>,
    /// Whether the machine code was entered since code was last let go of, and what `count` was then.
    used: Cell<bool>,
    seen: Cell<u32>,
    /// All machine code there was: the older may still run further down the stack.
    all: core::cell::RefCell<Vec<Arc<OnceBox<Option<Machine>>>>>,
    /// What the machine code has in it, also the older one.
    kept: core::cell::RefCell<crate::Relied>,
    reaches: core::cell::RefCell<Vec<Box<ic::Reaches>>>,
    calls: core::cell::RefCell<Vec<Arc<[Direct]>>>,
    /// The instructions for which machine code expected something else than it met, and how many of these there were when it was asked for.
    missed: core::cell::RefCell<alloc::collections::BTreeSet<u32>>,
    missed_then: Cell<usize>,
    /// How often that was since then.
    misses: Cell<u32>,
    /// Whether that was so in a function that is merged into this one.
    apart: Cell<bool>,
    /// Whether its last machine code takes anything for granted.
    guesses: Cell<bool>,
    /// The functions that are merged into its last machine code.
    merged: core::cell::RefCell<Vec<j8framework::FuncId>>,
    /// Whether a function that it is merged into stays when code goes, see [`Self::stays`].
    held: Cell<bool>,
    /// How often code went without that this ran since the time before.
    rests: Cell<u8>,
    /// All sites, if they are of more than one.
    all_sites: core::cell::RefCell<Box<[Site]>>,
}

impl Default for Heat {
    fn default() -> Self {
        // The first call is the first look.
        Self { count: Cell::new(u32::MAX - 1), waits: Cell::new(0), looks: Cell::new(0), stage: core::cell::RefCell::default(), enter: Cell::new(None), registers: Cell::new(0), entries: Cell::new(&[]), sites: Cell::new(core::ptr::null()), strays: Cell::new(0), unrun: Cell::new(0), used: Cell::new(false), seen: Cell::new(0), all: core::cell::RefCell::default(), all_sites: core::cell::RefCell::default(), kept: core::cell::RefCell::default(), reaches: core::cell::RefCell::default(), calls: core::cell::RefCell::default(), missed: core::cell::RefCell::default(), missed_then: Cell::new(0), misses: Cell::new(0), apart: Cell::new(false), guesses: Cell::new(false), merged: core::cell::RefCell::default(), held: Cell::new(false), rests: Cell::new(0) }
    }
}

impl Loaded {
    /// Lets machine code call the function's without asking, where nothing else is to be done.
    fn lead_there(&self, prepared: &ExecutionData) {
        let heat = &prepared.heat;
        self.direct.set(heat.enter.get().filter(|_| heat.registers.get() > 0 && !prepared.keeps_args && !self.class_constructor));
    }
}

impl Heat {
    /// See [`Loaded`]'s `trace`.
    pub(crate) fn trace_kept(&self, t: &mut j8framework::Tracer<'_>) {
        use j8framework::Trace;
        let kept = self.kept.borrow();
        kept.shapes.iter().for_each(|k| k.trace(t));
        kept.codes.iter().for_each(|c| c.trace(t));
        // Some find nothing the first time after this, as it is looked up anew: that is nothing to compile a function for.
        self.misses.set(0);
        // The functions may move.
        let all = self.all.borrow();
        let all_sites = self.all_sites.borrow();
        all.iter().filter_map(|m| m.get()).flatten().flat_map(|m| &m.sites).chain(&**all_sites).for_each(|site| site.callee.set(Callee::NONE));
    }

    /// The machine code met something else at instruction `pc` than it is made for.
    fn misses(&self, pc: u32) {
        self.missed.borrow_mut().insert(pc);
        self.misses.set(self.misses.get() + 1);
    }

    #[inline]
    pub(crate) fn is_made(&self) -> bool {
        self.enter.get().is_some()
    }

    /// Whether the function ran often since this was last asked. A page collects garbage every few seconds while it animates something: what runs in
    /// between is to keep its machine code, or stay on its way there.
    fn ran_often(&self) -> bool {
        /// So many calls and turns of loops are worth the memory.
        const OFTEN: u32 = 16;
        let (count, used) = (self.count.get(), self.used.take());
        let seen = self.seen.replace(count);
        // It starts anew now and then.
        used || match *self.stage.borrow() {
            Stage::New | Stage::Made | Stage::Never => false,
            Stage::Interpreted | Stage::Asked(_) => count < seen || count - seen >= OFTEN,
        }
    }

    /// Whether the function is to keep its machine code, or what it takes to make it, when code goes that is not needed. Collections can follow each
    /// other within a frame of a page, so what was made for one that ran often stays for some of them.
    pub(crate) fn stays(&self) -> bool {
        const PATIENCE: u8 = 8;
        self.held.set(false);
        if self.ran_often() {
            self.rests.set(0);
            return true;
        }
        self.rests.set(self.rests.get().saturating_add(1));
        self.rests.get() <= PATIENCE && matches!(*self.stage.borrow(), Stage::Made | Stage::Asked(_))
    }

    /// Whether [`Self::stays`] was so for one that this is merged into: what is known of this is needed to compile that one again.
    pub(crate) fn is_held(&self) -> bool {
        self.held.get()
    }

    /// The functions that [`Self::is_held`] is to be so for if this one stays.
    pub(crate) fn holds(&self) -> core::cell::Ref<'_, Vec<j8framework::FuncId>> {
        self.merged.borrow()
    }

    pub(crate) fn hold(&self) {
        self.held.set(true);
    }

    /// Lets go of machine code there is newer one for.
    ///
    /// # Safety
    /// None of it runs.
    pub(crate) unsafe fn end_older(&self) {
        let mut all = self.all.borrow_mut();
        let older = all.len().saturating_sub(1);
        for made in &mut all[..older] {
            if let Some(Some(old)) = made.get()
                && !old.entries.is_empty()
            {
                // The numbers of the newer one's sites come after these.
                let rest = Machine { enter: old.enter, launcher: old.launcher, entries: Box::default(), sites: old.sites.iter().map(Site::again).collect(), memory: Box::new(()) };
                let new = OnceBox::default();
                new.get_or_init(|| Some(rest));
                *made = Arc::new(new);
            }
        }
    }

    /// The machine code, and its number for instruction `pc`, if it can be entered there.
    #[inline]
    fn entry(&self, pc: usize) -> Option<(Enter, u32)> {
        let enter = self.enter.get()?;
        self.used.set(true);
        // SAFETY: they are the code's, which `stage` holds.
        let number = unsafe { &*self.entries.get() }.get(pc).copied()?;
        (number != Machine::NO_ENTRY).then_some((enter, u32::from(number)))
    }
}

/// How much a function runs before it is compiled; never, unless there is a tier that compiles.
#[derive(Clone, Copy)]
pub(crate) struct Threshold(pub(crate) u32);

impl Default for Threshold {
    fn default() -> Self {
        Self(u32::MAX)
    }
}

type Steps = [Step; interp::CODES];

impl Executor<'_> {
    /// The running function was called, or took a back edge.
    #[inline]
    pub(crate) fn warm(&self, loaded: &Loaded, prepared: &ExecutionData) {
        let n = prepared.heat.count.get().wrapping_add(1);
        prepared.heat.count.set(n);
        if n >= self.machine_threshold.0 {
            self.hot(loaded, prepared);
        }
    }

    /// The interpreter took a back edge of the running function.
    #[inline]
    pub(crate) fn turned(&self, loaded: &Loaded, prepared: &ExecutionData) {
        if prepared.heat.is_made() {
            // The loop did not run before the function was compiled.
            self.strayed(loaded, prepared);
        } else {
            self.warm(loaded, prepared);
        }
    }

    /// The function has machine code, but the interpreter had to go on. When that was often, for instructions that ran only since it was compiled,
    /// it is compiled again.
    #[cold]
    fn strayed(&self, loaded: &Loaded, prepared: &ExecutionData) {
        let heat = &prepared.heat;
        if matches!(*heat.stage.borrow(), Stage::Asked(_)) {
            return self.take_up(loaded, prepared);
        }
        heat.strays.set(heat.strays.get() + 1);
        /// So often it is worth compiling a function anew for what it was wrong about.
        const MISSES: u32 = 50;
        // What a new one gains is the less the more there were.
        let misses = MISSES << (heat.all.borrow().len() / 3).min(8);
        let wrong = (heat.missed.borrow().len() > heat.missed_then.get() || heat.apart.get()) && heat.misses.get() >= misses;
        if !wrong && heat.strays.get() < self.worth(prepared) || !matches!(*heat.stage.borrow(), Stage::Made) {
            return;
        }
        heat.strays.set(0);
        if wrong || prepared.unrun().count() != heat.unrun.get() {
            self.ask(loaded, prepared);
            self.take_up(loaded, prepared);
        }
    }

    /// How often a function with machine code has to stray before it is compiled again: that takes the longer the longer it is, and what is left
    /// to find is the rarer the more often it was compiled.
    fn worth(&self, prepared: &ExecutionData) -> u32 {
        /// So many instructions count as much as a call.
        const SHORT: usize = 100;
        let long = u32::try_from(1 + prepared.handlers.len() / SHORT).unwrap_or(u32::MAX);
        self.machine_threshold.0.saturating_mul(long).saturating_mul(1 << (prepared.heat.all.borrow().len() - 1).min(8))
    }

    /// How long before it is compiled a function starts to note whom it calls.
    fn last_look(&self) -> u32 {
        (self.machine_threshold.0 / 4).min(100)
    }

    /// Where the machine code of the function is from, unless a debugger is to see each instruction.
    fn shelf_of<'l>(&self, loaded: &'l Loaded) -> Option<&'l Arc<dyn Shelf>> {
        loaded.script()?.shelf.as_ref().filter(|_| self.debug.is_none())
    }

    /// Whether the calls of a function can go without a frame, as far as that is not up to its instructions.
    fn merges(loaded: &Loaded, prepared: &ExecutionData) -> bool {
        !(loaded.class_constructor || loaded.wraps_this.get() || loaded.generator || loaded.asynchronous || prepared.keeps_args)
    }

    /// The first register of the window for a getter that machine code of a function calls: after the function's own.
    fn getter_window(code: &Code) -> usize {
        usize::from(code.registers).max(2 + usize::from(code.params))
    }

    /// Adds the small functions that calls of the one with `prepared` went to, which is at `by`, and those that calls of these did if there may be `more`
    /// levels. `kept` is as for [`Source::new`].
    fn callees<'l>(&'l self, to: &mut Vec<Called>, all: &mut Vec<(&'l Loaded, &'l ExecutionData)>, (by, more): (Option<usize>, usize), (insns, prepared): (&[Insn], &ExecutionData), mut kept: Option<&mut crate::Relied>) {
        /// The most instructions of one, and of one that is called less often than its caller.
        const SMALL: [usize; 2] = [100, 20];
        /// The most functions for one.
        const MOST: usize = 64;
        let often = self.last_look() / 2;
        // What is kept for another run has one function for each call.
        let several = kept.is_some();
        let calls = prepared.calls.get().into_iter().flatten().filter(|(_, seen)| several || seen.seen() != ic::CallSeen::Many).flat_map(|(pc, seen)| seen.targets().map(|(func, bound)| (*pc, func, bound, seen.count() < often)));
        let gets = insns.iter().zip(0..).filter(|(w, _)| matches!(w.op(), Some(Op::GetNamed | Op::SetNamed | Op::SetNamedSloppy)));
        let getters = gets.filter_map(|(_, pc)| Some((pc, prepared.property_ic(pc as usize)))).filter(|(_, ic)| matches!(ic.hint(), Hint::Accessor { .. }));
        for (pc, func, bound, seldom) in calls.chain(getters.filter_map(|(pc, ic)| Some((pc, ic.called()?, false, false)))) {
            let Some(loaded) = self.live_function(func) else { continue };
            let most = SMALL[usize::from(seldom)];
            let Some(prepared) = loaded.prepared.get().filter(|p| p.handlers.len() <= most && Self::merges(loaded, p)) else { continue };
            // One that calls itself would come up again and again.
            let mut above = by;
            let twice = loop {
                let Some(i) = above else { break false };
                if core::ptr::eq(all[i].0, loaded) {
                    break true;
                }
                above = to[i].by;
            };
            if twice || to.len() >= MOST {
                continue;
            }
            to.push(Called { pc, by, bound, source: Source::new(self, loaded, prepared, kept.as_deref_mut()) });
            all.push((loaded, prepared));
            if more > 0 {
                self.callees(to, all, (Some(to.len() - 1), more - 1), (&loaded.bytecode().insns, prepared), kept.as_deref_mut());
            }
        }
    }

    /// So many times hot, a function is compiled whatever patience there is left for others: one long loop would take all of it, in the interpreter.
    const ENOUGH: u8 = 8;

    /// Takes a function that is hot a step further. Functions whose machine code is kept are compiled after half the calls and without
    /// patience: it is for the next time as well.
    #[cold]
    fn hot(&self, loaded: &Loaded, prepared: &ExecutionData) {
        let heat = &prepared.heat;
        if matches!(*heat.stage.borrow(), Stage::New) {
            let machine = self.shelf_of(loaded).and_then(|shelf| shelf.find(loaded.bytecode()));
            let found = machine.is_some();
            let made = Arc::new(OnceBox::default());
            made.get_or_init(|| machine);
            heat.stage.replace(if found { Stage::Asked(made) } else { Stage::Interpreted });
            if !found && self.machine_threshold.0 > 1 {
                if self.wasm_tier.is_some() && self.debug.is_none() {
                    prepared.watch();
                }
                let early = if self.shelf_of(loaded).is_some() { self.machine_threshold.0 / 2 } else { 0 };
                heat.count.set(1 + self.last_look() + early);
                return heat.seen.set(heat.count.get());
            }
        } else if let Some(left) = self.patience.get().checked_sub(1).filter(|_| heat.waits.get() < Self::ENOUGH && self.shelf_of(loaded).is_none()) {
            heat.count.set(0);
            heat.waits.set(heat.waits.get() + 1);
            return self.patience.set(left);
        }
        heat.count.set(0);
        if matches!(*heat.stage.borrow(), Stage::Interpreted) {
            if prepared.calls.get().is_none() && self.machine_threshold.0 > 1 {
                prepared.record_calls(loaded.bytecode());
                return heat.count.set(self.machine_threshold.0 - self.last_look());
            }
            self.ask(loaded, prepared);
        }
        self.take_up(loaded, prepared);
    }

    /// Has the function compiled.
    fn ask(&self, loaded: &Loaded, prepared: &ExecutionData) {
        let heat = &prepared.heat;
        heat.used.set(true);
        heat.looks.set(0);
        let made = Arc::new(OnceBox::default());
        let sites = heat.all.borrow().iter().flat_map(|m| m.get()).flatten().map(|m| m.sites.len()).sum();
        /// A function that was compiled so often is one for which little stays as it was.
        const VERSIONS: usize = 32;
        // What is kept for another run would be wrong there.
        let trusts = TRUSTS.load(core::sync::atomic::Ordering::Relaxed) && self.shelf_of(loaded).is_none() && heat.all.borrow().len() < VERSIONS;
        let mut kept = trusts.then(crate::Relied::default);
        let source = Source::new(self, loaded, prepared, kept.as_mut());
        let (mut callees, mut all) = (Vec::new(), Vec::new());
        // Each level is a frame that may have to be opened.
        let more = if trusts { MachineCtx::SPARE - 2 } else { 0 };
        self.callees(&mut callees, &mut all, (None, more), (&loaded.bytecode().insns, prepared), kept.as_mut());
        let mut reaches = 0;
        let mut calls = (0, Vec::new());
        if let Some(kept) = kept {
            let mut records = Vec::new();
            heat.merged.replace(all.iter().map(|(loaded, _)| loaded.id).collect());
            for (which, (loaded, prepared)) in (0..).zip([(loaded, prepared)].into_iter().chain(all)) {
                let insns = &loaded.bytecode().insns;
                for (pc, seen) in prepared.calls.get().into_iter().flatten() {
                    let w = insns[*pc as usize];
                    if matches!(seen.seen(), ic::CallSeen::Function(_) | ic::CallSeen::Bound(_)) && matches!(w.op(), Some(Op::Call | Op::CallNamed)) {
                        calls.1.push((which, *pc));
                        records.push(Direct::new(*pc, w));
                    }
                }
            }
            if !records.is_empty() {
                let new: Arc<[Direct]> = records.into();
                calls.0 = new.as_ptr().expose_provenance();
                self.callees.calls.borrow_mut().push(Arc::clone(&new));
                heat.calls.borrow_mut().push(new);
            }
            if !kept.reaches.is_empty() {
                let new = ic::Reaches::new(kept.reaches);
                reaches = new.address();
                heat.reaches.borrow_mut().push(new);
            }
            let mut all = heat.kept.borrow_mut();
            all.shapes.extend(kept.shapes);
            all.codes.extend(kept.codes);
        }
        heat.unrun.set(source.unrun.len());
        heat.missed_then.set(source.missed.len());
        heat.misses.set(0);
        heat.apart.set(false);
        heat.guesses.set(trusts);
        let job = MachineJob { shelf: self.shelf_of(loaded).cloned(), source, callees, sites, reaches, calls, made: Arc::clone(&made) };
        heat.stage.replace(match self.wasm_tier.as_ref().filter(|_| self.debug.is_none()) {
            Some(t) if t.script(job) => Stage::Asked(made),
            _ => Stage::Never,
        });
    }

    /// Has the function use the machine code it was compiled to, if that is there.
    fn take_up(&self, loaded: &Loaded, prepared: &ExecutionData) {
        let heat = &prepared.heat;
        let mut stage = heat.stage.borrow_mut();
        let Stage::Asked(made) = &*stage else { return };
        let next = match made.get() {
            // Look again before long, and later each time. There may be hundreds of others before it that hardly run any more.
            None => {
                let looks = heat.looks.get();
                heat.looks.set((looks + 1).min(8));
                heat.count.set(self.machine_threshold.0.saturating_sub(16 << looks));
                if looks > 0 && let Some(t) = self.wasm_tier.as_ref() {
                    t.hurry(MachineJob::key_of(made));
                }
                return;
            }
            Some(None) => Stage::Never,
            Some(Some(machine)) => {
                let entries = machine.entries.iter().copied().chain(core::iter::repeat(Machine::NO_ENTRY));
                for ((handler, entry), &w) in prepared.handlers.iter().zip(entries).zip(&loaded.bytecode().insns) {
                    if entry != Machine::NO_ENTRY {
                        handler.set(interp::HandlerIndex::MACHINE);
                    } else if handler.get() == interp::HandlerIndex::MACHINE {
                        handler.set(interp::HandlerIndex::of(w, prepared.records.get()));
                    }
                }
                heat.enter.set(Some(machine.enter));
                self.launcher.set(Some(machine.launcher));
                let registers = prepared.params.checked_add(2).map(|n| n.max(prepared.registers));
                heat.registers.set(registers.unwrap_or(0));
                loaded.lead_there(prepared);
                heat.entries.set(&raw const *machine.entries);
                let mut all = heat.all.borrow_mut();
                all.push(Arc::clone(made));
                let mut machines = all.iter().flat_map(|m| m.get()).flatten();
                if all.len() == 1 {
                    heat.sites.set(machine.sites.as_ptr());
                } else {
                    // SAFETY: the machine code that has the executor do this reads nothing there meanwhile.
                    unsafe { self.callees.forget() };
                    // The older code goes on with the numbers it knows.
                    let sites: Box<[Site]> = machines.by_ref().flat_map(|m| &m.sites).map(Site::again).collect();
                    heat.sites.set(sites.as_ptr());
                    heat.all_sites.replace(sites);
                }
                Stage::Made
            }
        };
        *stage = next;
    }

    /// Runs machine code from the instruction at hand, one of its entries.
    #[inline]
    pub(crate) fn run_machine<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, loaded: &Loaded, prepared: &ExecutionData, budget: &mut Budget<'_>) -> Result<Flow<'scope>, Error> {
        let next = prepared.heat.entry(st.f().insn);
        debug_assert!(next.is_some(), "an entry of machine code");
        let launcher = self.launcher.get().expect("came with the machine code");
        let mut ctx = MachineCtx::new(self, launcher, a, st, prepared, budget);
        ctx.next = next;
        // SAFETY: `ctx` refers to what lives until this returns, and until then nothing else uses that. `next` is of the last frame.
        let same = unsafe {
            while let Some(next) = ctx.next.take() {
                let a = &*ctx.a.cast::<Scope<'_, '_>>();
                ctx.launch(self, a, launcher, next);
            }
            let st = &mut *ctx.st.cast::<State<'scope>>();
            // All in between used what they needed.
            let top = st.frames.last().map_or(0, |f| f.top);
            st.regs.resize(top, j8framework::Value::Undefined);
            st.frames.last().is_some_and(|f| core::ptr::eq::<Loaded>(f.loaded.get(), loaded))
        };
        // The interpreter goes on where the last instruction it ran for the machine code left off.
        let left = match ctx.left.take().unwrap_or(Ok(Flow::Next)) {
            // It may be in another function by now.
            Ok(Flow::Next) if !same => Ok(Flow::Turn),
            left => left,
        };
        // SAFETY: the value is of this scope: `Executor::machine_step` got it from the same `a`.
        left.map(|flow| unsafe { core::mem::transmute::<Flow<'static>, Flow<'scope>>(flow) })
    }

    /// Has `run` do instruction `pc` of the running function for machine code; `turns`: whether it may go to another frame.
    ///
    /// # Safety
    /// The machine code hands back the context it got from `run_machine`, whose references nobody uses meanwhile.
    #[expect(clippy::inline_always, reason = "each operation has its own")]
    #[inline(always)]
    unsafe fn for_machine(
        ctx: *mut MachineCtx,
        pc: u32,
        turns: bool,
        run: impl for<'scope> FnOnce(&Executor<'_>, &mut Scope<'scope, '_>, &mut State<'scope>, &Loaded, &ExecutionData, Insn, &mut Budget<'_>) -> Result<Flow<'scope>, Error>,
    ) -> u32 {
        // SAFETY: the caller's.
        unsafe {
            let ctx = &mut *ctx;
            let exe = &*ctx.exe.cast::<Executor<'_>>();
            let a = &mut *ctx.a.cast::<Scope<'_, '_>>();
            let st = ctx.state();
            let budget = &mut *ctx.budget.cast::<Budget<'_>>();
            let (loaded, prepared) = ctx.running();
            let at = pc as usize;
            let f = st.f_mut();
            (f.insn, f.pc) = (at, at + 1);
            let r = run(exe, a, st, loaded, prepared, loaded.bytecode().insns[at], budget);
            if matches!(r, Ok(Flow::Next)) && a.mc.generation() == ctx.generation {
                // A call may have made room for more registers.
                if !ctx.follows(st) {
                    return MachineCtx::LEAVE;
                }
                return if st.f().pc == at + 1 { MachineCtx::NEXT } else { MachineCtx::JUMPED };
            }
            if turns && matches!(r, Ok(Flow::Turn)) && ctx.turn(exe, a, st, budget) {
                return MachineCtx::LEAVE;
            }
            ctx.left = Some(core::mem::transmute::<Result<Flow<'_>, Error>, Result<Flow<'static>, Error>>(r));
            MachineCtx::LEAVE
        }
    }

    native! {
        /// Has the interpreter run instruction `pc`, of operation `OP`, for machine code.
        fn machine_step[const OP: u16](ctx: *mut MachineCtx, pc: u32) -> u32 {
            // SAFETY: the machine code's.
            unsafe { Self::for_machine(ctx, pc, const { interp::turns(OP) }, |exe, a, st, loaded, prepared, w, budget| exe.step_op::<OP, false>(a, st, loaded, prepared, w, budget)) }
        }
    }

    /// As [`Self::for_machine`] for what may call a function: gives its machine code, for [`MachineCtx::number`], if it has some.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline(never)]
    unsafe fn for_call(ctx: *mut MachineCtx, pc: u32, run: &mut dyn for<'scope> FnMut(&Executor<'_>, &mut Scope<'scope, '_>, &mut State<'scope>, &Loaded, &ExecutionData, Insn, &mut Budget<'_>) -> Result<Flow<'scope>, Error>) -> usize {
        // SAFETY: the caller's.
        unsafe {
            let ctx = &mut *ctx;
            let before = ctx.frame;
            let status = Self::for_machine(ctx, pc, true, |exe, a, st, loaded, prepared, w, budget| run(exe, a, st, loaded, prepared, w, budget));
            if status != MachineCtx::LEAVE {
                return status as usize;
            }
            let Some((enter, number)) = ctx.next else { return status as usize };
            let st = &mut *ctx.st.cast::<State<'_>>();
            let (here, _) = (*ctx.a.cast::<Scope<'_, '_>>()).stack_left();
            if !ctx.follows(st) || ctx.frame != before.add(1) || here < ctx.stack {
                return status as usize;
            }
            ctx.next = None;
            (ctx.number, ctx.prepared) = (number, ctx.running().1);
            enter.0.get()
        }
    }

    /// Opens a frame for a function that has machine code, called by machine code. `base` is where its registers are to be, with
    /// the arguments in place. With `NEW` it is constructed, and `this` is `new.target`. None, and nothing is done, if it takes more than that.
    ///
    /// # Safety
    /// As for [`Self::for_machine`]. `base` is not above the end of the running frame.
    #[expect(clippy::too_many_arguments, reason = "the parts of a call")]
    #[inline]
    unsafe fn open_known<'scope, const NEW: bool>(ctx: &mut MachineCtx, pc: usize, base: usize, [callee, this]: [j8framework::Value<'scope>; 2], argc: usize, ret: usize) -> Option<Enter> {
        // SAFETY: the caller's.
        let (exe, a, st, budget) = unsafe { (&*ctx.exe.cast::<Executor<'_>>(), &mut *ctx.a.cast::<Scope<'scope, '_>>(), ctx.state(), &mut *ctx.budget.cast::<Budget<'_>>()) };
        let closure = callee.as_object()?.closure()?;
        let loaded = exe.code(&closure);
        let prepared: &ExecutionData = loaded.prepared.get()?;
        let enter = prepared.heat.enter.get()?;
        if !prepared.heat.used.replace(true) {
            loaded.lead_there(prepared);
        }
        let registers = usize::from(prepared.heat.registers.get());
        let top = base + registers;
        budget.charge(exe.owed.take());
        // SAFETY: the frames' room is one.
        let common = unsafe { ctx.frame.add(1) }.cast_const() < ctx.frames && budget.tick > 0 && !budget.interrupted;
        let fits = registers > 0 && (NEW || !loaded.class_constructor && !(loaded.wraps_this.get() && this.as_object().is_none() && !this.is_nullish()));
        if !common || !fits || st.regs.capacity() < top + MachineCtx::MERGED || a.stack_left().0 < ctx.stack {
            return None;
        }
        let (mut receiver, mut side) = (this, Frame::NO_HEADER);
        if !NEW && loaded.wraps_this.get() && this.is_nullish() {
            receiver = a.context.global_this().into();
        }
        if NEW {
            receiver = Self::receiver(exe, a, loaded, this)?;
            side = st.side.len();
            // One by one, as a copy of so few costs more than all else here.
            st.side.push(this);
            st.side.push(receiver);
        }
        if prepared.keeps_args {
            if !NEW {
                side = st.side.len();
                st.side.push(j8framework::Value::Undefined);
                st.side.push(j8framework::Value::Uninit);
            }
            // SAFETY: they are in place, which is not above the registers in use.
            let args = unsafe { core::slice::from_raw_parts(st.regs.as_ptr().add(base + 2), argc) };
            st.side.extend_from_slice(args);
        }
        budget.tick -= 2 * MachineCtx::TURN;
        // SAFETY: machine code runs in a frame. There is room, as was asked, and the function writes its registers before anything looks at them.
        unsafe {
            let f = &mut *ctx.frame;
            (f.insn, f.pc) = (pc, pc + 1);
            let window = st.regs.as_mut_ptr().add(base);
            window.write(callee);
            window.add(1).write(receiver);
            ctx.frame = ctx.frame.add(1);
            ctx.frame.write(Frame { func: closure.func, loaded: loaded.into(), pc: 1, insn: 0, base, top, ret, side, argc, construct: NEW });
            ctx.top = ctx.top.max(window.add(registers).cast());
        }
        (ctx.number, ctx.prepared) = (Machine::CALLED, prepared);
        Some(enter)
    }

    /// The object that the constructor `loaded` makes for `new_target`, or the hole if a parent makes it. None if it takes more than the common case.
    #[inline]
    fn receiver<'scope>(exe: &Executor<'_>, a: &Scope<'scope, '_>, loaded: &Loaded, new_target: j8framework::Value<'scope>) -> Option<j8framework::Value<'scope>> {
        if loaded.derived {
            return Some(j8framework::Value::Uninit);
        }
        let prototype = loaded.prototype.get().filter(|_| loaded.constructs || loaded.class_constructor)?;
        let class = new_target.as_object()?;
        let proto = match prototype.get(class) {
            Some(proto) => proto.as_object()?,
            // Many classes may extend this one.
            None if class.has_ordinary_properties() => class.props().read_data(class.props().position("prototype")?)?.as_object()?,
            None => return None,
        };
        Some(j8framework::ObjectData::ordinary(a.mc, Some(proto), exe.instance_size(loaded, class)).into())
    }

    /// The running frame's first register, and the two registers of its window `win`.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline]
    unsafe fn callee<'scope>(ctx: &MachineCtx, win: usize) -> (usize, [j8framework::Value<'scope>; 2]) {
        // SAFETY: the caller's. Machine code runs in a frame, whose registers these are.
        unsafe {
            let base = (*ctx.frame).base;
            let window = ctx.regs.add(base + win).cast::<j8framework::Value<'scope>>();
            (base, [*window, *window.add(1)])
        }
    }

    /// The call if it is one of a function that is not JavaScript, which needs no frame. None if it is not.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline]
    unsafe fn call_native(ctx: &mut MachineCtx, pc: usize, win: usize, argc: usize, ret: usize) -> Option<usize> {
        // SAFETY: the caller's.
        let (exe, a, st, budget) = unsafe { (&*ctx.exe.cast::<Executor<'_>>(), &mut *ctx.a.cast::<Scope<'_, '_>>(), ctx.state(), &mut *ctx.budget.cast::<Budget<'_>>()) };
        let level = st.level() + 1;
        let f = st.f_mut();
        let (base, ret) = (f.base + win, f.base + ret);
        (f.insn, f.pc) = (pc, pc + 1);
        let (callee, this) = (st.regs[base], st.regs[base + 1]);
        let o = callee.as_object()?;
        let args = base + 2..base + 2 + argc;
        if level >= crate::STACK_LIMIT {
            return None;
        }
        let made = match o.native() {
            Some(native) if native.forward == j8framework::Forward::No => exe.native_at(a, level, j8framework::Value::Undefined, |a| (native.f)(a, this, &st.regs[args])),
            Some(_) => return None,
            None if o.closure().is_some() => return None,
            None => {
                let (f, _) = o.native_closure()?;
                exe.native_at(a, level, j8framework::Value::Undefined, |a| f(a, o, this, &st.regs[args]))
            }
        };
        // SAFETY: the caller's.
        Some(unsafe { Self::native_done(ctx, pc, made, ret) })
    }

    /// What machine code does after a native function that it called.
    ///
    /// # Safety
    /// As for [`Self::for_machine`]. Register `ret` of the execution is there.
    #[inline]
    unsafe fn native_done<'scope>(ctx: &mut MachineCtx, pc: usize, made: Result<j8framework::Value<'scope>, Error>, ret: usize) -> usize {
        // SAFETY: the caller's.
        let (a, st, budget) = unsafe { (&*ctx.a.cast::<Scope<'scope, '_>>(), ctx.state(), &mut *ctx.budget.cast::<Budget<'_>>()) };
        debug_assert_eq!((st.f().insn, st.f().pc), (pc, pc + 1), "the interpreter would go on from elsewhere");
        let left = match made {
            Ok(v) => {
                st.regs[ret] = v;
                if !budget.stop.is_urgent() && a.mc.generation() == ctx.generation {
                    return MachineCtx::NEXT as usize;
                }
                Self::served(budget, Ok(Flow::Next))
            }
            Err(e) => Err(e),
        };
        ctx.left = Some(left);
        MachineCtx::LEAVE as usize
    }

    /// What `getter` gives for `o` if that takes no call, or else [`ValueBits::UNINIT`].
    #[inline]
    fn without_call<'scope>(&self, a: &Scope<'scope, '_>, o: JsObject<'scope>, getter: JsObject<'scope>) -> u64 {
        let v = match getter.native() {
            Some(native) => native.reads.of(o).map(Into::into),
            None => self.lookups.constant(a.mc.generation(), o, getter).or_else(|| self.given(a, getter, o)),
        };
        v.map_or(ValueBits::UNINIT, j8framework::Value::bits)
    }

    /// What instruction `pc` of the running function, a [`Op::GetNamed`], is for in `o`, if that is known.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline]
    unsafe fn found_at<'scope>(ctx: &MachineCtx, o: JsObject<'scope>, pc: u32) -> Option<Found<'scope>> {
        // SAFETY: the caller's.
        let (exe, a, (loaded, prepared)) = unsafe { (&*ctx.exe.cast::<Executor<'_>>(), &*ctx.a.cast::<Scope<'scope, '_>>(), ctx.running()) };
        let ic = prepared.property_ic(pc as usize);
        let name = prepared.property_name(exe, pc as usize, Self::name_at(loaded, usize::from(loaded.bytecode().insns.get(pc as usize)?.b())));
        let near = if ic.met_many() { exe.lookups.near(o, name) } else { None };
        if near.is_some() {
            return near;
        }
        if let Some(found) = ic.accessor(o) {
            exe.lookups.keep_found(ic, o, name);
            return Some(found.get.map_or(Found::Value(j8framework::Value::Undefined), Found::Getter));
        }
        if let Some(v) = ic.get(o) {
            exe.lookups.keep_found(ic, o, name);
            return Some(Found::Value(v));
        }
        exe.lookups.get(a, ic, o, name)
    }

    /// As [`Self::unwrap_call`], for the window of the running frame.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline]
    unsafe fn unwrap_for_machine(ctx: &mut MachineCtx, win: usize, argc: usize) -> Option<usize> {
        // SAFETY: the caller's. No more registers are used than there is room for, so that they stay where they are.
        unsafe {
            let (base, [callee, _]) = Self::callee(ctx, win);
            if callee.as_object()?.closure().is_some() {
                return None;
            }
            let st = ctx.state();
            let limit = st.regs.capacity();
            let count = Self::unwrap_call(&mut st.regs, base + win, argc, limit);
            ctx.top = ctx.top.max(st.regs.as_mut_ptr_range().end.cast());
            count
        }
    }

    native! {
        /// See [`Helpers::call`].
        fn machine_call[](ctx: *mut MachineCtx, pc: u32, win: u32, argc: u32, ret: u32) -> usize {
            let (win, mut argc, ret) = (win as usize, argc as usize, ret as usize);
            // SAFETY: the machine code's.
            unsafe {
                if let Some(status) = Self::call_native(&mut *ctx, pc as usize, win, argc, ret) {
                    return status;
                }
                if let Some(count) = Self::unwrap_for_machine(&mut *ctx, win, argc) {
                    argc = count;
                    let closure = Self::callee(&*ctx, win).1[0].as_object().is_some_and(|o| o.closure().is_some());
                    if !closure && let Some(status) = Self::call_native(&mut *ctx, pc as usize, win, argc, ret) {
                        return status;
                    }
                }
                let (base, callee) = Self::callee(&*ctx, win);
                if let Some(enter) = Self::open_known::<false>(&mut *ctx, pc as usize, base + win, callee, argc, base + ret) {
                    return enter.0.get();
                }
                Self::for_call(ctx, pc, &mut |exe, a, st, _, _, _, budget| {
                    let (callee, this) = (st.regs[base + win], st.regs[base + win + 1]);
                    Self::served(budget, exe.call_from(a, st, callee, this, crate::Args::Regs { first: base + win + 2, count: argc }, base + win, base + ret))
                })
            }
        }
    }

    native! {
        /// See [`Helpers::construct`].
        fn machine_construct[](ctx: *mut MachineCtx, pc: u32, win: u32, argc: u32, ret: u32) -> usize {
            let (win, argc, ret) = (win as usize, argc as usize, ret as usize);
            // SAFETY: the machine code's.
            unsafe {
                let (base, callee) = Self::callee(&*ctx, win);
                match Self::open_known::<true>(&mut *ctx, pc as usize, base + win, callee, argc, base + ret) {
                    Some(enter) => enter.0.get(),
                    None => Self::for_call(ctx, pc, &mut |exe, a, st, loaded, prepared, w, budget| exe.step_op::<{ Op::Construct.code() }, false>(a, st, loaded, prepared, w, budget)),
                }
            }
        }
    }

    native! {
        /// See [`Helpers::getter`].
        fn machine_getter[](ctx: *mut MachineCtx, pc: u32, x: u32, registers: u32, ret: u32) -> usize {
            // SAFETY: the machine code's.
            unsafe {
                let (base, [of, _]) = Self::callee(&*ctx, (x & !Helpers::IN_PLACE) as usize);
                let top = base + registers as usize;
                let getter = match of.as_object().and_then(|o| Self::found_at(&*ctx, o, pc)) {
                    Some(Found::Getter(getter)) => Some(getter),
                    Some(Found::Value(v)) => {
                        // The interpreter goes on from here if a collection is due.
                        let frame = (*ctx).state().f_mut();
                        (frame.insn, frame.pc) = (pc as usize, pc as usize + 1);
                        return Self::native_done(&mut *ctx, pc as usize, Ok(v), base + ret as usize);
                    }
                    None => None,
                };
                let Some(getter) = getter else {
                    return Self::for_machine(ctx, pc, false, |exe, a, st, loaded, prepared, w, budget| exe.step_op::<{ Op::GetNamed.code() }, false>(a, st, loaded, prepared, w, budget)) as usize;
                };
                if let Some((f, _)) = getter.native_closure() {
                    let (exe, a, st) = (&*(*ctx).exe.cast::<Executor<'_>>(), &mut *(*ctx).a.cast::<Scope<'_, '_>>(), (*ctx).state());
                    let level = st.level() + 1;
                    if level < crate::STACK_LIMIT {
                        let frame = st.f_mut();
                        (frame.insn, frame.pc) = (pc as usize, pc as usize + 1);
                        let made = exe.native_at(a, level, j8framework::Value::Undefined, |a| f(a, getter, of, &[]));
                        return Self::native_done(&mut *ctx, pc as usize, made, base + ret as usize);
                    }
                }
                match Self::open_known::<false>(&mut *ctx, pc as usize, top, [getter.into(), of], 0, base + ret as usize) {
                    Some(enter) => enter.0.get(),
                    None => {
                        let [getter, of] = [getter.into(), of].map(j8framework::Value::bits);
                        // The values are of the scope that runs.
                        Self::for_call(ctx, pc, &mut |exe, a, st, _, _, _, budget| {
                            Self::served(budget, exe.call_from(a, st, j8framework::Value::from_bits(getter), j8framework::Value::from_bits(of), crate::Args::Values(&[]), top, base + ret as usize))
                        })
                    }
                }
            }
        }
    }

    native! {
        /// See [`Helpers::find`].
        fn machine_find[](ctx: *mut MachineCtx, pc: u32, of: u64) -> u64 {
            // SAFETY: the machine code's, which gives a value.
            let (exe, a, loaded, prepared, of) = unsafe {
                let ctx = &*ctx;
                let (loaded, prepared) = ctx.running();
                (&*ctx.exe.cast::<Executor<'_>>(), &*ctx.a.cast::<Scope<'_, '_>>(), loaded, prepared, j8framework::Value::from_bits(of))
            };
            let Some(w) = loaded.bytecode().insns.get(pc as usize) else { return ValueBits::UNINIT };
            let name = Self::name_at(loaded, usize::from(if w.op() == Some(Op::CallNamed) { w.d() } else { w.b() }));
            let number = prepared.property_name(exe, pc as usize, name);
            let ic = prepared.property_ic(pc as usize);
            if let Some(o) = of.as_object().filter(|_| ic.met_many()) && let Some(found) = exe.lookups.near(o, number) {
                return match found {
                    Found::Value(v) => {
                        exe.lookups.share(o, number, name);
                        v.bits()
                    }
                    Found::Getter(getter) => exe.without_call(a, o, getter),
                };
            }
            let o = match of.kind() {
                ValueKind::Object(o) => o,
                ValueKind::String(_) => return ic.string_value(a.context.string_proto).map_or(ValueBits::UNINIT, j8framework::Value::bits),
                _ => return ValueBits::UNINIT,
            };
            if name == "length" && let Some(v) = exe.lookups.length(a.mc, o) {
                return v.bits();
            }
            if let Some(v) = ic.keep_export(a.mc, o, name) {
                return v.bits();
            }
            if let Some(v) = ic.get(o) {
                exe.lookups.keep_found(ic, o, number);
                exe.lookups.share(o, number, name);
                return v.bits();
            }
            if ic.absent(o) {
                exe.lookups.keep_found(ic, o, number);
                exe.lookups.share(o, number, name);
                return ValueBits::UNDEFINED;
            }
            if let Some(getter) = ic.accessor(o).and_then(|found| found.get) {
                return exe.without_call(a, o, getter);
            }
            match exe.lookups.get(a, ic, o, number) {
                Some(Found::Value(v)) => {
                    exe.lookups.share(o, number, name);
                    v.bits()
                }
                Some(Found::Getter(getter)) => exe.without_call(a, o, getter),
                None => ValueBits::UNINIT,
            }
        }
    }

    native! {
        /// See [`Helpers::quick`].
        fn machine_quick[](ctx: *mut MachineCtx, argc: u32, window: u64) -> u64 {
            // SAFETY: the machine code's, whose window has the callee, the receiver and that many arguments. A quick function runs no script, so that
            // the registers stay where they are.
            let window = unsafe { core::slice::from_raw_parts(core::ptr::with_exposed_provenance::<j8framework::Value<'_>>(usize::try_from(window).unwrap_or(0)), 2 + argc as usize) };
            let [callee, this, args @ ..] = window else { return ValueBits::UNINIT };
            let Some(native) = callee.as_object().and_then(|o| o.native()) else { return ValueBits::UNINIT };
            if native.asks != j8framework::Asks::Nothing
                && let [key, ..] = args
                && let Some(answer) = native.asks.answer(*this, *key)
            {
                return answer.bits();
            }
            // SAFETY: as above.
            let a = unsafe { &mut *(*ctx).a.cast::<Scope<'_, '_>>() };
            native.quick.and_then(|quick| quick(a, *this, args)).map_or(ValueBits::UNINIT, j8framework::Value::bits)
        }
    }

    native! {
        /// See [`Helpers::length`].
        fn machine_length[](ctx: *mut MachineCtx, pc: u32, of: u64) -> u64 {
            // SAFETY: the machine code's, which gives a value.
            let (exe, prepared, of) = unsafe {
                let ctx = &*ctx;
                (&*ctx.exe.cast::<Executor<'_>>(), ctx.running().1, j8framework::Value::from_bits(of))
            };
            let Some(o) = of.as_object() else { return 0 };
            if !prepared.property_ic(pc as usize).reads_length(o) && !ic::Ic::has_plain_length(o) {
                return 0;
            }
            exe.views.keep(o).map_or(0, |view| view.expose_provenance() as u64)
        }
    }

    /// Returns to a caller that waits in machine code.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline]
    unsafe fn return_known(ctx: &mut MachineCtx, from: usize) -> Option<()> {
        if ctx.frame == ctx.floor {
            return None;
        }
        // SAFETY: the caller's. The running frame's registers are there, and below that frame is the caller's, whose the result's register is.
        unsafe {
            let (st, f) = (ctx.state(), *ctx.frame);
            let mut v = st.regs[f.base + from];
            if f.construct {
                let (loaded, _) = ctx.running();
                match v.as_object() {
                    None => {
                        v = f.constructed(&st.side);
                        loaded.note_instance(v.as_object().filter(|_| !loaded.derived)?);
                    }
                    Some(o) if loaded.derived => loaded.note_instance(o),
                    Some(_) => {}
                }
            }
            st.regs[f.ret] = v;
            st.side.truncate(f.side);
            ctx.came = v.bits();
            ctx.frame = ctx.frame.sub(1);
        }
        Some(())
    }

    /// Any other return.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline(never)]
    unsafe fn return_slowly(ctx: *mut MachineCtx, pc: u32, from: u32) -> usize {
        // SAFETY: the caller's.
        unsafe {
            let here = &mut *ctx;
            let f = *here.frame;
            // What a native function called.
            if here.frame.cast_const() == here.bottom && !f.construct {
                let st = here.state();
                let v = st.regs[f.base + from as usize];
                let flow = st.returned(v);
                here.left = Some(Ok(core::mem::transmute::<Flow<'_>, Flow<'static>>(flow)));
                return MachineCtx::LEAVE as usize;
            }
        }
        // SAFETY: the caller's.
        unsafe { Self::for_machine(ctx, pc, true, |exe, a, st, loaded, prepared, w, budget| exe.step_op::<{ Op::Return.code() }, false>(a, st, loaded, prepared, w, budget)) as usize }
    }

    native! {
        /// See [`Helpers::leave`].
        fn machine_return[](ctx: *mut MachineCtx, pc: u32, from: u32) -> usize {
            // SAFETY: the machine code's.
            unsafe {
                match Self::return_known(&mut *ctx, from as usize) {
                    Some(()) => MachineCtx::NEXT as usize,
                    None => Self::return_slowly(ctx, pc, from),
                }
            }
        }
    }

    native! {
        /// See [`Helpers::site`].
        fn machine_site[](ctx: *mut MachineCtx, number: u32, win: u32) -> usize {
            // SAFETY: the machine code's, which has a site of that number.
            unsafe {
                let ctx = &*ctx;
                let site = &*ctx.running().1.heat.sites.get().add(number as usize);
                let exe = &*ctx.exe.cast::<Executor<'_>>();
                let (_, [callee, _]) = Self::callee(ctx, win as usize);
                let closure = callee.as_object().and_then(|o| o.closure());
                let loaded = closure.map(|c| exe.code(&c));
                let merged = loaded.and_then(|l| Some((l, l.prepared.get().filter(|p| Self::merges(l, p))?))).filter(|(l, _)| site.is_for(l.body().code.get().expect("it is prepared")));
                site.code.set(None);
                site.callee.set(Callee::NONE);
                match (closure, merged) {
                    _ if site.left.get() >= Site::LEAVES => site.generation.set(ctx.generation),
                    (Some(closure), Some((_, prepared))) if closure.code.is_some() => {
                        // It runs without anybody else knowing.
                        prepared.heat.used.set(true);
                        site.code.set(closure.code);
                        site.closure.set(callee.as_object().and_then(|o| o.get().closure_place()).map_or(0, |place| place.expose_provenance()));
                        site.callee.set(callee.bits());
                        site.ics.set(prepared.ics.as_ptr());
                        site.strings.set(prepared.strings.as_ptr());
                        site.data.set(core::ptr::from_ref::<ExecutionData>(prepared));
                        site.others.set(0);
                        site.generation.set(ctx.generation);
                    }
                    _ => {
                        site.others.set(site.others.get() + 1);
                        if site.others.get() >= Site::OTHERS {
                            site.others.set(0);
                            site.generation.set(ctx.generation);
                        }
                    }
                }
            }
            MachineCtx::NEXT as usize
        }
    }

    native! {
        /// See [`Helpers::spread`].
        fn machine_spread[](ctx: *mut MachineCtx, win: u32, argc: u32) -> usize {
            // SAFETY: the machine code's.
            unsafe {
                let ctx = &mut *ctx;
                let (a, st) = (&*ctx.a.cast::<Scope<'_, '_>>(), ctx.state());
                let first = (*ctx.frame).base + win as usize + 2;
                let limit = st.regs.capacity();
                let placed = Self::spread_in_place(a, &mut st.regs, first, argc as usize, limit);
                ctx.top = ctx.top.max(st.regs.as_mut_ptr_range().end.cast());
                placed.unwrap_or(Helpers::NOT_SPREAD as usize)
            }
        }
    }

    native! {
        /// See [`Helpers::apart`].
        fn machine_apart[](ctx: *mut MachineCtx, pc: u32, number: u32) -> usize {
            // SAFETY: the machine code's, which runs in a frame and has written all registers of the functions at the site and those that it is in.
            unsafe {
                let ctx = &mut *ctx;
                let (outer, prepared) = ctx.running();
                let exe = &*ctx.exe.cast::<Executor<'_>>();
                let st = ctx.state();
                let sites = prepared.heat.sites.get();
                let last = &*sites.add(number as usize);
                let (mut chain, mut levels) = ([number; MachineCtx::SPARE], 1);
                while let up @ 1.. = (*sites.add(chain[levels - 1] as usize)).up {
                    chain[levels] = chain[levels - 1] - up;
                    levels += 1;
                }
                let mut callee = prepared;
                for &number in chain[..levels].iter().rev() {
                    let site = &*sites.add(number as usize);
                    let [win, argc, ret] = Site::window(st.f().loaded.get().bytecode(), site.pc);
                    let f = st.f_mut();
                    (f.insn, f.pc) = (site.pc as usize, site.pc as usize + 1);
                    let (base, ret) = (f.base + win as usize, f.base + ret as usize);
                    let closure = (*st.regs.as_ptr().add(base)).as_object().and_then(|o| o.closure()).expect("the site's function");
                    let loaded = exe.code(&closure);
                    callee = loaded.prepared();
                    let top = base + usize::from(callee.registers).max(2 + usize::from(callee.params));
                    st.regs.set_len(top.max(st.regs.len()));
                    st.frames.push(Frame { func: closure.func, loaded: loaded.into(), pc: 0, insn: 0, base, top, ret, side: Frame::NO_HEADER, argc: argc as usize, construct: false });
                }
                let f = st.f_mut();
                (f.insn, f.pc) = (pc as usize, pc as usize);
                last.left.set(last.left.get() + 1);
                if last.left.get() == Site::LEAVES {
                    last.code.set(None);
                    last.callee.set(Callee::NONE);
                }
                if prepared.heat.guesses.get() {
                    // The next machine code is to know, unless the instruction never ran: then it is known when it has.
                    if callee.handlers[pc as usize].get() != interp::HandlerIndex::UNRUN {
                        callee.heat.missed.borrow_mut().insert(pc);
                    }
                    prepared.heat.apart.set(true);
                    prepared.heat.misses.set(prepared.heat.misses.get() + 1);
                    exe.strayed(outer, prepared);
                }
                ctx.follows(st);
                ctx.left = Some(Ok(Flow::Turn));
            }
            MachineCtx::LEAVE as usize
        }
    }

    native! {
        /// See [`Helpers::stray`].
        fn machine_stray[](ctx: *mut MachineCtx, pc: u32) -> u32 {
            // SAFETY: the machine code's, which runs in a frame.
            unsafe {
                let ctx = &mut *ctx;
                let (loaded, prepared) = ctx.running();
                (&*ctx.exe.cast::<Executor<'_>>()).strayed(loaded, prepared);
                let f = ctx.state().f_mut();
                (f.insn, f.pc) = (pc as usize, pc as usize);
                ctx.left = Some(Ok(Flow::Turn));
            }
            MachineCtx::LEAVE
        }
    }

    native! {
        /// See [`Helpers::misses`].
        fn machine_misses[](ctx: *mut MachineCtx, pc: u32) -> u32 {
            // SAFETY: the machine code's, which runs in a frame.
            unsafe {
                let ctx = &mut *ctx;
                let (loaded, prepared) = ctx.running();
                prepared.heat.misses(pc);
                (&*ctx.exe.cast::<Executor<'_>>()).strayed(loaded, prepared);
            }
            MachineCtx::NEXT
        }
    }

    native! {
        /// See [`Helpers::missed`].
        fn machine_missed[](ctx: *mut MachineCtx, pc: u32) -> u32 {
            // SAFETY: the machine code's, which runs in a frame.
            unsafe {
                let ctx = &mut *ctx;
                let (loaded, prepared) = ctx.running();
                prepared.heat.misses(pc);
                (&*ctx.exe.cast::<Executor<'_>>()).strayed(loaded, prepared);
                // The instruction said where to go on.
                let f = ctx.state().f_mut();
                f.insn = f.pc;
                ctx.left = Some(Ok(Flow::Turn));
            }
            MachineCtx::LEAVE
        }
    }

    /// What runs an operation for machine code.
    pub(crate) const fn step_for<const OP: u16>() -> Step {
        Self::machine_step::<OP>
    }
}

native! {
    /// In place of what the interpreter does not run.
    pub(crate) fn no_step[](_: *mut MachineCtx, _: u32) -> u32 {
        unreachable!("an operation the interpreter runs")
    }
}

/// See [`MachineCtx::steps`]. Machine code asks for no operation that is not in it.
static STEPS: Steps = interp::steps();

impl Source {
    /// The place of the cache of the instruction at `pc`, if it has one.
    pub fn cache(&self, pc: usize) -> Option<u32> {
        self.caches.get(pc).copied().filter(|&i| i != NO_IC)
    }

    /// What the property instruction at `pc` found.
    pub fn hint(&self, pc: usize) -> Hint {
        self.cache(pc).and_then(|i| self.hints.get(i as usize)).copied().unwrap_or(Hint::None)
    }

    /// What the memory of what the instruction at `pc` makes is like, and its place among those, if that is known.
    pub fn image(&self, pc: usize) -> Option<(usize, j8framework::Form)> {
        let at = self.cache(pc)? as usize;
        self.images.get(at).filter(|form| form.kind != j8framework::ImageKind::None).map(|&form| (at, form))
    }

    /// The kind of typed array the instruction at `pc` last found numbers in.
    pub fn kind(&self, pc: usize) -> Option<j8framework::ElementKind> {
        let kind = *self.kinds.get(self.cache(pc)? as usize)?;
        j8framework::ElementKind::ALL.into_iter().find(|k| *k as u8 == kind)
    }
}

impl MachineJob {
    /// Whether the interpreter can run `op` for machine code.
    pub fn has_step(op: Op) -> bool {
        !core::ptr::fn_addr_eq(STEPS[op.code() as usize], no_step as Step)
    }
}

const _: () = {
    const fn send<T: Send + Sync>() {}
    send::<Machine>();
};

/// Of what an instruction for a global variable found.
pub struct GlobalLayout;

impl GlobalLayout {
    pub const SIZE: usize = ic::GlobalIc::SIZE;
    pub const SCOPE: usize = ic::GlobalIc::SCOPE;
    pub const GLOBAL: usize = ic::GlobalIc::GLOBAL;
    pub const GENERATION: usize = ic::GlobalIc::GENERATION;
    pub const PLACE: usize = ic::GlobalIc::PLACE;
    pub const WRITABLE: usize = ic::GlobalIc::WRITABLE;
}

/// Which of the caches' fields machine code reads.
pub struct CacheLayout;

impl CacheLayout {
    pub const fn given(above: u8, slot: u16, gives: Gives) -> u64 {
        ic::Ic::given(above, slot, gives)
    }

    pub const PROPERTY: usize = size_of::<ic::Ic>();
    /// Where the shapes of the prototypes are: the address of the memory with them, and where in that.
    pub const PROPERTY_FAR: usize = ic::Ic::FAR_OFFSET;
    pub const FAR_CHAIN: usize = ic::Ic::CHAIN_OFFSET;
    /// The shape of the object that led to an accessor.
    pub const FAR_ACCESSOR: usize = ic::Ic::ACCESSOR_OFFSET;
    /// What [`Self::given`] says of the getter that was found, and the number of its code.
    pub const FAR_GIVEN: usize = ic::Ic::GIVEN_OFFSET;
    pub const FAR_CODE: usize = ic::Ic::CODE_OFFSET;
    pub const FAR_TO: usize = ic::Ic::TO_OFFSET;
    pub const FAR_ROOT: usize = ic::Ic::ROOT_OFFSET;
    pub const PROPERTY_SHAPE: usize = ic::Ic::SHAPE_OFFSET;
    /// What is there for objects without properties.
    pub const BARE: i64 = ic::EMPTY as i64;
    /// The property's place, and that nothing else is to be done: see [`Self::place`].
    pub const PROPERTY_SLOT: usize = ic::Ic::SLOT_OFFSET;

    /// What is at [`Self::PROPERTY_SLOT`] if the last property was found so many prototypes above an object, or a string if `text`, and is
    /// only to be read or written.
    pub const fn place(slot: u32, above: u8, text: bool) -> u64 {
        ic::Ic::place(slot, above, text)
    }

    /// What is there after a store added a property: see [`Hint::Adds`].
    pub const fn place_of_new(slot: u32, depth: u8) -> u64 {
        ic::Ic::place_of_new(slot, depth)
    }

    /// The same if an accessor was found: then the cache has no shape there.
    pub const fn place_of_accessor(slot: u32, above: u8) -> u64 {
        ic::Ic::place(slot, above, false) ^ ic::Ic::place(0, 0, false)
    }
}

