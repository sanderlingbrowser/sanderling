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

use j8bytecode::{Amid, Code, Insn, Op, Table};
use j8framework::{Error, JsObject, Places, Scope, ValueBits, ValueKind};
use j8lockfree::OnceBox;

use crate::bindings;
use crate::counts;
use crate::jit::{Nature, Shelf};
use crate::lookups::{Found, Name};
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
native! { type Work = fn(f64, f64, f64) -> f64; }
native! { type Next = fn(*mut MachineCtx, u32, u64, u64) -> u64; }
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
    append: usize,
    reach: usize,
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
    /// Where it is noted that this has no elements and inherits none, and the number that it is to have for that but for its sign.
    plain: *const u64,
    stamp: *const u64,
    /// The object with the variables of scripts.
    scope: *const j8framework::JsObject<'static>,
    /// See [`j8framework::globals`].
    globals: *const u64,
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
    pub const PLAIN: usize = core::mem::offset_of!(Self, plain);
    pub const STAMP: usize = core::mem::offset_of!(Self, stamp);
    /// Where the address of the machine code is that puts a value at the end of an array: at the place that a register says, or at whatever is its end if that is
    /// [`Self::AT_END`].
    pub const APPEND: usize = core::mem::offset_of!(Self, append);
    pub const AT_END: i64 = -1;
    /// Where that of the one is that finds elements of arrays between gaps, or beneath several levels.
    pub const REACH: usize = core::mem::offset_of!(Self, reach);
    /// Where the addresses of the objects with the global variables are.
    pub const SCOPE: usize = core::mem::offset_of!(Self, scope);
    pub const GLOBALS: usize = core::mem::offset_of!(Self, globals);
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
            append: launcher.append,
            reach: launcher.reach,
            steps: STEPS.as_ptr(),
            helpers: &raw const HELPERS,
            careful: launcher.careful,
            came: 0,
            types: a.context.type_names.as_ptr().cast(),
            chars: a.context.chars.as_ptr().cast(),
            text: (&raw const a.context.string_proto).cast(),
            list: (&raw const a.context.array_proto).cast(),
            plain: a.context.indexed_cache.as_ptr(),
            stamp: j8framework::Context::indexed_stamps(),
            scope: (&raw const a.context.script_scope).cast(),
            globals: j8framework::globals(),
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

    /// Makes the context ready to run `st` once more, in the same turn of [`Executor::run`] that it was made in: no collection was in between that moved what
    /// it refers to.
    #[inline]
    fn renew<'scope>(&mut self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, prepared: &ExecutionData, budget: &mut Budget<'_>) {
        debug_assert!(self.generation == a.mc.generation() && self.left.is_none(), "the same turn");
        debug_assert!(self.text == (&raw const a.context.string_proto).cast(), "the same page");
        self.tick = &raw mut budget.tick;
        self.a = core::ptr::from_mut(a).cast();
        self.budget = core::ptr::from_mut(budget).cast();
        self.st = core::ptr::from_mut(st).cast();
        self.prepared = prepared;
    }

    /// So many frames there is always room for after the last one: those of the functions merged into the one that runs, each into the next.
    pub const SPARE: usize = 6;
    /// What a call or a return counts for in the budget.
    const TURN: isize = 8;
    /// The most of the native stack that calls take before they begin anew, and how much is left of it for others at the least.
    const STACK_ROOM: usize = 128 << 10;
    const SHARE: usize = 4;

    /// Another frame runs now: goes on with its machine code, if it has some for where it is.
    #[inline]
    fn turn(&mut self, exe: &Executor<'_>, a: &Scope<'_, '_>, st: &mut State<'_>, budget: &mut Budget<'_>) -> bool {
        budget.tick -= Self::TURN;
        if !exe.goes_on(a, st, budget) || a.mc.generation() != self.generation {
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
            self.settle();
            let st = &mut *self.st.cast::<State<'scope>>();
            let frames = self.frame.offset_from_unsigned(st.frames.as_ptr()) + 1;
            st.frames.set_len(frames);
            st.regs.set_len(self.top.cast_const().offset_from_unsigned(self.regs).max((*self.frame).top()));
            st
        }
    }

    /// Takes over the frames and registers that the executor left; false if they are elsewhere now, or there is too little room for more.
    #[inline]
    fn follows(&mut self, st: &mut State<'_>) -> bool {
        // SAFETY: there are as many registers.
        let used = unsafe { self.top.cast_const().offset_from_unsigned(self.regs) }.max(st.f().top());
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
        (st.frames.capacity() - Self::SPARE).min((Executor::MANY - 1).saturating_sub(st.outer))
    }

    /// Where the registers of a frame may end, so that there are [`Self::MERGED`] after them. They do now.
    #[inline]
    pub(crate) fn limit(st: &mut State<'_>) -> usize {
        if st.regs.capacity() - st.regs.len() < Self::MERGED {
            st.regs.reserve(2 * Self::MERGED);
        }
        st.regs.capacity() - Self::MERGED
    }

    /// Completes the frames that machine code opened with no more than a word: how, [`Frame::note`] says. Whoever looks at frames has to call this first.
    ///
    /// # Safety
    /// Machine code runs, or did, in the last frame.
    #[inline]
    unsafe fn settle(&self) {
        // SAFETY: the caller's.
        unsafe {
            if (*self.frame).note > Frame::PLAIN {
                self.settle_all();
            }
        }
    }

    /// # Safety
    /// As for [`Self::settle`].
    #[inline(never)]
    unsafe fn settle_all(&self) {
        /// The frame after `f` for the function in the window of that, for the call `pc`. If `registers` does not say how many it has, they are those
        /// of its machine code.
        ///
        /// # Safety
        /// There is room for it, and the function is there, with machine code.
        #[inline]
        unsafe fn above(regs: *const j8framework::Value<'_>, f: *mut Frame, pc: u32, Opens { win, argc, ret, construct, registers }: Opens) -> *mut Frame {
            // SAFETY: the caller's.
            unsafe {
                (*f).insn = pc as usize;
                (*f).pc = pc as usize + 1;
                let base = (*f).base + win as usize;
                let closure = (*regs.add(base)).as_object().and_then(|o| o.closure()).expect("a function");
                let loaded = crate::LoadedRef(closure.code.expect("it has machine code"));
                let registers = registers.map_or_else(|| loaded.get().prepared().heat.registers.get().into(), |n| n.get() as usize);
                let next = f.add(1);
                next.write(Frame { loaded, func: closure.func, construct, side: Frame::NO_HEADER, argc: argc as usize, registers, ret: ret as usize, pc: Frame::ENTERED[0], insn: Frame::ENTERED[1], base, note: Frame::noted(construct) });
                next
            }
        }
        let regs = self.regs.cast::<j8framework::Value<'_>>();
        // SAFETY: each frame above one that is complete says how many it is for. The first two registers of a frame are the function and the receiver, which
        // are there before the call and stay, and the function has machine code. `pc` of a frame is only of use once the one above it is written, so
        // that it can say how far that is until then.
        unsafe {
            let mut f = self.frame;
            while (*f).note > Frame::PLAIN {
                let note = (*f).note;
                let up = if note & Frame::KINDS == Frame::MERGED { (note as usize & 0xFF) >> Frame::KINDS.count_ones() } else { 1 };
                f = f.sub(up);
                (*f).pc = up;
            }
            while f != self.frame {
                let last = f.add((*f).pc);
                let (note, up) = ((*last).note, (*last).pc);
                match note & Frame::KINDS {
                    Frame::MERGED => {
                        let sites = (*f).loaded.get().prepared().heat.sites.get();
                        let mut chain = [(note >> Frame::SITE_SHIFT) as usize; MachineCtx::SPARE];
                        for i in 1..(*f).pc {
                            chain[i] = chain[i - 1] - (*sites.add(chain[i - 1])).up as usize;
                        }
                        for &number in chain[..(*f).pc].iter().rev() {
                            let site = &*sites.add(number);
                            let opens = site.opens.get().unwrap_or_else(|| site.learn(regs, &*f));
                            f = above(regs, f, site.pc, opens);
                        }
                    }
                    Frame::OVER => {
                        let pc = (note >> Frame::OVER_SHIFT) as usize;
                        (*f).insn = pc;
                        (*f).pc = pc + 1;
                        (*last).base += (*f).base;
                        ((*last).pc, (*last).insn, (*last).note) = (Frame::ENTERED[0], Frame::ENTERED[1], Frame::PLAIN);
                        f = last;
                    }
                    _ => {
                        let call = &*core::ptr::with_exposed_provenance::<Direct>(note as usize);
                        f = above(regs, f, call.pc, Opens { win: call.win.into(), argc: call.argc.into(), ret: call.ret.into(), construct: call.construct, registers: None });
                    }
                }
                if f != self.frame {
                    (*f).pc = up;
                }
            }
        }
    }

    /// The function that runs.
    #[inline]
    fn running<'a>(&self) -> (&'a Loaded, &'a ExecutionData) {
        // SAFETY: a frame's code lives as long as the frame.
        let loaded: &Loaded = unsafe {
            self.settle();
            (*self.frame).loaded.get()
        };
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
            (*self.frame).note = Frame::SLOW;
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
    /// As `find` for an instruction of a merged function, which needs no frame for that: given the address of the function's data, with the instruction from [`Self::PC_SHIFT`] on.
    find_in: Answer,
    /// The import that an [`Op::LoadModule`] is for, or [`ValueBits::UNINIT`].
    import: Import,
    /// Returns what is in a register: given the instruction, twice. Gives [`MachineCtx::NEXT`] if that is to machine code, and then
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
    /// Does an [`Op::IteratorNext`] for the iterators of maps and sets and for typed arrays, given [`Self::next_places`], the address of the window and the
    /// register with the iterator: 1, or 0 if the interpreter is to run the instruction.
    next: Next,
    /// The parts of a template as one string, given how many there are and the address of the first one; [`ValueBits::UNINIT`] if that is not a short one.
    join: Find,
    /// The sum of two values if one is a string; [`ValueBits::UNINIT`] if the interpreter is to add them.
    add: Answer,
    /// Which of two values that are no objects is less: [`Self::LESS`], [`Self::EQUAL`], [`Self::GREATER`] or [`Self::UNORDERED`], or 0 if it takes more to find.
    order: Answer,
    /// Does a call of [`j8bytecode::v8::Runtime::StepEntry`] with the registers at the address that is given, as that does; [`ValueBits::UNINIT`] if the interpreter is to.
    entry: Find,
    /// With 0 how the generator in the register at the address that is given was resumed, and with 1 what it gives for the value in that register: the
    /// generator is in the next one then. As the calls of [`j8bytecode::v8::Runtime`] for these.
    yields: Find,
    /// Starts an async function ([`Self::STARTS`]), has it wait ([`Self::WAITS`]) or ends it with a value ([`Self::ENDS`]), given the address of the
    /// registers for the call of [`j8bytecode::v8::Runtime`] for that, as it does; [`ValueBits::UNINIT`] if the interpreter is to, as it may run a script.
    waits: Find,
    /// The element or property of an object for a key, both given as values, for [`Op::GetKeyed`]; [`ValueBits::UNINIT`] if it takes more to find.
    keyed: Answer,
    /// What [`Op::ArgumentsAt`] gives for its number and a key; [`ValueBits::UNINIT`] if it takes more to find.
    argument: Answer,
    /// The array with the names for an [`Op::ForInEnumerate`] over a value, the other one is ignored; [`ValueBits::UNINIT`] if it takes more to find.
    names: Answer,
    /// Whether an object has a property for a key of its own; [`ValueBits::UNINIT`] if it takes more to find.
    owns: Answer,
    /// As `keyed`, but not for typed arrays: the instruction met none yet, and is to know of them.
    keyed_other: Answer,
    /// Does an [`Op::SetKeyed`] if that calls nothing, given [`Self::set_places`], the address of the window and the register with the key: 1, or 0 if the
    /// interpreter is to run the instruction.
    set_keyed: Next,
    /// Gives an object room for a property more: takes the number of its place outside the object, and the object. Returns where these are, or 0 if it takes more.
    room: Next,
    /// `x in y` and `x instanceof y` for two values; [`ValueBits::UNINIT`] if it takes a script or more to find out.
    has: Answer,
    instance: Answer,
    /// `x == y` likewise.
    loosely: Answer,
    /// What each of [`j8framework::Asks`] gives for a map or set and a key; [`ValueBits::UNINIT`] if the call has to be made.
    answers: [Answer; j8framework::Asks::ALL.len()],
    /// Looks for what [`ic::Reaches`] is about again, given the address of the table; what it gives means nothing.
    reach: Find,
    /// Looks at the function that a [`Direct`] is to go to, given the first register of its window and the address of the call. As [`Self::reach`].
    direct: Find,
    /// Has the memory of the objects in an array on its way before a loop looks at them, given the array's address. As [`Self::reach`].
    ahead: Find,
    /// Does so for the next few from one on, given how many there are at most and where the one is, for a loop that counts. As [`Self::reach`].
    ahead_of: Find,
    /// Finds a typed array, given as a value, a place among [`j8framework::Views`]; 0 if it is none, or one that has to be asked for each element.
    view: Answer,
    /// [`j8framework::Reads::WORKS`].
    works: [Work; j8framework::Reads::WORKS.len()],
    /// Cached Object.keys length for this callee and argument, or UNINIT to run the call and read normally.
    keys_length: Answer,
}

const _: () = assert!(Helpers::KEYS_LENGTH == Helpers::WORKS + size_of::<[Work; j8framework::Reads::WORKS.len()]>());

impl Helpers {
    /// How far the helpers are from their table, in order. As good as any other build has them elsewhere: they are functions of several crates' worth of code,
    /// and the table is behind all code or before it.
    pub fn distances() -> impl Iterator<Item = usize> {
        const { assert!(size_of::<Helpers>().is_multiple_of(size_of::<usize>()) && align_of::<Helpers>() == align_of::<usize>()) };
        let table = &raw const HELPERS;
        // SAFETY: it has nothing but functions, each of the size of an address.
        (0..size_of::<Self>() / size_of::<usize>()).map(move |at| unsafe { table.cast::<*const ()>().add(at).read() }.addr().wrapping_sub(table.addr()))
    }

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
    pub const NEXT: usize = core::mem::offset_of!(Self, next);
    pub const JOIN: usize = core::mem::offset_of!(Self, join);
    pub const ADD: usize = core::mem::offset_of!(Self, add);
    pub const ORDER: usize = core::mem::offset_of!(Self, order);
    pub const LESS: i64 = 1;
    pub const EQUAL: i64 = 2;
    pub const GREATER: i64 = 4;
    pub const UNORDERED: i64 = 8;
    pub const ENTRY: usize = core::mem::offset_of!(Self, entry);
    pub const YIELDS: usize = core::mem::offset_of!(Self, yields);
    pub const WAITING: usize = core::mem::offset_of!(Self, waits);
    pub const STARTS: u32 = 0;
    pub const WAITS: u32 = 1;
    pub const ENDS: u32 = 2;
    pub const KEYED: usize = core::mem::offset_of!(Self, keyed);
    pub const KEYED_OTHER: usize = core::mem::offset_of!(Self, keyed_other);
    pub const SET_KEYED: usize = core::mem::offset_of!(Self, set_keyed);
    pub const ROOM: usize = core::mem::offset_of!(Self, room);
    pub const HAS: usize = core::mem::offset_of!(Self, has);
    pub const INSTANCE: usize = core::mem::offset_of!(Self, instance);
    pub const LOOSELY: usize = core::mem::offset_of!(Self, loosely);
    pub const ANSWERS: usize = core::mem::offset_of!(Self, answers);
    pub const DIRECT: usize = core::mem::offset_of!(Self, direct);
    pub const REACH: usize = core::mem::offset_of!(Self, reach);
    pub const AHEAD: usize = core::mem::offset_of!(Self, ahead);
    pub const AHEAD_OF: usize = core::mem::offset_of!(Self, ahead_of);
    pub const VIEW: usize = core::mem::offset_of!(Self, view);
    pub const WORKS: usize = core::mem::offset_of!(Self, works);
    pub const KEYS_LENGTH: usize = core::mem::offset_of!(Self, keys_length);
    pub const ARGUMENT: usize = core::mem::offset_of!(Self, argument);
    pub const NAMES: usize = core::mem::offset_of!(Self, names);
    /// Where the instruction is in what [`Self::find_in`] gets, above the address of the function's data.
    pub const PC_SHIFT: u32 = 48;
    pub const FIND_IN: usize = core::mem::offset_of!(Self, find_in);
    pub const OWNS: usize = core::mem::offset_of!(Self, owns);
    pub const NOT_SPREAD: u32 = u32::MAX;
    /// With the number of arguments for [`Self::spread`]: it is for an [`Op::CallArguments`], or with the other an [`Op::ApplyArguments`].
    pub const GIVEN: u32 = 1 << 31;
    pub const APPLIES: u32 = 1 << 30;
    /// With that in place of the number of arguments: for an [`Op::ConstructForward`].
    pub const FORWARDS: u32 = 1 << 29;
    /// In place of the number it is an [`j8bytecode::Amid`].
    pub const AMID: u32 = 1 << 28;

    /// Where [`Self::next`] puts the value and whether there is none, of registers from the first of the window: None if they are too far.
    pub fn next_places(value: usize, done: usize) -> Option<u32> {
        Some(u32::from(u16::try_from(value).ok()?) | u32::from(u16::try_from(done).ok()?) << 16)
    }

    /// The registers with the value and the object of an [`Op::SetKeyed`], for [`Self::set_keyed`].
    pub fn set_places(value: usize, object: usize) -> Option<u32> {
        Self::next_places(value, object)
    }
}

static HELPERS: Helpers = Helpers { same_text, call: Executor::machine_call, construct: Executor::machine_construct, getter: Executor::machine_getter, find: Executor::machine_find, find_in: Executor::machine_find_in, import, leave: Executor::machine_return, global, global_of, site: Executor::machine_site, apart: Executor::machine_apart, stray: Executor::machine_stray, missed: Executor::machine_missed, misses: Executor::machine_misses, length: Executor::machine_length, spread: Executor::machine_spread, quick: Executor::machine_quick, next: Executor::machine_next, join, add, order, entry, yields: Executor::machine_yields, waits: Executor::machine_waits, keyed: Executor::machine_keyed::<true>, keyed_other: Executor::machine_keyed::<false>, argument: Executor::machine_argument, names, owns, set_keyed: Executor::machine_set_keyed, room: Executor::machine_room, has, instance, loosely, answers: [answer::<0>, answer::<1>, answer::<2>, answer::<3>, answer::<4>, answer::<5>, answer::<6>, answer::<7>, answer::<8>, answer::<9>, answer::<10>, answer::<11>, answer::<12>, answer::<13>], reach, direct, ahead, ahead_of, view, works: [work::<0>, work::<1>, work::<2>, work::<3>, work::<4>, work::<5>, work::<6>, work::<7>, work::<8>, work::<9>, work::<10>, work::<11>, work::<12>, work::<13>, work::<14>, work::<15>], keys_length };

native! {
    /// See [`Helpers::answers`]: the one with number `WHICH`. It runs no script, collects nothing and changes nothing that a script can see.
    fn answer[const WHICH: usize](_ctx: *mut MachineCtx, this: u64, key: u64) -> u64 {
        // SAFETY: the machine code's, which gives values.
        let (this, key) = unsafe { (j8framework::Value::from_bits(this), j8framework::Value::from_bits(key)) };
        const { j8framework::Asks::ALL[WHICH] }.answer(this, key).map_or(ValueBits::UNINIT, j8framework::Value::bits)
    }
}


native! {
    /// See [`Helpers::has`].
    fn has[](ctx: *mut MachineCtx, key: u64, of: u64) -> u64 {
        // SAFETY: the machine code's, which gives values. Nothing here runs a script or collects.
        let (exe, a, key, of) = unsafe { (&*(*ctx).exe.cast::<Executor<'_>>(), &*(*ctx).a.cast::<Scope<'_, '_>>(), j8framework::Value::from_bits(key), j8framework::Value::from_bits(of)) };
        if exe.lookups.private(of, key).is_some() {
            return ValueBits::TRUE;
        }
        let known = exe.lookups.has_keyed(a, of, key).or_else(|| a.find_keyed(of.as_object()?, key).map(|found| found.is_some()));
        known.map_or(ValueBits::UNINIT, |has| j8framework::Value::from(has).bits())
    }
}

native! {
    /// See [`Helpers::keys_length`].
    fn keys_length[](ctx: *mut MachineCtx, callee: u64, argument: u64) -> u64 {
        // SAFETY: generated code passes two live values. The cache lookup neither runs script nor collects.
        let ctx = unsafe { &*ctx };
        let (a, exe, budget) = unsafe { (&*ctx.a.cast::<Scope<'_, '_>>(), &*ctx.exe.cast::<Executor<'_>>(), &*ctx.budget.cast::<Budget<'_>>()) };
        if exe.debug.is_some() || a.profiler.is_enabled() || exe.meter.is_some() || budget.left.is_some() || budget.tick <= 0 || budget.terminated || budget.interrupted || budget.stop.is_set() {
            return ValueBits::UNINIT;
        }
        // SAFETY: these are the live function and argument supplied by the original call instruction.
        let (callee, value) = unsafe { (j8framework::Value::from_bits(callee), j8framework::Value::from_bits(argument)) };
        a.cached_object_keys_length(callee, value).map_or(ValueBits::UNINIT, |n| j8framework::Value::Number(f64::from(n)).bits())
    }
}

native! {
    /// See [`Helpers::names`].
    fn names[](ctx: *mut MachineCtx, of: u64, _other: u64) -> u64 {
        // SAFETY: the machine code's, which gives values. Nothing here runs a script or collects.
        let (a, of) = unsafe { (&mut *(*ctx).a.cast::<Scope<'_, '_>>(), j8framework::Value::from_bits(of)) };
        a.known_for_in_keys(of).ok().flatten().map_or(ValueBits::UNINIT, |names| j8framework::Value::from(names).bits())
    }
}

native! {
    /// See [`Helpers::owns`].
    fn owns[](ctx: *mut MachineCtx, of: u64, key: u64) -> u64 {
        // SAFETY: the machine code's, which gives values. Nothing here runs a script or collects.
        let (exe, a, of, key) = unsafe { (&*(*ctx).exe.cast::<Executor<'_>>(), &mut *(*ctx).a.cast::<Scope<'_, '_>>(), j8framework::Value::from_bits(of), j8framework::Value::from_bits(key)) };
        let known = exe.lookups.owns(a, of, key).or_else(|| a.quickly_has_own(of, key));
        known.map_or(ValueBits::UNINIT, |has| j8framework::Value::from(has).bits())
    }
}

native! {
    /// See [`Helpers::instance`].
    fn instance[](ctx: *mut MachineCtx, x: u64, y: u64) -> u64 {
        // SAFETY: the machine code's, which gives values. Nothing here runs a script or collects.
        let (exe, a, x, y) = unsafe { (&*(*ctx).exe.cast::<Executor<'_>>(), &*(*ctx).a.cast::<Scope<'_, '_>>(), j8framework::Value::from_bits(x), j8framework::Value::from_bits(y)) };
        a.find_instance(x, y, exe.lookups.places()).map_or(ValueBits::UNINIT, |is| j8framework::Value::from(is).bits())
    }
}

native! {
    /// See [`Helpers::loosely`].
    fn loosely[](ctx: *mut MachineCtx, x: u64, y: u64) -> u64 {
        // SAFETY: the machine code's, which gives values.
        let (a, x, y) = unsafe { (&mut *(*ctx).a.cast::<Scope<'_, '_>>(), j8framework::Value::from_bits(x), j8framework::Value::from_bits(y)) };
        // An object may have functions that say what it is as a text or a number.
        if x.as_object().is_some() != y.as_object().is_some() {
            return ValueBits::UNINIT;
        }
        a.loose_equals(x, y).map_or(ValueBits::UNINIT, |same| j8framework::Value::from(same).bits())
    }
}

native! {
    /// See [`Helpers::join`].
    fn join[](ctx: *mut MachineCtx, count: u32, parts: u64) -> u64 {
        // SAFETY: the machine code's, whose registers have that many. Nothing here runs a script or collects.
        let (a, parts) = unsafe {
            let parts = core::ptr::with_exposed_provenance::<j8framework::Value<'_>>(usize::try_from(parts).unwrap_or(0));
            (&*(*ctx).a.cast::<Scope<'_, '_>>(), core::slice::from_raw_parts(parts, count as usize))
        };
        a.join_short(parts).map_or(ValueBits::UNINIT, |text| j8framework::Value::from(text).bits())
    }
}

/// The number that a value is taken as, if it is one or something as simple.
#[inline]
fn counted(v: j8framework::Value<'_>) -> Option<f64> {
    match v.kind() {
        ValueKind::Number(x) => Some(x),
        ValueKind::Bool(b) => Some(f64::from(u8::from(b))),
        ValueKind::Null => Some(0.0),
        ValueKind::Undefined => Some(f64::NAN),
        _ => None,
    }
}

native! {
    /// See [`Helpers::order`].
    fn order[](_ctx: *mut MachineCtx, x: u64, y: u64) -> u64 {
        // SAFETY: the machine code's, which gives values. Nothing here runs a script or collects.
        let (x, y) = unsafe { (j8framework::Value::from_bits(x), j8framework::Value::from_bits(y)) };
        let order = match (x.as_string(), y.as_string()) {
            (Some(x), Some(y)) => Some(x.order(&y)),
            (None, None) => {
                let (Some(x), Some(y)) = (counted(x), counted(y)) else { return 0 };
                x.partial_cmp(&y)
            }
            _ => return 0,
        };
        let order = match order {
            Some(core::cmp::Ordering::Less) => Helpers::LESS,
            Some(core::cmp::Ordering::Equal) => Helpers::EQUAL,
            Some(core::cmp::Ordering::Greater) => Helpers::GREATER,
            None => Helpers::UNORDERED,
        };
        order.cast_unsigned()
    }
}

native! {
    /// See [`Helpers::add`].
    fn add[](ctx: *mut MachineCtx, x: u64, y: u64) -> u64 {
        // SAFETY: the machine code's, which gives values. Nothing here runs a script or collects.
        let (a, x, y) = unsafe { (&*(*ctx).a.cast::<Scope<'_, '_>>(), j8framework::Value::from_bits(x), j8framework::Value::from_bits(y)) };
        // To count what is true is common.
        if let (Some(x), Some(y)) = (counted(x), counted(y)) {
            return j8framework::Value::from(x + y).bits();
        }
        a.add_texts(x, y).map_or(ValueBits::UNINIT, j8framework::Value::bits)
    }
}

native! {
    /// See [`Helpers::entry`].
    fn entry[](ctx: *mut MachineCtx, _none: u32, parts: u64) -> u64 {
        // SAFETY: the machine code's, whose registers have three there. What steps such an iterator runs no script, so that they stay where they are.
        unsafe {
            let parts = core::ptr::with_exposed_provenance_mut::<[j8framework::Value<'_>; 3]>(usize::try_from(parts).unwrap_or(0));
            let [iterator, next, _] = *parts;
            let step = (*(*ctx).a.cast::<Scope<'_, '_>>()).step_entry(iterator, next, &(*(*ctx).exe.cast::<Executor<'_>>()).lookups.walk);
            match step {
                Ok(Some(Some([key, value]))) => {
                    parts.write([iterator, key, value]);
                    ValueBits::FALSE
                }
                Ok(Some(None)) => ValueBits::TRUE,
                Ok(None) | Err(_) => ValueBits::UNINIT,
            }
        }
    }
}

native! {
    fn global[](ctx: *mut MachineCtx, pc: u32) -> u64 {
        // SAFETY: the machine code's.
        let (a, (_, prepared)) = unsafe { (&*(*ctx).a.cast::<Scope<'_, '_>>(), (*ctx).running()) };
        prepared.global_ic(pc as usize).find(a.mc, &a.context.script_scope, a.context.global).map_or(ValueBits::UNINIT, j8framework::Value::bits)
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
    fn ahead[](_ctx: *mut MachineCtx, _pc: u32, array: u64) -> u64 {
        // SAFETY: the machine code's, which has looked: it is an array, and nothing is collected meanwhile.
        unsafe { &*core::ptr::with_exposed_provenance::<j8framework::Object<'_>>(array as usize) }.ahead();
        0
    }
}

native! {
    fn ahead_of[](_ctx: *mut MachineCtx, left: u32, place: u64) -> u64 {
        // SAFETY: the machine code's: so many elements of an array follow one another from there on, and nothing is collected meanwhile.
        j8framework::Object::ahead_of(unsafe { core::slice::from_raw_parts(core::ptr::with_exposed_provenance::<j8framework::Value<'_>>(place as usize), left as usize) });
        0
    }
}

native! {
    fn view[](ctx: *mut MachineCtx, of: u64, _none: u64) -> u64 {
        // SAFETY: the machine code's, which gives a value.
        let (exe, of) = unsafe { (&*(*ctx).exe.cast::<Executor<'_>>(), j8framework::Value::from_bits(of)) };
        of.as_object().and_then(|o| exe.views.keep(o, false)).is_some().into()
    }
}

native! {
    fn direct[](ctx: *mut MachineCtx, win: u32, call: u64) -> u64 {
        // SAFETY: the machine code's: the call is one of its own, and the window, a register of the last frame's, has a function in it.
        unsafe {
            let ctx = &*ctx;
            ctx.settle();
            let callee = *ctx.regs.add((*ctx.frame).base + win as usize).cast::<j8framework::Value<'_>>();
            (*core::ptr::with_exposed_provenance::<Direct>(call as usize)).look(&*ctx.exe.cast::<Executor<'_>>(), ctx.owner, callee);
        }
        0
    }
}

native! {
    fn global_of[](ctx: *mut MachineCtx, pc: u32, prepared: u64) -> u64 {
        // SAFETY: the machine code's, which got the address from the site of the function.
        let (a, prepared) = unsafe { (&*(*ctx).a.cast::<Scope<'_, '_>>(), &*core::ptr::with_exposed_provenance::<ExecutionData>(prepared as usize)) };
        prepared.global_ic(pc as usize).find(a.mc, &a.context.script_scope, a.context.global).map_or(ValueBits::UNINIT, j8framework::Value::bits)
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
    fn work[const N: usize](x: f64, y: f64, z: f64) -> f64 {
        let made = const { j8framework::Reads::WORKS[N] }(x, y, z);
        if made.is_nan() { f64::from_bits(ValueBits::CANONICAL_NAN) } else { made }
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
    /// Puts a value at the end of an array: see [`MachineCtx::APPEND`].
    append: usize,
    /// Finds an element of an array: see [`MachineCtx::REACH`].
    reach: usize,
}

impl Launcher {
    /// How many functions there are.
    pub const CODES: usize = 9;

    /// # Safety
    /// They are the addresses of what the fields of this say, in that order, and are there for good.
    pub unsafe fn new([launch, careful, call, construct, getter, direct, direct_far, append, reach]: [usize; Self::CODES]) -> Self {
        // SAFETY: the caller's.
        Self { launch: unsafe { core::mem::transmute::<usize, Launch>(launch) }, careful, call, construct, getter, direct, direct_far, append, reach }
    }
}

/// The machine code of a function.
pub struct Machine {
    enter: Enter,
    launcher: &'static Launcher,
    /// By instruction: by which number it is entered there, or [`Machine::NO_ENTRY`].
    entries: Box<[u16]>,
    sites: Box<[Site]>,
    better: bool,
    /// It was made for one page, and knows the addresses of its own calls.
    local: bool,
    /// The instructions that had not run in any page so far when it was made, for what is from a shelf.
    unrun: Box<[u32]>,
    #[expect(dead_code, reason = "held, not read")]
    memory: Box<dyn core::any::Any + Send + Sync>,
}

impl Machine {
    const NO_ENTRY: u16 = u16::MAX;
    /// In place of the number of an entry: the function begins, and its registers but the parameters it was given hold anything.
    pub const CALLED: u32 = 0;
    /// The same with fewer arguments than parameters: with this bit, the number of them.
    pub const FEW: u32 = 1 << 31;

    /// By which number to enter a function with so many parameters, called with `argc` arguments.
    fn called(argc: usize, params: usize) -> u32 {
        // They are in registers, of which there are fewer.
        if argc < params { Self::FEW | argc as u32 } else { Self::CALLED }
    }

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
        (entries.len() < usize::from(Self::NO_ENTRY)).then(|| Self { enter, launcher, entries: numbers.into(), sites, better: false, local: false, unrun: Box::default(), memory })
    }

    /// Says whether it is for one page only, see [`Source::guesses`].
    #[must_use]
    pub fn into_local(self, local: bool) -> Self {
        Self { local, ..self }
    }

    /// Says that it is what a function gets that was seen to run often, and not its first, simple code.
    #[must_use]
    pub fn into_better(self, better: bool) -> Self {
        Self { better, ..self }
    }

    /// Says which instructions it goes to the interpreter for, as these had not run when it was made.
    #[must_use]
    pub fn without(self, unrun: Box<[u32]>) -> Self {
        Self { unrun, ..self }
    }
}

/// Whether some function is like the one that was merged.
type Same = Arc<dyn Fn(&Code, Nature) -> bool + Send + Sync>;

/// What the frame of a call is made of, next to its function.
#[derive(Clone, Copy)]
struct Opens {
    /// The first register of the window, the number of arguments and the register for the result, all of the caller's.
    win: u32,
    argc: u32,
    ret: u32,
    construct: bool,
    registers: Option<core::num::NonZero<u32>>,
}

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
    /// What its frame is made of, once one was needed: the same for all functions with that bytecode.
    opens: Cell<Option<Opens>>,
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
    /// Leaving takes longer than calling: after so many times that is over.
    const LEAVES: u32 = 500;
    /// The other functions to see before the right one is no longer waited for.
    const OTHERS: u32 = 16;

    fn with(pc: u32, merged: OnceBox<Arc<Code>>, same: Option<Same>, up: u32) -> Self {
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
            opens: Cell::new(None),
            merged,
            callee: Cell::new(Callee::NONE),
            closure: Cell::new(0),
            same,
        }
    }

    /// For the call `pc` of a function with the bytecode `code`, in that with `caller`, which was merged at the site `up` before this one unless that is 0.
    pub fn new(pc: u32, code: Arc<Code>, up: u32) -> Self {
        let merged = OnceBox::default();
        merged.get_or_init(|| code);
        Self::with(pc, merged, None, up)
    }

    /// The first register of the window of the call `pc`, the number of arguments and the register for the result.
    fn window(caller: &Code, pc: u32) -> [u32; 3] {
        let call = caller.insns[pc as usize];
        let [d, argc, win] = [call.d(), call.a(), call.b()].map(u32::from);
        match call.op() {
            Some(Op::GetNamed) => [u32::try_from(Executor::getter_window(caller)).unwrap_or(0), 0, d],
            Some(Op::SetNamed | Op::SetNamedSloppy) => [u32::try_from(Executor::getter_window(caller)).unwrap_or(0), 1, u32::from(caller.unread())],
            Some(Op::Call | Op::Construct) => [win, argc, d],
            _ => [win, argc, win],
        }
    }

    /// Notes [`Self::opens`], given the frame of the caller. The function is in the window.
    ///
    /// # Safety
    /// It is the caller, `regs` are the registers of the execution, and the function has machine code.
    #[cold]
    #[inline(never)]
    unsafe fn learn(&self, regs: *const j8framework::Value<'_>, caller: &Frame) -> Opens {
        // SAFETY: the caller's.
        unsafe {
            let code = caller.loaded.get().bytecode();
            let [win, argc, ret] = Self::window(code, self.pc);
            let closure = (*regs.add(caller.base + win as usize)).as_object().and_then(|o| o.closure()).expect("a function");
            let loaded = crate::LoadedRef(closure.code.expect("it has machine code"));
            let callee = loaded.get().prepared();
            let registers = u32::from(callee.registers).max(2 + u32::from(callee.params));
            let opens = Opens { win, argc, ret, construct: code.insns[self.pc as usize].op() == Some(Op::Construct), registers: core::num::NonZero::new(registers) };
            self.opens.set(Some(opens));
            opens
        }
    }

    /// For a function whose bytecode is only known when it is called: `same` says whether it is the one.
    pub fn later(pc: u32, same: Same) -> Self {
        Self::with(pc, OnceBox::default(), Some(same), 0)
    }

    /// The same call for newer machine code of the function.
    fn again(&self) -> Self {
        let merged = OnceBox::default();
        if let Some(code) = self.merged.get() {
            merged.get_or_init(|| Arc::clone(code));
        }
        Self::with(self.pc, merged, self.same.clone(), self.up)
    }

    fn is_for(&self, code: &Arc<Code>, nature: Nature) -> bool {
        match (self.merged.get(), &self.same) {
            (Some(merged), _) => Arc::ptr_eq(merged, code),
            (None, Some(same)) => same(code, nature) && Arc::ptr_eq(self.merged.get_or_init(|| Arc::clone(code)), code),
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
    pub const PARAMS: usize = core::mem::offset_of!(ExecutionData, params);
    pub const ICS: usize = core::mem::offset_of!(ExecutionData, ics) + Table::<ic::Ic>::START;
    pub const NAMES: usize = core::mem::offset_of!(ExecutionData, names) + Table::<Cell<crate::lookups::Name>>::START;
    pub const STRINGS: usize = core::mem::offset_of!(ExecutionData, strings) + Table::<j8framework::KeptString>::START;
    pub const IMPORTS: usize = core::mem::offset_of!(ExecutionData, imports) + Table::<bindings::Import>::START;
    pub const GLOBALS: usize = core::mem::offset_of!(ExecutionData, globals) + Table::<ic::GlobalIc>::START;
    pub const IMAGES: usize = core::mem::offset_of!(ExecutionData, images) + Table::<j8framework::Image>::START;
    pub const SITES: usize = core::mem::offset_of!(ExecutionData, heat) + core::mem::offset_of!(Heat, sites);
    /// The address of the first [`Direct`] of those that [`Direct::all`] has for the function.
    pub const DIRECTS: usize = core::mem::offset_of!(ExecutionData, heat) + core::mem::offset_of!(Heat, directs);

    /// Of a [`Callee`], one of a table with so many: its place there is the code of the function, shifted by one and by the other of these and combined.
    pub const CALLEE: usize = size_of::<Callee>();
    pub const CALLEES: usize = Callees::SIZE;
    pub const PLACE: [i64; 2] = [4, 14];
    pub const CALLEE_DIRECT: usize = core::mem::offset_of!(Callee, direct);
    pub const CALLEE_DATA: usize = core::mem::offset_of!(Callee, data);
    pub const CALLEE_CODE: usize = core::mem::offset_of!(Callee, code);
    pub const CALLEE_FUNC: usize = core::mem::offset_of!(Callee, func);
    pub const CALLEE_REGISTERS: usize = core::mem::offset_of!(Callee, registers);
    pub const CALLEE_PARAMS: usize = core::mem::offset_of!(Callee, params);
    pub const CALLEE_WRAPS_THIS: usize = core::mem::offset_of!(Callee, wraps_this);

    /// Of a frame, whose fields are words but the function's number and whether it constructs.
    pub const FRAME: usize = size_of::<Frame>();
    pub const FUNC: usize = core::mem::offset_of!(Frame, func);
    pub const LOADED: usize = core::mem::offset_of!(Frame, loaded);
    pub const PC: usize = core::mem::offset_of!(Frame, pc);
    pub const INSN: usize = core::mem::offset_of!(Frame, insn);
    /// See [`Frame::NOWHERE`].
    pub const NOWHERE: i64 = Frame::NOWHERE as i64;
    pub const BASE: usize = core::mem::offset_of!(Frame, base);
    pub const COUNT: usize = core::mem::offset_of!(Frame, registers);
    pub const NOTE: usize = core::mem::offset_of!(Frame, note);
    /// What is there: see [`Frame::SLOW`] and those after it.
    pub const NOTE_SLOW: i64 = Frame::SLOW.cast_signed();
    pub const NOTE_OVER: i64 = Frame::OVER.cast_signed();
    pub const NOTE_OVER_SHIFT: i64 = Frame::OVER_SHIFT as i64;
    /// The same for so many merged functions, the last one's site being the one with this number.
    pub const fn note_merged(site: usize, depth: usize) -> i64 {
        ((site as u64) << Frame::SITE_SHIFT | (depth as u64) << Frame::KINDS.count_ones() | Frame::MERGED).cast_signed()
    }
    pub const RET: usize = core::mem::offset_of!(Frame, ret);
    pub const SIDE: usize = core::mem::offset_of!(Frame, side);
    pub const ARGC: usize = core::mem::offset_of!(Frame, argc);
    pub const CONSTRUCT: usize = core::mem::offset_of!(Frame, construct);
    /// What `SIDE` is in the common case.
    pub const NO_HEADER: usize = Frame::NO_HEADER;
}

const _: () = assert!(size_of::<Callee>() == 64 && size_of::<Direct>() == 64 && size_of::<InContext>() == 16);
/// The two are written at once, and whether a frame is of a constructor is above the function's number in one word. In [`Callee`] it is the same.
const _: () = assert!(CallLayout::INSN == CallLayout::PC + 8 && CallLayout::FUNC == CallLayout::LOADED + 8);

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

/// The code of functions that machine code called, with all it takes to call them again: from a function that would be three more places in memory one after the other.
#[repr(C, align(64))]
struct Callee {
    /// The functions' [`j8framework::Code`], or [`Callee::NONE`]. Theirs is all here but for the context that each was made in.
    code: u64,
    /// The rest is as in [`CallLayout`].
    func: u64,
    direct: u64,
    data: u64,
    registers: u16,
    params: u16,
    wraps_this: bool,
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
    /// Where the function's registers end, from the first one of the caller, and by which number to enter it.
    end: Cell<u32>,
    number: Cell<u32>,
    known: Cell<InContext>,
    /// The call; where its window starts, the number of arguments and where the result goes.
    pc: u32,
    win: u16,
    argc: u16,
    ret: u16,
    /// How often it was another function since the last collection.
    others: Cell<u16>,
    /// The function takes only objects as they are for `this`.
    wraps_this: Cell<bool>,
    /// It is an [`Op::Construct`], and the caller has made the object, or left `new.target` in its place for a derived constructor. That is also in the register
    /// after the arguments.
    construct: bool,
}

// SAFETY: as for `Site`.
unsafe impl Send for Direct {}
unsafe impl Sync for Direct {}

impl Direct {
    pub const WORD: usize = core::mem::offset_of!(Self, word);
    pub const ENTER: usize = core::mem::offset_of!(Self, enter);
    pub const DATA: usize = core::mem::offset_of!(Self, data);
    pub const END: usize = core::mem::offset_of!(Self, end);
    pub const NUMBER: usize = core::mem::offset_of!(Self, number);
    pub const PC: usize = core::mem::offset_of!(Self, pc);
    pub const WIN: usize = core::mem::offset_of!(Self, win);
    pub const ARGC: usize = core::mem::offset_of!(Self, argc);
    pub const RET: usize = core::mem::offset_of!(Self, ret);
    pub const OTHERS: usize = core::mem::offset_of!(Self, others);
    pub const KNOWN: usize = core::mem::offset_of!(Self, known);
    pub const WRAPS_THIS: usize = core::mem::offset_of!(Self, wraps_this);
    pub const CONSTRUCT: usize = core::mem::offset_of!(Self, construct);
    pub const SIZE: usize = size_of::<Self>();
    /// So many others are looked at before it is taken to be a call of many functions.
    pub const MANY: u16 = 16;

    fn new(pc: u32, w: Insn) -> Self {
        let (win, argc) = (w.b(), w.a());
        // A method's result takes its place.
        let ret = if matches!(w.op(), Some(Op::Call | Op::Construct)) { w.d() } else { win };
        let (enter, data, end, number, others) = (Cell::new(0), Cell::new(core::ptr::null()), Cell::new(0), Cell::new(0), Cell::new(0));
        Self { word: Cell::new(Callee::NONE), enter, data, end, number, known: Cell::new(InContext::NONE), pc, win, argc, ret, others, wraps_this: Cell::new(false), construct: w.op() == Some(Op::Construct) }
    }

    /// The calls of a function that machine code for any page finds by their number here, which is the same in each: by the instruction.
    pub fn all(code: &Code) -> impl Iterator<Item = (u32, Insn)> {
        (0..).zip(code.insns.iter().copied()).filter(|(_, w)| matches!(w.op(), Some(Op::Call | Op::CallNamed | Op::CallGlobal)))
    }

    fn forget(&self) {
        self.word.set(Callee::NONE);
        self.known.set(InContext::NONE);
        self.others.set(0);
    }

    /// The function in the call's window is the one to go to from now on, if nothing but its frame has to be made for it.
    /// It is not if it is of another realm than the caller, which marks its objects `here`.
    fn look(&self, exe: &Executor<'_>, here: u16, callee: j8framework::Value<'_>) {
        self.others.set(self.others.get() + 1);
        let Some(closure) = callee.as_object().filter(|o| o.get().owner() == here).and_then(|o| o.closure()) else { return };
        let loaded = exe.code(&closure);
        let Some(prepared) = loaded.prepared.get() else { return };
        let enter = if self.construct {
            prepared.heat.enter.get().filter(|_| prepared.heat.registers.get() > 0 && loaded.constructs_lean(prepared))
        } else {
            loaded.direct.get()
        };
        let Some(enter) = enter else { return };
        // Machine code that is still called is to stay, though nobody but this sees it.
        prepared.heat.used.set(true);
        self.enter.set(enter.0.get());
        self.wraps_this.set(loaded.wraps_this.get());
        self.data.set(core::ptr::from_ref(prepared));
        self.known.set(InContext::of(callee, &closure));
        self.number.set(Machine::called(self.argc.into(), prepared.params.into()));
        self.end.set(u32::from(self.win) + u32::from(prepared.heat.registers.get()));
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
    /// The functions that got newer machine code, by address, whose older code is still called, and how many calls there may be of that.
    renewed: core::cell::RefCell<Vec<usize>>,
    directs: Cell<usize>,
    /// How often machine code was entered since the first of them.
    entered: Cell<u32>,
}

impl Callees {
    /// Few enough for all to stay near the processor: functions that are called only once for each object go through here too, and a look at a place
    /// that is far away costs as much as one at the function.
    const SIZE: usize = 1 << 8;

    /// The table for `generation`.
    fn of(&self, generation: u64) -> *const Callee {
        if self.generation.replace(generation) != generation {
            // SAFETY: no machine code runs, or what does goes on only after it was entered again.
            unsafe { self.forget() };
        } else if self.entered.get() > 0 {
            self.entered.set(self.entered.get() + 1);
            if self.entered.get() > Self::PATIENCE {
                // SAFETY: as above.
                unsafe { self.lead_on() };
            }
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
        self.renewed.borrow_mut().clear();
        self.entered.set(0);
        self.calls().iter().flat_map(|calls| &**calls).for_each(Direct::forget);
    }

    /// For each function with newer machine code there are so many calls to look through.
    const EACH: usize = 1 << 10;
    /// Machine code is entered so often at most until the newer code of a function is called.
    const PATIENCE: u32 = 1 << 10;

    /// The calls that are left.
    fn calls(&self) -> core::cell::RefMut<'_, Vec<Arc<[Direct]>>> {
        let mut calls = self.calls.borrow_mut();
        calls.retain(|calls| Arc::strong_count(calls) > 1);
        self.directs.set(calls.iter().map(|calls| calls.len()).sum());
        calls
    }

    /// The function with `data` got newer machine code. The older code stays as good as it was, so that calls may go on to it for a while: a page that loads
    /// has thousands of calls, and to look through all for each function takes longer than to run the older code.
    ///
    /// # Safety
    /// As for [`Self::forget`].
    unsafe fn renew(&self, data: &ExecutionData) {
        self.renewed.borrow_mut().push(core::ptr::from_ref(data).addr());
        self.entered.set(self.entered.get().max(1));
        if self.renewed.borrow().len() * Self::EACH >= self.directs.get() {
            // SAFETY: the caller's.
            unsafe { self.lead_on() };
        }
    }

    /// Calls of the functions that got newer machine code go there from now on.
    ///
    /// # Safety
    /// As for [`Self::forget`].
    #[cold]
    unsafe fn lead_on(&self) {
        self.entered.set(0);
        let mut renewed = self.renewed.borrow_mut();
        renewed.sort_unstable();
        for callee in self.table.get().into_iter().flatten() {
            // SAFETY: the caller's.
            unsafe { *callee.get() = Self::none() };
        }
        for call in self.calls().iter().flat_map(|calls| &**calls) {
            if renewed.binary_search(&call.data.get().addr()).is_ok() {
                call.forget();
            }
        }
        renewed.clear();
    }

    fn none() -> Callee {
        Callee { direct: 0, data: 0, code: Callee::NONE, func: 0, registers: 0, params: 0, wraps_this: false }
    }
}

/// How a property instruction found what it last looked for, for the compiler to make code for that only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    /// It has not run, or found something else.
    None,
    /// Data property `slot` of the object or of the prototype so many steps `above` it. `bare` if the object itself had no properties at all, as most arrays, maps and sets.
    Found { above: u8, slot: u32, bare: bool },
    /// A store added data property `slot`. If it was an assignment, there was none with the name in the `depth` prototypes of the object, or with `over`
    /// only in the last of these, where it may be written. `bare` as before.
    Adds { depth: u8, slot: u32, bare: bool, over: bool },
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
    /// Where machine code for the pages after this one is to go, see [`Self::for_later`].
    pub later: Option<Arc<dyn Shelf>>,
    /// How many sites the function has from earlier machine code: those of this one are numbered from there.
    pub sites: usize,
    /// The address of what it finds in prototypes, see [`ic::Reaches`], or 0.
    pub reaches: usize,
    /// The address of [`Places`], which stay where they are, if the machine code may have it in it, or 0.
    pub places: usize,
    /// The address of [`Places::changes`], as with `places`.
    pub changes: usize,
    /// The address of the calls it makes by itself, each a [`Direct`], and which these are, sorted: the function, 0 for this one and else the place
    /// among `callees` and one, and the instruction.
    pub calls: (usize, Vec<(u32, u32)>),
    /// Whether the function has machine code already.
    pub again: bool,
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
    /// The function takes only objects as they are for `this`.
    pub wraps_this: bool,
    /// It is a constructor whose parent makes the object.
    pub derived: bool,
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
    /// The calls that went to one function, or to none so far.
    pub steady: Box<[u32]>,
    /// The numbers of the names of the properties that instructions read, if the machine code is for this run only.
    names: Box<[(u32, crate::lookups::Name)]>,
    /// The calls that so far went to one native function, by instruction.
    natives: Box<[(u32, ic::Likely)]>,
    /// By place among the property instructions: the number of the name of each that ran, or 0; none if the machine code is for other runs too.
    numbers: Box<[u32]>,
    /// The instructions that have not run, sorted.
    unrun: Box<[u32]>,
    /// By place among the property caches: what the machine code can go by, if it may take for granted that things stay as they were and leave if not.
    shapes: Box<[Option<ic::Shapes>]>,
    /// As that, for objects of several shapes.
    cases: Box<[Vec<ic::Case>]>,
    /// See [`ic::Ic::is_varied`].
    varied: Box<[bool]>,
    /// By instruction, sorted: see [`Self::marks`].
    marks: Box<[(u32, Marked)]>,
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

/// A property that an instruction finds in objects of many shapes, by the marks that these have.
#[derive(Clone, Debug)]
pub struct Marked {
    /// The mark of its name, see [`j8framework::ShapeMarks`].
    pub mark: u16,
    /// The places in the object itself to look for it at, one after the other.
    pub at: Vec<usize>,
    /// Whether the instruction found nothing else so far.
    pub whole: bool,
}

impl Source {
    /// `kept`: where the function that is compiled keeps what its machine code has in it, if that may be anything of this heap.
    fn new(exe: &Executor<'_>, loaded: &Loaded, prepared: &ExecutionData, kept: Option<&mut crate::Relied>) -> Self {
        let trusts = kept.is_some();
        let is_property = |pc: u32| matches!(loaded.bytecode().insns[pc as usize].op(), Some(Op::GetNamed | Op::SetNamed | Op::SetNamedSloppy | Op::DefineNamed | Op::CallNamed));
        let all_missed: Box<[u32]> = prepared.heat.missed.borrow_mut().given_up(is_property);
        let (mut shapes, mut cases) = (Vec::new(), Vec::new());
        if let Some(kept) = kept {
            let missed: alloc::collections::BTreeSet<_> = all_missed.iter().filter(|&&pc| is_property(pc)).map(|&pc| prepared.feedback[pc as usize]).collect();
            let calls: alloc::collections::BTreeMap<_, _> = prepared.calls.get().into_iter().flatten().filter(|(pc, _)| loaded.bytecode().insns[*pc as usize].op() == Some(Op::CallNamed)).map(|(pc, seen)| (prepared.feedback[*pc as usize], seen.asks().filter(|&asks| asks != j8framework::Asks::HasOwnCalled))).collect();
            for (ic, i) in prepared.ics.iter().zip(0..) {
                let one = ic.shapes(kept, calls.get(&i).copied()).filter(|_| !missed.contains(&i));
                cases.push(if one.is_some() { Vec::new() } else { ic.cases(kept) });
                shapes.push(one);
            }
        }
        let marks = if trusts { Self::find_marks(exe, loaded, prepared, &shapes) } else { Box::default() };
        Self {
            wraps_this: loaded.wraps_this.get(),
            derived: loaded.derived,
            marks,
            shapes: shapes.into(),
            cases: cases.into(),
            varied: prepared.ics.iter().map(ic::Ic::is_varied).collect(),
            trusts,
            missed: all_missed,
            code: loaded.shared_bytecode(),
            caches: prepared.feedback.iter().zip(&loaded.bytecode().insns).map(|(&i, w)| if w.op() == Some(Op::Call) { NO_IC } else { i }).collect(),
            hints: prepared.ics.iter().map(ic::Ic::hint).collect(),
            kinds: prepared.kinds.iter().map(Cell::get).collect(),
            globals: prepared.globals.iter().map(ic::GlobalIc::is_data).collect(),
            images: prepared.images.iter().map(j8framework::Image::form).collect(),
            steady: prepared.calls.get().into_iter().flatten().filter(|(_, seen)| matches!(seen.seen(), ic::CallSeen::None | ic::CallSeen::Function(_) | ic::CallSeen::Bound(_))).map(|(pc, _)| *pc).collect(),
            idle: prepared.calls.get().into_iter().flatten().filter(|(_, seen)| seen.seen() == ic::CallSeen::None).map(|(pc, _)| *pc).collect(),
            names: if trusts { Self::names(exe, loaded) } else { Box::default() },
            natives: prepared.calls.get().into_iter().flatten().filter_map(|(pc, seen)| Some((*pc, seen.likely()?))).collect(),
            numbers: if trusts { prepared.names.iter().map(|name| name.get().0).collect() } else { Box::default() },
            unrun: prepared.unrun().collect(),
        }
    }

    /// Without all that is only so in the page that it is of.
    fn for_any_page(self) -> Self {
        Self { trusts: false, shapes: Box::default(), cases: Box::default(), marks: Box::default(), names: Box::default(), numbers: Box::default(), ..self }
    }

    /// See [`Nature`].
    pub fn nature(&self) -> Nature {
        Nature { wraps_this: self.wraps_this, derived: self.derived }
    }

    /// See [`Self::marks`]: for all instructions that met objects of several shapes.
    fn find_marks(exe: &Executor<'_>, loaded: &Loaded, prepared: &ExecutionData, shapes: &[Option<ic::Shapes>]) -> Box<[(u32, Marked)]> {
        let places = exe.lookups.places();
        let insns = loaded.bytecode().insns.iter().zip(0..);
        let reads = insns.filter_map(|(w, pc)| {
            let at = prepared.feedback[pc as usize] as usize;
            let (name, writes) = match w.op()? {
                Op::GetNamed => (w.b(), false),
                Op::CallNamed => (w.d(), false),
                Op::SetNamed | Op::SetNamedSloppy => (w.b(), true),
                _ => return None,
            };
            if shapes.get(at).is_none_or(Option::is_some) {
                return None;
            }
            let text = Executor::name_at(loaded, usize::from(name));
            let (slots, whole) = prepared.ics.get(at)?.common();
            let number = exe.lookups.name(text).0;
            if slots.is_empty() || number == 0 || number >= j8framework::Shared::NAMES || text == "length" {
                return None;
            }
            Some((pc, Marked { mark: places.mark(number, text, writes)?, at: slots, whole }))
        });
        reads.collect()
    }

    /// The marks by which the instruction at `pc` finds its property, if objects of several shapes that came to it have it at the same place.
    pub fn marks(&self, pc: usize) -> Option<&Marked> {
        let pc = u32::try_from(pc).ok()?;
        self.marks.binary_search_by_key(&pc, |&(pc, _)| pc).ok().map(|i| &self.marks[i].1)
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

    /// Whether the instruction at `pc` has come to something else than machine code was made for so often that it is no longer made for that.
    pub fn is_missed(&self, pc: usize) -> bool {
        u32::try_from(pc).is_ok_and(|pc| self.missed.binary_search(&pc).is_ok())
    }

    /// Whether the machine code may take anything for granted, see [`Self::trusts`].
    pub fn guesses(&self) -> bool {
        self.trusts
    }

    fn names(exe: &Executor<'_>, loaded: &Loaded) -> Box<[(u32, crate::lookups::Name)]> {
        let insns = loaded.bytecode().insns.iter().zip(0..);
        insns.filter_map(|(w, pc)| Some((pc, exe.lookups.name(Executor::name_at(loaded, Self::name_read(*w)?))))).collect()
    }

    /// The number of the name that the property instruction at `pc` is for, if it is known: it stays the same for as long as the engine runs.
    pub fn number(&self, pc: usize) -> Option<u32> {
        self.numbers.get(self.cache(pc)? as usize).copied().filter(|&number| number != 0)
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
        self.native(pc).map(|likely| likely.asks).filter(|&asks| asks != j8framework::Asks::Nothing)
    }

    /// The native function that the call at `pc` has always been of.
    pub fn native(&self, pc: usize) -> Option<ic::Likely> {
        let pc = u32::try_from(pc).ok()?;
        self.natives.binary_search_by_key(&pc, |&(pc, _)| pc).ok().map(|i| self.natives[i].1)
    }

    /// Whether typed arrays, too, have a property called `name` where ordinary objects do.
    pub fn is_common(name: &str) -> bool {
        ic::Ic::name_ok(name)
    }

    /// The instructions that did not run, sorted, see [`Self::is_unrun`].
    pub fn all_unrun(&self) -> &[u32] {
        &self.unrun
    }

    /// Whether the instruction at `pc` has not run, though the interpreter has run the function for a while: then it is not worth compiling.
    pub fn is_unrun(&self, pc: usize) -> bool {
        u32::try_from(pc).is_ok_and(|pc| self.unrun.binary_search(&pc).is_ok())
    }
}

impl ExecutionData {
    /// As [`Self::watch`], for a function that ran in other pages too: all but the instructions `unrun` did there. Gives how many did not.
    fn watch_on(&self, code: &Code, unrun: &[u32]) -> usize {
        self.watch();
        for ((handler, &w), pc) in self.handlers.iter().zip(&code.insns).zip(0..) {
            if unrun.binary_search(&pc).is_err() {
                handler.set(interp::HandlerIndex::of(w, self.records.get()));
            }
        }
        self.unrun().count()
    }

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

    /// Whether the function that it is for is still there, or its code is kept for the next one: a page may have been left meanwhile.
    pub fn is_wanted(&self) -> bool {
        Arc::strong_count(&self.made) > 1 || self.shelf.as_ref().is_some_and(|shelf| shelf.keeps())
    }

    /// The same function for the pages that load the script after this one, if this is the first that does. Its own machine code takes for granted what is so in
    /// this page. That for the others is not to keep it waiting, and can be made when there is nothing else to do.
    #[must_use]
    pub fn for_later(self) -> Option<Self> {
        let shelf = self.later?;
        Some(Self::ahead(self.source.for_any_page(), shelf))
    }

    fn ahead(source: Source, shelf: Arc<dyn Shelf>) -> Self {
        Self { shelf: Some(shelf), later: None, source, callees: Vec::new(), sites: 0, reaches: 0, places: 0, changes: 0, calls: (0, Vec::new()), again: false, made: Arc::default() }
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
    /// The turns of loops since it was last hot that were taken together, see `batch_counted`.
    pub(crate) batched: Cell<u16>,
    pub(crate) count: Cell<u32>,
    /// The first of the calls that code for any page makes by itself, see [`Direct::all`], if there is such code. They are among `calls`.
    directs: Cell<*const Direct>,
    /// Whether it was given away to be compiled for the pages after this one, before its own machine code.
    ahead: Cell<bool>,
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
    missed: core::cell::RefCell<Missed>,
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
    /// Whether its last machine code is the first and has no others merged into it, and how often it was seen to run since then.
    simple: Cell<bool>,
    samples: Cell<u32>,
    /// Whether other pages with its script ran it before.
    again: Cell<bool>,
    /// Whether its last machine code is from a shelf.
    found: Cell<bool>,
    /// Whether the shelf has the better code of it, which is for any page too. It is made once.
    better: Cell<bool>,
    /// All sites, if they are of more than one.
    all_sites: core::cell::RefCell<Box<[Site]>>,
}

impl Default for Heat {
    fn default() -> Self {
        // The first call is the first look.
        Self { batched: Cell::new(0), count: Cell::new(u32::MAX - 1), waits: Cell::new(0), looks: Cell::new(0), stage: core::cell::RefCell::default(), enter: Cell::new(None), registers: Cell::new(0), entries: Cell::new(&[]), sites: Cell::new(core::ptr::null()), strays: Cell::new(0), unrun: Cell::new(0), used: Cell::new(false), seen: Cell::new(0), all: core::cell::RefCell::default(), all_sites: core::cell::RefCell::default(), kept: core::cell::RefCell::default(), reaches: core::cell::RefCell::default(), calls: core::cell::RefCell::default(), missed: core::cell::RefCell::default(), misses: Cell::new(0), apart: Cell::new(false), guesses: Cell::new(false), merged: core::cell::RefCell::default(), held: Cell::new(false), rests: Cell::new(0), directs: Cell::new(core::ptr::null()), ahead: Cell::new(false), simple: Cell::new(false), samples: Cell::new(0), again: Cell::new(false), found: Cell::new(false), better: Cell::new(false) }
    }
}

impl Loaded {
    /// Whether it is a constructor that is given the object it fills, and does not ask what else it was called for.
    pub(crate) fn constructs_plainly(&self, prepared: &ExecutionData) -> bool {
        (self.constructs || self.class_constructor) && !self.derived && !prepared.keeps_args && !prepared.asks_target
    }

    /// Whether it is a constructor whose frame needs no header: one as above, or a derived one, which finds `new.target` in the place of `this`.
    pub(crate) fn constructs_lean(&self, prepared: &ExecutionData) -> bool {
        self.constructs_plainly(prepared) || self.derived && !prepared.keeps_args
    }

    /// Lets machine code call the function's without asking, where nothing else is to be done.
    fn lead_there(&self, prepared: &ExecutionData) {
        let heat = &prepared.heat;
        self.direct.set(heat.enter.get().filter(|_| heat.registers.get() > 0 && !prepared.keeps_args && !self.class_constructor));
    }
}

/// The instructions for which machine code expected something else than it met.
#[derive(Default)]
struct Missed {
    /// By instruction: for how much of the machine code that was, and the number of the last of it.
    of: alloc::collections::BTreeMap<u32, (u8, u32)>,
    /// How often the function was compiled, also as a part of others.
    times: u32,
    /// Whether there are any that the function's own machine code does not know of.
    new: bool,
}

impl Missed {
    /// The caches of properties know what was met then, so the next machine code is made for that too. After so many times it expects nothing any more.
    const CHANCES: u8 = 3;

    fn note(&mut self, pc: u32) {
        let (count, last) = self.of.entry(pc).or_insert((0, 0));
        if *count == 0 || *last != self.times {
            (*count, *last, self.new) = (count.saturating_add(1), self.times, true);
        }
    }

    /// The instructions that new machine code is to expect nothing for.
    fn given_up(&mut self, is_property: impl Fn(u32) -> bool) -> Box<[u32]> {
        self.times = self.times.wrapping_add(1);
        self.of.iter().filter(|&(&pc, &(count, _))| count >= if is_property(pc) { Self::CHANCES } else { 1 }).map(|(&pc, _)| pc).collect()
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
        self.missed.borrow_mut().note(pc);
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
                let rest = Machine { enter: old.enter, launcher: old.launcher, entries: Box::default(), sites: old.sites.iter().map(Site::again).collect(), better: old.better, local: old.local, unrun: Box::default(), memory: Box::new(()) };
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

    /// As [`Self::warm`]. False, and nothing counted, if there is more to do than to count.
    #[inline]
    pub(crate) fn stays_cold(&self, prepared: &ExecutionData) -> bool {
        let n = prepared.heat.count.get().wrapping_add(1);
        let cold = prepared.heat.is_made() || n < self.machine_threshold.0;
        if cold && !prepared.heat.is_made() {
            prepared.heat.count.set(n);
        }
        cold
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
        const MISSES: u32 = 200;
        // What a new one gains is the less the more there were.
        let misses = MISSES << heat.all.borrow().len().min(8);
        let wrong = (heat.missed.borrow().new || heat.apart.get()) && heat.misses.get() >= misses;
        if !wrong && heat.strays.get() < self.worth(prepared) || !matches!(*heat.stage.borrow(), Stage::Made) {
            return;
        }
        heat.strays.set(0);
        if wrong || prepared.unrun().count() != heat.unrun.get() {
            self.ask(loaded, prepared);
            self.take_up(loaded, prepared);
        }
    }

    /// Whether the first machine code of a function is to have no others merged into it. While a page loads, hundreds of functions wait to be compiled,
    /// and most do not run for long: that takes a third of the time so, and the code is a third as large. Tests that compile early want all there is.
    fn begins_simple(&self, loaded: &Loaded) -> bool {
        const LEAST: u32 = 100;
        self.machine_threshold.0 >= LEAST && !self.lasts(loaded)
    }

    /// The execution has used up what it was granted, some thousand instructions: looks which functions run now. Those with simple machine code that are
    /// seen again and again get better one.
    #[cold]
    pub(crate) fn sample(&self, st: &State<'_>) {
        // The active function earns a full sample. Its callers can benefit
        // from inlining, but they may spend most of their time in a callee
        // that cannot be inlined. Count those observations in quarters.
        const CREDIT: [u32; 3] = [4, 2, 1];
        const SEEN: u32 = 32 * CREDIT[0];
        /// Better code from a shelf is nearly as good as what is made for the page, and many pages are done before they need that.
        const SEEN_BETTER: u32 = 8 * SEEN;
        if let Some(f) = st.frames.last() {
            // SAFETY: as below.
            let heat = unsafe { f.loaded.get() }.prepared.get().map(|prepared| &prepared.heat);
            let which = heat.filter(|heat| heat.is_made()).map_or(0, |heat| if heat.found.get() { 2 } else { 1 });
            counts::add(&counts::SEEN[which]);
        }
        for (f, credit) in st.frames.iter().rev().zip(CREDIT) {
            // SAFETY: a frame's code lives as long as the frame.
            let loaded: &Loaded = unsafe { f.loaded.get() };
            let Some(prepared) = loaded.prepared.get() else { continue };
            let heat = &prepared.heat;
            if heat.is_made() && matches!(*heat.stage.borrow(), Stage::Asked(_)) {
                self.take_up(loaded, prepared);
            } else if heat.simple.get() && matches!(*heat.stage.borrow(), Stage::Made) {
                heat.samples.set(heat.samples.get() + credit);
                // A longer body costs more to recompile. Require another
                // interval for each 128 instructions, capped so a busy
                // large function still makes progress.
                let intervals = 1 + (prepared.handlers.len() / 128).min(3) as u32;
                if heat.samples.get() < if heat.better.get() { SEEN_BETTER } else { SEEN } * intervals {
                    continue;
                }
                heat.simple.set(false);
                let mut callees = Vec::new();
                self.callees(&mut callees, &mut Vec::new(), (None, 0, None), (&loaded.bytecode().insns, prepared), Some(&mut crate::Relied::default()), None);
                // Else there is nothing that the first left out, unless that was for any page.
                if !callees.is_empty() || self.shelf_of(loaded).is_some() {
                    self.ask(loaded, prepared);
                }
            }
        }
    }

    /// How often a function with machine code has to stray before it is compiled again: that takes the longer the longer it is, and what is left
    /// to find is the rarer the more often it was compiled.
    ///
    /// While a page loads, long functions run once, one loop after the other, and each stays with the interpreter until this is reached. That
    /// is some thousand rounds, which take about as long as another thread needs to compile the function.
    fn worth(&self, prepared: &ExecutionData) -> u32 {
        /// So many instructions count as much as a function itself.
        const LONG: usize = 300;
        /// After so many versions it takes twice as long.
        const PATIENT: usize = 4;
        let long = u32::try_from(1 + prepared.handlers.len() / LONG).unwrap_or(u32::MAX);
        let before = prepared.heat.all.borrow().len() - 1;
        self.machine_threshold.0.div_ceil(2).saturating_mul(long).saturating_mul(1 << (before / PATIENT).min(8))
    }

    /// How long before it is compiled a function starts to note whom it calls.
    fn last_look(&self) -> u32 {
        (self.machine_threshold.0 / 4).min(100)
    }

    /// Where the machine code of the function is from, unless a debugger is to see each instruction.
    fn shelf_of<'l>(&self, loaded: &'l Loaded) -> Option<&'l Arc<dyn Shelf>> {
        loaded.script()?.shelf.as_ref().filter(|_| self.debug.is_none())
    }

    /// See [`Shelf::lasts`].
    fn lasts(&self, loaded: &Loaded) -> bool {
        self.shelf_of(loaded).is_some_and(|shelf| shelf.lasts())
    }

    /// Whether the calls of a function can go without a frame, as far as that is not up to its instructions.
    fn merges(loaded: &Loaded, prepared: &ExecutionData, construct: bool) -> bool {
        (if construct { loaded.constructs_plainly(prepared) } else { !loaded.class_constructor }) && !(loaded.generator || loaded.asynchronous || prepared.keeps_args)
    }

    /// The first register of the window for a getter that machine code of a function calls: after the function's own.
    fn getter_window(code: &Code) -> usize {
        usize::from(code.registers).max(2 + usize::from(code.params))
    }

    /// Adds the small functions that calls of the one with `prepared` went to, which is at `by`, and those that calls of these did if there may be `more`
    /// levels. `kept` is as for [`Source::new`]. With `shelf` only functions of scripts that are on it as well: the others may not go where it goes.
    fn callees<'l>(&'l self, to: &mut Vec<Called>, all: &mut Vec<(&'l Loaded, &'l ExecutionData)>, (by, more, budget): (Option<usize>, usize, Option<usize>), (insns, prepared): (&[Insn], &ExecutionData), mut kept: Option<&mut crate::Relied>, shelf: Option<&Arc<dyn Shelf>>) {
        /// The most instructions of one, and of one that is called less often than its caller.
        const SMALL: [usize; 2] = [100, 20];
        /// The most functions for one, where those that are hardly longer than a call count for a quarter.
        const MOST: usize = 64;
        const TINY: usize = 12;
        let weight = |prepared: &ExecutionData| if prepared.handlers.len() <= TINY { 1 } else { 4 };
        let often = self.last_look() / 2;
        // What is kept for another run has one function for each call.
        let several = kept.is_some();
        let calls = prepared.calls.get().into_iter().flatten().filter(|(_, seen)| several || seen.seen() != ic::CallSeen::Many).flat_map(|(pc, seen)| seen.targets().map(|(func, bound)| (*pc, func, bound, seen.count() < often)));
        let gets = insns.iter().zip(0..).filter(|(w, _)| matches!(w.op(), Some(Op::GetNamed | Op::SetNamed | Op::SetNamedSloppy)));
        let getters = gets.filter_map(|(_, pc)| Some((pc, prepared.property_ic(pc as usize)))).filter(|(_, ic)| matches!(ic.hint(), Hint::Accessor { .. }));
        for (pc, func, bound, seldom) in calls.chain(getters.filter_map(|(pc, ic)| Some((pc, ic.called()?, false, false)))) {
            let Some(loaded) = self.live_function(func) else { continue };
            if shelf.is_some_and(|shelf| !self.shelf_of(loaded).is_some_and(|other| Arc::ptr_eq(shelf, other))) {
                continue;
            }
            let most = SMALL[usize::from(seldom)];
            // The whole initial job has one inlining budget, including nested
            // callees. Later optimized jobs retain their usual weight limit.
            let most = budget.map_or(most, |n| {
                let spent = all.iter().map(|(_, data)| data.handlers.len()).sum::<usize>();
                most.min(32).min(n.saturating_sub(spent))
            });
            let Some(prepared) = loaded.prepared.get().filter(|p| p.handlers.len() <= most && Self::merges(loaded, p, insns[pc as usize].op() == Some(Op::Construct))) else { continue };
            // One that calls itself would come up again and again.
            let mut above = by;
            let twice = loop {
                let Some(i) = above else { break false };
                if core::ptr::eq(all[i].0, loaded) {
                    break true;
                }
                above = to[i].by;
            };
            if twice || all.iter().map(|(_, prepared)| weight(prepared)).sum::<usize>() >= MOST * 4 {
                continue;
            }
            to.push(Called { pc, by, bound, source: Source::new(self, loaded, prepared, kept.as_deref_mut()) });
            all.push((loaded, prepared));
            if more > 0 {
                self.callees(to, all, (Some(to.len() - 1), more - 1, budget), (&loaded.bytecode().insns, prepared), kept.as_deref_mut(), shelf);
            }
        }
    }

    /// A compact loop that has already taken many back edges. Look at calls
    /// only at a tier boundary, never in the interpreter's dispatch path.
    fn busy_loop(&self, prepared: &ExecutionData) -> bool {
        self.debug.is_none()
            && self.machine_threshold.0 >= 100
            && prepared.handlers.len() <= 48
            && matches!(&*prepared.loops, [turns] if turns.get() >= self.machine_threshold.0 / 2)
    }

    /// An unvisited branch does not disqualify a loop. At least one call must
    /// have kept a single JS target through half the feedback interval.
    fn steady_calls(&self, prepared: &ExecutionData) -> bool {
        let Some(calls) = prepared.calls.get() else { return false };
        calls.iter().all(|(_, site)| matches!(site.seen(), ic::CallSeen::None | ic::CallSeen::Function(_)))
            && calls.iter().any(|(_, site)| site.count() >= self.last_look() / 2 && matches!(site.seen(), ic::CallSeen::Function(_)))
    }

    /// An engine loop with one observed script callback can compile that call for this realm.
    /// The shared version of the loop must never refer to the page's function.
    fn local_twin_callback(&self, loaded: &Loaded, prepared: &ExecutionData) -> bool {
        if !loaded.twin.get() || !self.busy_loop(prepared) {
            return false;
        }
        let Some([(_, site)]) = prepared.calls.get().map(|calls| &calls[..]) else { return false };
        let ic::CallSeen::Function(id) = site.seen() else { return false };
        site.count() >= self.last_look() / 2 && self.live_function(id).is_some_and(|callee| {
            callee.prepared.get().is_some_and(|data| data.handlers.len() <= 12 && Self::merges(callee, data, false))
        })
    }

    /// A loop can call a wrapper which in turn calls very small functions.
    /// Give those sites one ordinary observation interval before asking the
    /// worker. Each helper starts recording just once.
    fn observe_wrappers(&self, prepared: &ExecutionData) -> bool {
        let mut started = false;
        for (_, site) in prepared.calls.get().into_iter().flatten() {
            let ic::CallSeen::Function(id) = site.seen() else { continue };
            if site.count() < self.last_look() / 2 {
                continue;
            }
            let Some(wrapper) = self.live_function(id) else { continue };
            let Some(data) = wrapper.prepared.get() else { continue };
            if data.handlers.len() <= 32 && data.loops.is_empty() && data.calls.get().is_none()
                && !data.heat.is_made() && wrapper.bytecode().insns.iter().any(ExecutionData::is_call)
            {
                data.record_calls(wrapper.bytecode());
                started = true;
            }
        }
        started
    }

    /// So many times hot, a function is compiled whatever patience there is left for others: one long loop would take all of it, in the interpreter.
    const ENOUGH: u8 = 8;

    /// So often a function of a script that was loaded before runs at least until it is compiled, for the compiler to know which of its instructions run.
    const AGAIN: u32 = 32;

    /// Takes a function that is hot a step further. Functions whose machine code lasts are compiled after half the calls and without
    /// patience: it is for the next time as well.
    #[cold]
    fn hot(&self, loaded: &Loaded, prepared: &ExecutionData) {
        let heat = &prepared.heat;
        let batched = heat.batched.replace(0);
        if self.waits_for_batches(prepared, batched) && !self.lasts(loaded) {
            return heat.count.set(0);
        }
        if matches!(*heat.stage.borrow(), Stage::New) {
            let (machine, before) = match self.shelf_of(loaded).map(|shelf| shelf.find(loaded.bytecode(), loaded.nature())) {
                Some(Ok(machine)) => (Some(machine), 0),
                Some(Err(before)) => (None, before),
                None => (None, 0),
            };
            /// So often a function runs before it gets the machine code that was kept, for what better one is to go by.
            const LEARN: u32 = 16;
            let found = machine.is_some();
            counts::add(&counts::RAN);
            if found {
                counts::add(&counts::FOUND);
                heat.found.set(true);
                heat.better.set(machine.as_ref().is_some_and(|machine| machine.better));
                // What better code is to go by: to learn that anew in each page would leave out what the machine code ran here without the interpreter.
                if let Some(machine) = machine.as_ref().filter(|_| !self.lasts(loaded) && self.debug.is_none()) {
                    heat.unrun.set(prepared.watch_on(loaded.bytecode(), &machine.unrun));
                }
                let made = Arc::new(OnceBox::default());
                made.get_or_init(|| machine);
                heat.stage.replace(Stage::Asked(made));
            } else {
                heat.stage.replace(Stage::Interpreted);
            }
            if (found || before > 0) && !self.lasts(loaded) {
                // It waits for nobody, but the page has come as far as if it had: else the functions of scripts that are new would wait for longer.
                self.patience.set(self.patience.get().saturating_sub(Self::ENOUGH.into()));
            }
            let learn = if loaded.twin.get() { 1 } else { LEARN };
            if found && self.machine_threshold.0 > LEARN && !self.lasts(loaded) && self.debug.is_none() {
                prepared.record_calls(loaded.bytecode());
                heat.simple.set(true);
                return heat.count.set(self.machine_threshold.0 - learn);
            }
            if !found && self.machine_threshold.0 > 1 {
                if self.wasm_tier.is_some() && self.debug.is_none() {
                    prepared.watch();
                }
                if before > 0 && self.debug.is_none() && self.machine_threshold.0 >= 100 {
                    // Earlier pages with the script called it too, most likely as often as this one will: all those calls together are to be enough. What is
                    // made is for the pages after this one as well, and these may be many that do not call it often, one by one.
                    heat.again.set(true);
                    let calls = (self.machine_threshold.0 / (before + 1)).max(Self::AGAIN);
                    // The last of them note whom it calls.
                    let noted = calls.checked_sub(self.last_look());
                    if noted.is_none() {
                        prepared.record_calls(loaded.bytecode());
                    }
                    heat.count.set(1 + self.machine_threshold.0 - noted.unwrap_or(calls));
                    return heat.seen.set(heat.count.get());
                }
                let early = if self.lasts(loaded) { self.machine_threshold.0 / 2 } else { 0 };
                heat.count.set(1 + self.last_look() + early);
                return heat.seen.set(heat.count.get());
            }
        } else if let Some(left) = self.patience.get().checked_sub(1).filter(|_| heat.waits.get() < Self::ENOUGH && !self.lasts(loaded) && !heat.again.get() && !heat.found.get()) {
            let observe = self.busy_loop(prepared) && self.shelf_of(loaded).is_none();
            if observe && prepared.calls.get().is_none() && loaded.bytecode().insns.iter().any(ExecutionData::is_call) {
                // Gather the same feedback as an ordinary first job, while
                // startup still defers less frequently used functions.
                prepared.record_calls(loaded.bytecode());
                return heat.count.set(self.machine_threshold.0 - self.last_look());
            }
            if !observe || !self.steady_calls(prepared) {
                // The pages after this one need not wait as long.
                if heat.waits.get() == 0
                    && self.debug.is_none()
                    && let Some(later) = loaded.script().and_then(|script| script.later.as_ref())
                {
                    if prepared.calls.get().is_none() {
                        prepared.record_calls(loaded.bytecode());
                        return heat.count.set(self.machine_threshold.0 - self.last_look());
                    }
                    if let Some(tier) = &self.wasm_tier {
                        heat.ahead.set(true);
                        tier.script_later(MachineJob::ahead(Source::new(self, loaded, prepared, None), Arc::clone(later)));
                    }
                }
                heat.count.set(0);
                heat.waits.set(heat.waits.get() + 1);
                return self.patience.set(left);
            }
        }
        heat.count.set(0);
        if matches!(*heat.stage.borrow(), Stage::Interpreted) {
            if prepared.calls.get().is_none() && self.machine_threshold.0 > 1 {
                prepared.record_calls(loaded.bytecode());
                return heat.count.set(self.machine_threshold.0 - self.last_look());
            }
            if self.busy_loop(prepared) && self.shelf_of(loaded).is_none() && self.steady_calls(prepared) && self.observe_wrappers(prepared) {
                return heat.count.set(self.machine_threshold.0 - self.last_look());
            }
            self.ask(loaded, prepared);
        }
        self.take_up(loaded, prepared);
    }

    /// Whether a function that got hot by its only loop, most turns of which were taken together, can wait: machine code takes long to pay for itself then,
    /// and other functions need the threads that make it. Not for ever, as it is faster in the end.
    fn waits_for_batches(&self, prepared: &ExecutionData, batched: u16) -> bool {
        /// So many times hot, it waits no longer.
        const TIMES: u32 = 64;
        let threshold = self.machine_threshold.0;
        batched != 0
            && threshold >= 100
            && u32::from(batched) >= threshold.div_ceil(2)
            && matches!(&*prepared.loops, [turns] if turns.get() < threshold.saturating_mul(TIMES))
            && self.debug.is_none()
            && prepared.calls.get().is_none()
            && matches!(*prepared.heat.stage.borrow(), Stage::Interpreted)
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
        // Of a page's script the first machine code is kept and, once the function was seen to run often, better code. What comes after that is made for
        // this page. Unless this page runs instructions that none did before: the next one will too.
        let first = heat.all.borrow().is_empty();
        let more = heat.found.get() && prepared.unrun().count() != heat.unrun.get();
        let shelf = self.shelf_of(loaded).filter(|shelf| shelf.lasts() || !heat.is_made() || !loaded.twin.get() && (!heat.better.get() || more));
        let trusts_page = TRUSTS.load(core::sync::atomic::Ordering::Relaxed);
        let shared_twin = shelf.filter(|shelf| first && trusts_page && !shelf.lasts() && self.local_twin_callback(loaded, prepared));
        let shelf = shelf.filter(|_| shared_twin.is_none());
        heat.better.set(heat.better.get() || heat.is_made() && shelf.is_some());
        // What is kept would be wrong elsewhere.
        let trusts = trusts_page && shelf.is_none() && heat.all.borrow().len() < VERSIONS;
        let mut kept = trusts.then(crate::Relied::default);
        let source = Source::new(self, loaded, prepared, kept.as_mut());
        let (mut callees, mut all) = (Vec::new(), Vec::new());
        // Each level is a frame that may have to be opened.
        let more = if trusts { MachineCtx::SPARE - 2 } else { 0 };
        let simple = first && self.begins_simple(loaded);
        // Only page-local jobs can rely on the observed callees. Retain the
        // normal promotion path if the loop outlives this small first job.
        let early = simple && trusts && self.busy_loop(prepared) && self.steady_calls(prepared);
        let alone = simple && !early;
        heat.simple.set(simple || shelf.is_some_and(|shelf| !shelf.lasts()));
        heat.samples.set(0);
        if !alone {
            let limits = if early { (None, more.min(1), Some(64)) } else { (None, more, None) };
            self.callees(&mut callees, &mut all, limits, (&loaded.bytecode().insns, prepared), kept.as_mut(), shelf);
        }
        let mut reaches = 0;
        let mut calls = (0, Vec::new());
        if let Some(kept) = kept {
            let mut records = Vec::new();
            heat.merged.replace(all.iter().map(|(loaded, _)| loaded.id).collect());
            for (which, (loaded, prepared)) in (0..).zip([(loaded, prepared)].into_iter().chain(all)) {
                let insns = &loaded.bytecode().insns;
                for (pc, seen) in prepared.calls.get().into_iter().flatten() {
                    let w = insns[*pc as usize];
                    if matches!(seen.seen(), ic::CallSeen::Function(_) | ic::CallSeen::Bound(_)) && matches!(w.op(), Some(Op::Call | Op::CallNamed | Op::Construct)) {
                        calls.1.push((which, *pc));
                        records.push(Direct::new(*pc, w));
                    }
                }
            }
            if !records.is_empty() {
                let new: Arc<[Direct]> = records.into();
                calls.0 = new.as_ptr().expose_provenance();
                self.callees.directs.set(self.callees.directs.get() + new.len());
                self.callees.calls.borrow_mut().push(Arc::clone(&new));
                heat.calls.borrow_mut().push(new);
            }
            if !kept.reaches.is_empty() {
                let new = ic::Reaches::new(kept.reaches);
                reaches = new.address();
                heat.reaches.borrow_mut().push(new);
            }
            let mut all = heat.kept.borrow_mut();
            let mut shapes = kept.shapes;
            shapes.sort_unstable_by_key(|shape| shape.id());
            shapes.dedup();
            // SAFETY: what was found in the caches is there, and so is what these come from.
            shapes.iter().for_each(|shape| all.shapes.extend(unsafe { shape.shape() }.before()));
            all.shapes.extend(shapes);
            all.shapes.sort_unstable_by_key(|shape| shape.id());
            all.shapes.dedup();
            all.codes.extend(kept.codes);
        }
        heat.unrun.set(source.unrun.len());
        heat.missed.borrow_mut().new = false;
        heat.misses.set(0);
        heat.apart.set(false);
        heat.guesses.set(trusts);
        let (places, changes) = if source.guesses() { (core::ptr::from_ref(self.lookups.places()).expose_provenance(), Places::changes().expose_provenance()) } else { (0, 0) };
        // The separate shareable job strips page feedback and has no merged callees.
        let later = shared_twin.cloned().or_else(|| loaded.script().filter(|_| shelf.is_none() && !heat.is_made() && !heat.ahead.get()).and_then(|script| script.later.clone()));
        let job = MachineJob { shelf: shelf.cloned(), later, source, callees, sites, reaches, places, changes, calls, again: heat.is_made(), made: Arc::clone(&made) };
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
                if !heat.all.borrow().is_empty() {
                    heat.found.set(false);
                }
                counts::add(if heat.found.get() { &counts::FOUND_USED } else { &counts::MADE_USED });
                let entries = machine.entries.iter().copied().chain(core::iter::repeat(Machine::NO_ENTRY));
                for ((handler, entry), &w) in prepared.handlers.iter().zip(entries).zip(&loaded.bytecode().insns) {
                    if entry != Machine::NO_ENTRY {
                        handler.set(interp::HandlerIndex::MACHINE);
                    } else if handler.get() == interp::HandlerIndex::MACHINE {
                        handler.set(interp::HandlerIndex::of(w, prepared.records.get()));
                    }
                }
                if !machine.local && heat.directs.get().is_null() {
                    let calls: Arc<[Direct]> = Direct::all(loaded.bytecode()).map(|(pc, w)| Direct::new(pc, w)).collect();
                    heat.directs.set(calls.as_ptr());
                    if !calls.is_empty() {
                        self.callees.directs.set(self.callees.directs.get() + calls.len());
                        self.callees.calls.borrow_mut().push(Arc::clone(&calls));
                        heat.calls.borrow_mut().push(calls);
                    }
                }
                heat.enter.set(Some(machine.enter));
                self.launcher.set(Some(machine.launcher));
                let registers = prepared.params.checked_add(2).map(|n| n.max(prepared.registers));
                heat.registers.set(registers.unwrap_or(0));
                // Those since it was asked for are of the older code, and say nothing of this.
                heat.misses.set(0);
                heat.strays.set(0);
                loaded.lead_there(prepared);
                heat.entries.set(&raw const *machine.entries);
                let mut all = heat.all.borrow_mut();
                all.push(Arc::clone(made));
                let mut machines = all.iter().flat_map(|m| m.get()).flatten();
                if all.len() == 1 {
                    heat.sites.set(machine.sites.as_ptr());
                } else {
                    // SAFETY: the machine code that has the executor do this reads nothing there meanwhile.
                    unsafe { self.callees.renew(prepared) };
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
    pub(crate) fn run_machine<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, loaded: &Loaded, prepared: &ExecutionData, budget: &mut Budget<'_>, kept: &mut Option<MachineCtx>) -> Result<Flow<'scope>, Error> {
        let next = prepared.heat.entry(st.f().insn);
        debug_assert!(next.is_some(), "an entry of machine code");
        let launcher = self.launcher.get().expect("came with the machine code");
        let ctx = match kept {
            Some(ctx) => {
                ctx.renew(a, st, prepared, budget);
                ctx
            }
            None => kept.insert(MachineCtx::new(self, launcher, a, st, prepared, budget)),
        };
        ctx.next = next;
        // SAFETY: `ctx` refers to what lives until this returns, and until then nothing else uses that. `next` is of the last frame.
        let same = unsafe {
            while let Some(next) = ctx.next.take() {
                let a = &*ctx.a.cast::<Scope<'_, '_>>();
                if cfg!(debug_assertions) {
                    let f = (*ctx.st.cast::<State<'scope>>()).f_mut();
                    (f.pc, f.insn) = (Frame::NOWHERE, Frame::NOWHERE);
                }
                ctx.launch(self, a, launcher, next);
            }
            let st = &mut *ctx.st.cast::<State<'scope>>();
            debug_assert!(st.frames.iter().rev().take(64).all(|f| f.pc != Frame::NOWHERE && f.insn != Frame::NOWHERE), "machine code left without saying where to go on");
            // All in between used what they needed.
            let top = st.frames.last().map_or(0, Frame::top);
            st.regs.resize(top, j8framework::Value::Undefined);
            st.frames.last().is_some_and(|f| core::ptr::eq::<Loaded>(f.loaded.get(), loaded))
        };
        // The interpreter goes on where the last instruction it ran for the machine code left off.
        let left = match ctx.left.take() {
            // Mostly, and then there is nothing to move.
            Some(Ok(Flow::Turn)) => return Ok(Flow::Turn),
            // It may be in another function by now.
            None | Some(Ok(Flow::Next)) => return Ok(if same { Flow::Next } else { Flow::Turn }),
            Some(left) => left,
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
            unsafe {
                Self::for_machine(ctx, pc, const { interp::turns(OP) }, |exe, a, st, loaded, prepared, w, budget| {
                    if const { OP == Op::GetKeyed.code() } && let Some(done) = Self::get_listed(a, st, w) {
                        return done;
                    }
                    exe.step_op::<OP, false>(a, st, loaded, prepared, w, budget)
                })
            }
        }
    }

    /// Does `w`, a [`Op::GetKeyed`], if it is for the element at an index of an object of the embedder's, such as a list of elements of a page.
    #[inline]
    fn get_listed<'scope>(a: &mut Scope<'scope, '_>, st: &mut State<'scope>, w: Insn) -> Option<Result<Flow<'scope>, Error>> {
        let base = st.f().base;
        let (o, key) = (st.regs[base + usize::from(w.a())].as_object()?, st.regs[base + usize::from(w.b())].as_number()?);
        let got = a.get_listed(o, key)?;
        Some(got.map(|v| {
            st.regs[base + usize::from(w.d())] = v;
            Flow::Next
        }))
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
        // One of another realm runs in an execution of its own.
        let closure = callee.as_object().filter(|o| o.get().owner() == ctx.owner)?.closure()?;
        let loaded = exe.code(&closure);
        let prepared: &ExecutionData = loaded.prepared.get()?;
        // First, as it may give the function better machine code.
        exe.top_up(a, st, budget);
        let enter = prepared.heat.enter.get()?;
        if !prepared.heat.used.replace(true) {
            loaded.lead_there(prepared);
        }
        let registers = usize::from(prepared.heat.registers.get());
        let top = base + registers;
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
            let before = f.base;
            let window = st.regs.as_mut_ptr().add(base);
            window.write(callee);
            window.add(1).write(if NEW && loaded.derived { this } else { receiver });
            ctx.frame = ctx.frame.add(1);
            ctx.frame.write(Frame { func: closure.func, loaded: loaded.into(), pc: Frame::ENTERED[0], insn: Frame::ENTERED[1], base, registers, ret: ret - before, side, argc, note: if side == Frame::NO_HEADER { Frame::PLAIN } else { Frame::SLOW }, construct: NEW });
        }
        (ctx.number, ctx.prepared) = (Machine::called(argc, prepared.params.into()), prepared);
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
            None if class.has_ordinary_properties() && !class.props().is_dict() => class.props().read_data(class.props().position("prototype")?)?.as_object()?,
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
            ctx.settle();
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
        let (exe, a, st) = unsafe { (&*ctx.exe.cast::<Executor<'_>>(), &mut *ctx.a.cast::<Scope<'_, '_>>(), ctx.state()) };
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
            // The interpreter opens the twin's frame, until that has machine code.
            Some(native) if native.twin.is_some_and(|twin| exe.interprets_twin(a, twin, &st.regs[args.clone()])) => return None,
            // As in `machine_quick`: it runs no script, or says so.
            Some(native) if let Some(v) = native.quick.filter(|_| !a.is_elsewhere(o)).and_then(|quick| quick(a, this, &st.regs[args.clone()])) => Ok(v),
            Some(native) if native.forward == j8framework::Forward::No => exe.native_at(a, level, j8framework::Value::Undefined, |a| {
                if native.twin.is_some() {
                    exe.want_twins(a, &st.regs[args.clone()]);
                }
                a.at_home_of(o, |a| (native.f)(a, this, &st.regs[args]))
            }),
            Some(_) => return None,
            None if o.closure().is_some() => return None,
            None => {
                let (f, _) = o.native_closure()?;
                exe.native_at(a, level, j8framework::Value::Undefined, |a| a.at_home_of(o, |a| f(a, o, this, &st.regs[args])))
            }
        };
        // SAFETY: the caller's.
        Some(unsafe { Self::native_done(ctx, pc, made, ret) })
    }

    /// As [`Self::call_native`] for a constructor.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline]
    unsafe fn construct_native(ctx: &mut MachineCtx, pc: usize, win: usize, argc: usize, ret: usize) -> Option<usize> {
        // SAFETY: the caller's.
        let (exe, a, st) = unsafe { (&*ctx.exe.cast::<Executor<'_>>(), &mut *ctx.a.cast::<Scope<'_, '_>>(), ctx.state()) };
        let level = st.level() + 1;
        let f = st.f_mut();
        let (base, ret) = (f.base + win, f.base + ret);
        (f.insn, f.pc) = (pc, pc + 1);
        let (callee, new_target) = (st.regs[base], st.regs[base + 1]);
        let o = callee.as_object()?;
        let native = o.native().filter(|native| native.constructor && native.forward == j8framework::Forward::No)?;
        if level >= crate::STACK_LIMIT {
            return None;
        }
        let made = exe.native_at(a, level, new_target, |a| a.at_home_of(o, |a| (native.f)(a, j8framework::Value::Undefined, &st.regs[base + 2..base + 2 + argc])));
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
            None => match getter.quiet() {
                Some(_) => Self::quietly(a, getter, o),
                None => self.lookups.constant(a.mc.generation(), o, getter).or_else(|| self.given(a, getter, o)),
            },
        };
        v.map_or(ValueBits::UNINIT, j8framework::Value::bits)
    }

    /// As [`Self::without_call`], for the accessor `text`, which machine code finds by itself from now on if it can.
    #[inline]
    fn find_given<'scope>(&self, a: &Scope<'scope, '_>, o: JsObject<'scope>, getter: JsObject<'scope>, name: Name, text: &str) -> u64 {
        let v = self.without_call(a, o, getter);
        if v != ValueBits::UNINIT {
            self.share_given(getter, o, name, text);
        }
        v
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
        if o.get().props().is_dict() {
            return exe.lookups.in_dict(o, name, || Self::name_at(loaded, usize::from(loaded.bytecode().insns[pc as usize].b())));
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

    /// Has `getter`, whose function `f` is not of a script, give the property of `of` that instruction `pc` reads. None if it is called too deep.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline]
    unsafe fn ask_native<'scope>(ctx: *mut MachineCtx, pc: u32, (f, getter): (j8framework::ClosureFn, JsObject<'scope>), of: j8framework::Value<'scope>, ret: usize) -> Option<usize> {
        // SAFETY: the caller's.
        unsafe {
            let (exe, a, st) = (&*(*ctx).exe.cast::<Executor<'_>>(), &mut *(*ctx).a.cast::<Scope<'scope, '_>>(), (*ctx).state());
            let level = st.level() + 1;
            if level >= crate::STACK_LIMIT {
                return None;
            }
            let frame = st.f_mut();
            (frame.insn, frame.pc) = (pc as usize, pc as usize + 1);
            let made = exe.native_at(a, level, j8framework::Value::Undefined, |a| a.at_home_of(getter, |a| f(a, getter, of, &[])));
            Some(Self::native_done(&mut *ctx, pc as usize, made, ret))
        }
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

    /// As [`Self::open_known`] for a call of `Function.prototype.call`, whose window becomes that of the function it calls: what the most calls that come here
    /// are of. If that is not for machine code, the window is as it was.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline]
    unsafe fn open_forwarded(ctx: &mut MachineCtx, pc: usize, win: usize, argc: usize, ret: usize) -> Option<Enter> {
        // SAFETY: the caller's, whose window has the callee, the receiver and that many arguments.
        unsafe {
            let (base, [through, target]) = Self::callee(ctx, win);
            if argc == 0 || through.as_object()?.native()?.forward != j8framework::Forward::Call || target.as_object()?.closure().is_none() {
                return None;
            }
            let window = ctx.regs.add(base + win).cast::<j8framework::Value<'_>>().cast_mut();
            let this = *window.add(2);
            core::ptr::copy(window.add(1), window, 1 + argc);
            // One less fills the last place no more, and the function writes what it reads there.
            if let Some(enter) = Self::open_known::<false>(ctx, pc, base + win, [target, this], argc - 1, base + ret) {
                return Some(enter);
            }
            core::ptr::copy(window, window.add(1), 1 + argc);
            window.write(through);
            None
        }
    }

    /// As [`Self::open_known`] for a call of a native function that has a twin with machine code, which is called instead. If it has none, the window is as it
    /// was.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline]
    unsafe fn open_twin(ctx: &mut MachineCtx, pc: usize, win: usize, argc: usize, ret: usize) -> Option<Enter> {
        // SAFETY: the caller's, whose window has the callee, the receiver and that many arguments.
        unsafe {
            let (base, [callee, this]) = Self::callee(ctx, win);
            let twin = callee.as_object().filter(|o| o.get().owner() == ctx.owner)?.native()?.twin?;
            let (exe, a, st) = (&*ctx.exe.cast::<Executor<'_>>(), &mut *ctx.a.cast::<Scope<'_, '_>>(), ctx.state());
            let first = base + win + 2;
            if st.regs.capacity() < first + j8framework::Twin::ARGUMENTS {
                return None;
            }
            let window = st.regs.as_mut_ptr().add(first);
            let (function, given) = exe.twin_for(a, twin, this, core::slice::from_raw_parts(window, argc))?;
            // The twin would only be interpreted.
            exe.code(&function.as_object()?.closure()?).prepared.get()?.heat.enter.get()?;
            let window = window.cast::<[j8framework::Value<'_>; j8framework::Twin::ARGUMENTS]>();
            let was = window.read();
            window.write(given);
            let enter = Self::open_known::<false>(ctx, pc, base + win, [function, this], given.len(), base + ret);
            if enter.is_none() {
                window.write(was);
            }
            enter
        }
    }

    native! {
        /// See [`Helpers::call`].
        fn machine_call[](ctx: *mut MachineCtx, pc: u32, win: u32, argc: u32, ret: u32) -> usize {
            let (win, mut argc, ret) = (win as usize, argc as usize, ret as usize);
            // SAFETY: the machine code's.
            unsafe {
                let native = Self::callee(&*ctx, win).1[0].as_object().and_then(|o| o.native());
                if let Some(native) = native {
                    if native.forward == j8framework::Forward::Call
                        && let Some(enter) = Self::open_forwarded(&mut *ctx, pc as usize, win, argc, ret)
                    {
                        return enter.0.get();
                    }
                    if native.twin.is_some()
                        && let Some(enter) = Self::open_twin(&mut *ctx, pc as usize, win, argc, ret)
                    {
                        return enter.0.get();
                    }
                }
                let plain = |ctx: &MachineCtx| Self::callee(ctx, win).1[0].as_object().is_some_and(|o| o.closure().is_some());
                if !plain(&*ctx)
                    && native.is_none_or(|native| native.forward == j8framework::Forward::No)
                    && let Some(status) = Self::call_native(&mut *ctx, pc as usize, win, argc, ret)
                {
                    return status;
                }
                if let Some(count) = Self::unwrap_for_machine(&mut *ctx, win, argc) {
                    argc = count;
                    if let Some(enter) = Self::open_twin(&mut *ctx, pc as usize, win, argc, ret) {
                        return enter.0.get();
                    }
                    if !plain(&*ctx) && let Some(status) = Self::call_native(&mut *ctx, pc as usize, win, argc, ret) {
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
                let (base, [class, target]) = Self::callee(&*ctx, win);
                let callee = (*(*ctx).exe.cast::<Executor<'_>>()).maker(class);
                let window = (*ctx).regs.add(base + win).cast::<j8framework::Value<'_>>().cast_mut();
                window.write(callee);
                match Self::open_known::<true>(&mut *ctx, pc as usize, base + win, [callee, target], argc, base + ret) {
                    Some(enter) => {
                        // Who has the instruction.
                        let by = (*(*ctx).frame.sub(1)).loaded.get();
                        let (loaded, prepared) = ((*(*ctx).frame).loaded.get(), &*(*ctx).prepared);
                        if by.bytecode().insns[pc as usize].op() == Some(Op::Construct) && loaded.constructs_lean(prepared) {
                            let made = Some(window.add(1).read()).filter(|_| !loaded.derived);
                            by.prepared().image(pc as usize).note_new(&*(*ctx).a.cast::<Scope<'_, '_>>(), made, [class, target], callee);
                        }
                        enter.0.get()
                    }
                    None if let Some(status) = Self::construct_native(&mut *ctx, pc as usize, win, argc, ret) => status,
                    None => Self::for_call(ctx, pc, &mut |exe, a, st, loaded, prepared, w, budget| {
                        if w.op() == Some(Op::Construct) {
                            // It keeps what `class` was, which the window has no more.
                            return exe.step_op::<{ Op::Construct.code() }, false>(a, st, loaded, prepared, w, budget);
                        }
                        let (callee, target) = (st.regs[base + win], st.regs[base + win + 1]);
                        Self::served(budget, exe.construct_from(a, st, callee, crate::Args::Regs { first: base + win + 2, count: argc }, target, base + win, base + ret))
                    }),
                }
            }
        }
    }

    /// Opens the frame of the function that does what instruction `pc` is, `w`, for the proxy `of`, at `top`. None if `of` is another object.
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    #[inline]
    unsafe fn open_proxied<'scope>(ctx: *mut MachineCtx, (pc, w): (u32, Insn), of: j8framework::Value<'scope>, (base, top): (usize, usize), ret: usize) -> Option<usize> {
        /// How many registers it takes for the call.
        const WINDOW: usize = 7;
        if of.as_object().is_none_or(|o| o.is_plain()) {
            return None;
        }
        // SAFETY: the caller's.
        unsafe {
            let (exe, a, (_, prepared)) = (&*(*ctx).exe.cast::<Executor<'_>>(), &mut *(*ctx).a.cast::<Scope<'scope, '_>>(), (*ctx).running());
            let st = (*ctx).state();
            let register = |r: u16| st.regs[base + usize::from(r)];
            let given = register(w.d());
            let (key, value) = match w.op()? {
                Op::GetNamed => (None, None),
                Op::SetNamed => (None, Some((given, true))),
                Op::SetNamedSloppy => (None, Some((given, false))),
                Op::GetKeyed => (Some(register(w.b())), None),
                Op::SetKeyed => (Some(register(w.b())), Some((given, true))),
                Op::SetKeyedSloppy => (Some(register(w.b())), Some((given, false))),
                _ => return None,
            };
            let key = match (key, prepared.code.constants.get(usize::from(w.b()))) {
                (Some(key), _) => key,
                (None, Some(j8bytecode::Constant::String(s))) => a.kept_name(&prepared.strings[usize::from(w.b())], s).into(),
                (None, _) => return None,
            };
            let ([twin, handler], args) = exe.proxied(a, of, key, value)?;
            let argc = args.len() - usize::from(value.is_none());
            if st.regs.capacity() >= top + WINDOW {
                st.regs.as_mut_ptr().add(top + 2).cast::<[j8framework::Value<'_>; 5]>().write(args);
                if let Some(enter) = Self::open_known::<false>(&mut *ctx, pc as usize, top, [twin, handler], argc, ret) {
                    return Some(enter.0.get());
                }
            }
            let ([twin, handler], args) = ([twin, handler].map(j8framework::Value::bits), args.map(j8framework::Value::bits));
            // The values are of the scope that runs.
            Some(Self::for_call(ctx, pc, &mut |exe, a, st, _, _, _, budget| {
                let ([twin, handler], args) = ([twin, handler].map(|v| j8framework::Value::from_bits(v)), args.map(|v| j8framework::Value::from_bits(v)));
                Self::served(budget, exe.call_from(a, st, twin, handler, crate::Args::Values(&args[..argc]), top, ret))
            }))
        }
    }

    /// Has instruction `pc`, of operation `op`, write to a property of `of` what is in register `d` of the frame at `base`: opens the frame of the setter
    /// at `top`, if it is one of a script. As [`Self::machine_getter`].
    ///
    /// # Safety
    /// As for [`Self::for_machine`].
    unsafe fn call_setter<'scope>(ctx: *mut MachineCtx, (pc, op, d): (u32, Op, usize), of: j8framework::Value<'scope>, (base, top): (usize, usize), ret: usize) -> usize {
        // SAFETY: the caller's.
        unsafe {
            let (exe, a, (loaded, prepared)) = (&*(*ctx).exe.cast::<Executor<'_>>(), &*(*ctx).a.cast::<Scope<'scope, '_>>(), (*ctx).running());
            let setter = of.as_object().and_then(|o| {
                let ic = prepared.property_ic(pc as usize);
                if ic.is_new() {
                    return None;
                }
                let found = ic.accessor(o).and_then(|found| found.set);
                let name = || prepared.property_name(exe, pc as usize, Self::name_at(loaded, loaded.bytecode().insns[pc as usize].b().into()));
                found.or_else(|| exe.lookups.setter(a.mc, o, name())).filter(|setter| setter.closure().is_some())
            });
            let Some(setter) = setter else {
                return if op == Op::SetNamed {
                    Self::for_machine(ctx, pc, false, |exe, a, st, loaded, prepared, w, budget| exe.step_op::<{ Op::SetNamed.code() }, false>(a, st, loaded, prepared, w, budget)) as usize
                } else {
                    Self::for_machine(ctx, pc, false, |exe, a, st, loaded, prepared, w, budget| exe.step_op::<{ Op::SetNamedSloppy.code() }, false>(a, st, loaded, prepared, w, budget)) as usize
                };
            };
            // There is room for a window after each frame's: see `MachineCtx::MERGED`.
            let st = (*ctx).state();
            let given = st.regs[base + d];
            st.regs.as_mut_ptr().add(top + 2).write(given);
            match Self::open_known::<false>(&mut *ctx, pc as usize, top, [setter.into(), of], 1, ret) {
                Some(enter) => enter.0.get(),
                None => {
                    let [setter, of, given] = [setter.into(), of, given].map(j8framework::Value::bits);
                    // The values are of the scope that runs.
                    Self::for_call(ctx, pc, &mut |exe, a, st, _, _, _, budget| {
                        let [setter, of, given] = [setter, of, given].map(|v| j8framework::Value::from_bits(v));
                        Self::served(budget, exe.call_from(a, st, setter, of, crate::Args::Values(&[given]), top, ret))
                    })
                }
            }
        }
    }

    native! {
        /// See [`Helpers::getter`].
        fn machine_getter[](ctx: *mut MachineCtx, pc: u32, x: u32, registers: u32, ret: u32) -> usize {
            // SAFETY: the machine code's.
            unsafe {
                if x & Helpers::IN_PLACE != 0 {
                    let (base, [getter, of]) = Self::callee(&*ctx, registers as usize);
                    if let (Some(getter), Some(o)) = (getter.as_object(), of.as_object())
                        && let Some(v) = Self::quietly(&*(*ctx).a.cast::<Scope<'_, '_>>(), getter, o)
                    {
                        let frame = (*ctx).state().f_mut();
                        (frame.insn, frame.pc) = (pc as usize, pc as usize + 1);
                        return Self::native_done(&mut *ctx, pc as usize, Ok(v), base + ret as usize);
                    }
                    if let Some(getter) = getter.as_object()
                        && let Some((f, _)) = getter.native_closure()
                        && let Some(status) = Self::ask_native(ctx, pc, (f, getter), of, base + ret as usize)
                    {
                        return status;
                    }
                }
                let (base, [of, _]) = Self::callee(&*ctx, (x & !Helpers::IN_PLACE) as usize);
                let top = base + registers as usize;
                let w = (*ctx).running().0.bytecode().insns[pc as usize];
                if let Some(entered) = Self::open_proxied(ctx, (pc, w), of, (base, top), base + ret as usize) {
                    return entered;
                }
                if let Some(op @ (Op::SetNamed | Op::SetNamedSloppy)) = w.op() {
                    return Self::call_setter(ctx, (pc, op, w.d().into()), of, (base, top), base + ret as usize);
                }
                // The others only come here if they may meet a proxy, which this is not.
                match w.op() {
                    Some(Op::GetKeyed) => return Self::for_machine(ctx, pc, false, |exe, a, st, loaded, prepared, w, budget| exe.step_op::<{ Op::GetKeyed.code() }, false>(a, st, loaded, prepared, w, budget)) as usize,
                    Some(Op::SetKeyed) => return Self::for_machine(ctx, pc, false, |exe, a, st, loaded, prepared, w, budget| exe.step_op::<{ Op::SetKeyed.code() }, false>(a, st, loaded, prepared, w, budget)) as usize,
                    Some(Op::SetKeyedSloppy) => return Self::for_machine(ctx, pc, false, |exe, a, st, loaded, prepared, w, budget| exe.step_op::<{ Op::SetKeyedSloppy.code() }, false>(a, st, loaded, prepared, w, budget)) as usize,
                    _ => {}
                }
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
                if let Some((f, _)) = getter.native_closure()
                    && let Some(status) = Self::ask_native(ctx, pc, (f, getter), of, base + ret as usize)
                {
                    return status;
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
            let (exe, a, prepared, of) = unsafe {
                let ctx = &*ctx;
                (&*ctx.exe.cast::<Executor<'_>>(), &*ctx.a.cast::<Scope<'_, '_>>(), ctx.running().1, j8framework::Value::from_bits(of))
            };
            exe.find_for(a, prepared, pc, of)
        }
    }

    native! {
        /// See [`Helpers::find_in`].
        fn machine_find_in[](ctx: *mut MachineCtx, at: u64, of: u64) -> u64 {
            // SAFETY: the machine code's, which got the address from the site of the function, and gives a value.
            let (exe, a, prepared, of) = unsafe {
                let prepared = core::ptr::with_exposed_provenance::<ExecutionData>((at & ((1 << Helpers::PC_SHIFT) - 1)) as usize);
                (&*(*ctx).exe.cast::<Executor<'_>>(), &*(*ctx).a.cast::<Scope<'_, '_>>(), &*prepared, j8framework::Value::from_bits(of))
            };
            exe.find_for(a, prepared, (at >> Helpers::PC_SHIFT) as u32, of)
        }
    }

    /// The property that instruction `pc` of the function with `prepared` is for of `of`: see [`Helpers::find`]. Nothing here runs a script or collects.
    fn find_for<'scope>(&self, a: &Scope<'scope, '_>, prepared: &ExecutionData, pc: u32, of: j8framework::Value<'scope>) -> u64 {
        let Some(w) = prepared.code.insns.get(pc as usize) else { return ValueBits::UNINIT };
        if of.as_object().is_none() && let Some(v) = self.lookups.known_of_primitive(a, of, prepared.known_name(pc as usize)) {
            return v.bits();
        }
        let name = Self::text_in(&prepared.code, usize::from(if w.op() == Some(Op::CallNamed) { w.d() } else { w.b() }));
        let number = prepared.property_name(self, pc as usize, name);
        let ic = prepared.property_ic(pc as usize);
        if let Some(o) = of.as_object().filter(|o| o.get().props().is_dict())
            && let Some(found) = self.lookups.in_dict(o, number, || name)
        {
            return match found {
                Found::Value(v) => {
                    self.lookups.share_in_dict(o, number);
                    v.bits()
                }
                Found::Getter(getter) => self.without_call(a, o, getter),
            };
        }
        if let Some(o) = of.as_object().filter(|_| ic.met_many()) && let Some(found) = self.lookups.near(o, number) {
            return match found {
                Found::Value(v) => {
                    self.lookups.share(o, number, name);
                    v.bits()
                }
                Found::Getter(getter) => self.find_given(a, o, getter, number, name),
            };
        }
        let o = match of.kind() {
            ValueKind::Object(o) => o,
            ValueKind::String(_) => return ic.string_value(a.context.string_proto).or_else(|| self.lookups.of_primitive(a, of, number, name)).map_or(ValueBits::UNINIT, j8framework::Value::bits),
            _ => return self.lookups.of_primitive(a, of, number, name).map_or(ValueBits::UNINIT, j8framework::Value::bits),
        };
        if name == "length" {
            if let Some(length) = o.array_length() {
                return j8framework::Value::from(f64::from(length)).bits();
            }
            if let Some(v) = self.lookups.length(a.mc, o) {
                return v.bits();
            }
        }
        if let Some(v) = ic.keep_export(a.mc, o, name) {
            return v.bits();
        }
        if let Some(v) = ic.get(o) {
            if o.get().is_plain() {
                self.lookups.keep_found(ic, o, number);
                self.lookups.share(o, number, name);
            }
            return v.bits();
        }
        if ic.absent(o) {
            self.lookups.keep_found(ic, o, number);
            self.lookups.share(o, number, name);
            return ValueBits::UNDEFINED;
        }
        if let Some(getter) = ic.accessor(o).and_then(|found| found.get) {
            return self.find_given(a, o, getter, number, name);
        }
        match self.lookups.get(a, ic, o, number) {
            Some(Found::Value(v)) => {
                self.lookups.share(o, number, name);
                v.bits()
            }
            Some(Found::Getter(getter)) => self.find_given(a, o, getter, number, name),
            None => ValueBits::UNINIT,
        }
    }

    native! {
        /// See [`Helpers::quick`].
        fn machine_quick[](ctx: *mut MachineCtx, argc: u32, window: u64) -> u64 {
            // SAFETY: the machine code's, whose window has the callee, the receiver and that many arguments. A quick function runs no script, so that
            // the registers stay where they are.
            let window = unsafe { core::slice::from_raw_parts(core::ptr::with_exposed_provenance::<j8framework::Value<'_>>(usize::try_from(window).unwrap_or(0)), 2 + argc as usize) };
            let [callee, this, args @ ..] = window else { return ValueBits::UNINIT };
            let Some(o) = callee.as_object() else { return ValueBits::UNINIT };
            let Some(native) = o.native() else { return ValueBits::UNINIT };
            if native.asks != j8framework::Asks::Nothing
                && let [key, ..] = args
                && let Some(answer) = native.asks.answer(*this, *key)
            {
                return answer.bits();
            }
            // SAFETY: as above.
            let a = unsafe { &mut *(*ctx).a.cast::<Scope<'_, '_>>() };
            native.quick.filter(|_| !a.is_elsewhere(o)).and_then(|quick| quick(a, *this, args)).map_or(ValueBits::UNINIT, j8framework::Value::bits)
        }
    }

    native! {
        /// See [`Helpers::next`].
        #[expect(clippy::cast_precision_loss, reason = "the length is far below 2^53")]
        fn machine_next[](ctx: *mut MachineCtx, places: u32, window: u64, of: u64) -> u64 {
            // SAFETY: the machine code's, whose window has these registers. What steps such an iterator runs no script, so that they stay where they are.
            unsafe {
                let window = core::ptr::with_exposed_provenance_mut::<j8framework::Value<'_>>(usize::try_from(window).unwrap_or(0));
                let [iterator, next] = [0, 1].map(|i| *window.add(of as usize + i));
                let index = window.add(of as usize + 3);
                if let Some(i) = (*index).as_number() {
                    // A typed array that is walked without an iterator.
                    let Some(o) = iterator.as_object() else { return 0 };
                    let n = Scope::typed_number(o, i);
                    if n.is_none() && !Scope::typed_array(o).and_then(|(kind, view)| Scope::view_length(&view, kind.size())).is_some_and(|length| i >= length as f64) {
                        return 0;
                    }
                    window.add(places as usize & 0xFFFF).write(n.map_or(j8framework::Value::Undefined, j8framework::Value::Number));
                    window.add(places as usize >> 16).write(n.is_none().into());
                    index.write((i + 1.0).into());
                    return 1;
                }
                if iterator.as_object().and_then(|o| o.get().on_kind(|kind| matches!(kind, j8framework::ObjectKind::CollectionIterator { .. }))) != Some(true) {
                    return 0;
                }
                let a = &mut *(*ctx).a.cast::<Scope<'_, '_>>();
                let Some(Ok(step)) = a.builtin_step(iterator, next) else { return 0 };
                window.add(places as usize & 0xFFFF).write(step.unwrap_or_default());
                window.add(places as usize >> 16).write(step.is_none().into());
                1
            }
        }
    }

    native! {
        /// See [`Helpers::yields`].
        fn machine_yields[](ctx: *mut MachineCtx, gives: u32, parts: u64) -> u64 {
            // SAFETY: the machine code's, whose registers have so many there. Nothing here runs a script or collects.
            unsafe {
                let parts = core::ptr::with_exposed_provenance::<j8framework::Value<'_>>(usize::try_from(parts).unwrap_or(0));
                if gives == 0 {
                    let Some(co) = (*parts).as_object() else { unreachable!("a generator object") };
                    return Self::resume_mode(co).bits();
                }
                Self::yield_result(&*(*ctx).a.cast::<Scope<'_, '_>>(), *parts, *parts.add(1)).bits()
            }
        }
    }

    native! {
        /// See [`Helpers::waits`].
        fn machine_waits[](ctx: *mut MachineCtx, does: u32, parts: u64) -> u64 {
            // SAFETY: the machine code's, whose registers have so many there. Nothing here runs a script or collects.
            let (a, first, second) = unsafe {
                let parts = core::ptr::with_exposed_provenance::<j8framework::Value<'_>>(usize::try_from(parts).unwrap_or(0));
                (&mut *(*ctx).a.cast::<Scope<'_, '_>>(), *parts, if does == Helpers::STARTS { j8framework::Value::Undefined } else { *parts.add(1) })
            };
            if does == Helpers::STARTS {
                return j8framework::Value::from(a.new_async_promise(first)).bits();
            }
            let Some(promise) = first.as_object() else { unreachable!("an async function's promise") };
            let done = if does == Helpers::WAITS { a.await_quietly(second, promise) } else { a.resolve_quietly(promise, second) };
            if done { first.bits() } else { ValueBits::UNINIT }
        }
    }

    native! {
        /// See [`Helpers::argument`].
        fn machine_argument[](ctx: *mut MachineCtx, from: u64, key: u64) -> u64 {
            // SAFETY: the machine code's, which runs in the frame of the function that has the arguments.
            unsafe {
                let ctx = &mut *ctx;
                let from = i32::try_from(from.cast_signed()).unwrap_or(0);
                let found = crate::Frame::given_at((*ctx.frame).given(&ctx.state().side, from), j8framework::Value::from_bits(key));
                found.map_or(ValueBits::UNINIT, j8framework::Value::bits)
            }
        }
    }

    native! {
        /// See [`Helpers::keyed`].
        fn machine_keyed[const TYPED: bool](ctx: *mut MachineCtx, of: u64, key: u64) -> u64 {
            // SAFETY: the machine code's, which gives values.
            let (exe, a, of, key) = unsafe {
                let ctx = &*ctx;
                (&*ctx.exe.cast::<Executor<'_>>(), &*ctx.a.cast::<Scope<'_, '_>>(), j8framework::Value::from_bits(of), j8framework::Value::from_bits(key))
            };
            let Some(o) = of.as_object() else { return ValueBits::UNINIT };
            let found = if let Some(n) = key.as_number().and_then(|i| Scope::typed_number(o, i)) {
                if !TYPED {
                    return ValueBits::UNINIT;
                }
                exe.views.keep(o, false);
                Some(n.into())
            } else if let Some(v) = o.element(key) {
                Some(v)
            } else if let Some(v) = exe.lookups.private(of, key) {
                Some(v)
            } else {
                match exe.lookups.get_keyed(a, of, key) {
                    Some(Found::Value(v)) => Some(v),
                    Some(Found::Getter(_)) => None,
                    None => match a.find_keyed(o, key) {
                        Some(None) => Some(j8framework::Value::Undefined),
                        Some(Some(j8framework::Slot::Data(v))) => Some(v),
                        Some(Some(j8framework::Slot::Accessor { .. })) | None => None,
                    },
                }
            };
            found.map_or(ValueBits::UNINIT, j8framework::Value::bits)
        }
    }

    native! {
        /// See [`Helpers::set_keyed`].
        fn machine_set_keyed[](ctx: *mut MachineCtx, places: u32, window: u64, key: u64) -> u64 {
            // SAFETY: the machine code's, whose window has these registers. Nothing here runs a script, so that they stay where they are.
            let (exe, a, [value, of, key]) = unsafe {
                let window = core::ptr::with_exposed_provenance::<j8framework::Value<'_>>(usize::try_from(window).unwrap_or(0));
                let ctx = &*ctx;
                (&*ctx.exe.cast::<Executor<'_>>(), &mut *ctx.a.cast::<Scope<'_, '_>>(), [places as usize & 0xFFFF, places as usize >> 16, key as usize].map(|r| *window.add(r)))
            };
            let Some(o) = of.as_object() else { return 0 };
            if o.put_next_element(a.mc, &a.context, key, value) || o.put_element(a.mc, key, value) || exe.lookups.set_private(a.mc, of, key, value) {
                return 1;
            }
            if a.typed_set_number(of, key, value) {
                exe.views.keep(o, false);
                return 1;
            }
            if exe.lookups.set_keyed(a, of, key, value) {
                return 1;
            }
            let before = exe.lookups.before_keyed(a, of, key);
            let done = a.put_quietly(o, key, value);
            if let (true, Some(before)) = (done, before) {
                exe.lookups.keep_keyed(a, of, key, before);
            }
            done.into()
        }
    }

    native! {
        /// See [`Helpers::room`].
        fn machine_room[](ctx: *mut MachineCtx, cell: u32, object: u64, _none: u64) -> u64 {
            // SAFETY: the machine code's, which gives an object as a value.
            let (a, of) = unsafe { (&*(*ctx).a.cast::<Scope<'_, '_>>(), j8framework::Value::from_bits(object)) };
            of.as_object().and_then(|o| o.get().make_room(a.mc, cell as usize)).map_or(0, |store| store.expose_provenance() as u64)
        }
    }

    native! {
        /// See [`Helpers::length`].
        fn machine_length[](ctx: *mut MachineCtx, pc: u32, of: u64) -> u64 {
            // SAFETY: the machine code's, which gives a value.
            let (exe, of) = unsafe { (&*(*ctx).exe.cast::<Executor<'_>>(), j8framework::Value::from_bits(of)) };
            // Whatever these have for a length, no typed array is among them.
            let Some(o) = of.as_object().filter(|o| !o.is_plain()) else { return 0 };
            let plain = ic::Ic::has_plain_length(o);
            // SAFETY: the machine code's.
            if !plain && !unsafe { (*ctx).running() }.1.property_ic(pc as usize).reads_length(o) {
                return 0;
            }
            exe.views.keep(o, plain).map_or(0, |view| view.expose_provenance() as u64)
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
                        v = f.constructed(&st.side, &st.regs);
                        loaded.note_instance(v.as_object().filter(|_| !loaded.derived)?);
                    }
                    Some(o) if loaded.derived => loaded.note_instance(o),
                    Some(_) => {}
                }
            }
            let to = if ctx.frame.cast_const() == ctx.bottom { 0 } else { (*ctx.frame.sub(1)).base };
            st.regs[to + f.ret] = v;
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
            here.settle();
            let f = *here.frame;
            // What a native function called.
            if here.frame.cast_const() == here.bottom && !f.construct {
                let st = here.state();
                let v = st.regs[f.base + from as usize];
                let flow = st.returned(v);
                here.left = Some(Ok(core::mem::transmute::<Flow<'_>, Flow<'static>>(flow)));
                return MachineCtx::LEAVE as usize;
            }
            // The caller does not wait in machine code, but may have some.
            let st = here.state();
            if !f.construct && st.return_short(st.regs[f.base + from as usize]) {
                if !here.turn(&*here.exe.cast::<Executor<'_>>(), &*here.a.cast::<Scope<'_, '_>>(), st, &mut *here.budget.cast::<Budget<'_>>()) {
                    here.left = Some(Ok(Flow::Turn));
                }
                return MachineCtx::LEAVE as usize;
            }
        }
        // SAFETY: the caller's.
        unsafe { Self::for_machine(ctx, pc, true, |exe, a, st, loaded, prepared, w, budget| exe.step_op::<{ Op::Return.code() }, false>(a, st, loaded, prepared, w, budget)) as usize }
    }

    native! {
        /// See [`Helpers::leave`].
        fn machine_return[](ctx: *mut MachineCtx, pc: u32, _: u32) -> usize {
            // SAFETY: the machine code's.
            unsafe {
                let from = (*ctx).running().0.bytecode().insns[pc as usize].a().into();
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
                let (outer, prepared) = ctx.running();
                let sites = prepared.heat.sites.get();
                let site = &*sites.add(number as usize);
                let op = |code: &Code| code.insns[site.pc as usize].op();
                let op = if site.up == 0 { op(outer.bytecode()) } else { (*sites.add((number - site.up) as usize)).merged.get().and_then(|code| op(code)) };
                let exe = &*ctx.exe.cast::<Executor<'_>>();
                let (_, [callee, _]) = Self::callee(ctx, win as usize);
                // One of another realm is not merged: it does not run in this one.
                let closure = callee.as_object().filter(|o| o.get().owner() == ctx.owner).and_then(|o| o.closure());
                let loaded = closure.map(|c| exe.code(&c));
                let merged = loaded.and_then(|l| Some((l, l.prepared.get().filter(|p| Self::merges(l, p, op == Some(Op::Construct)))?))).filter(|(l, _)| site.is_for(l.body().code.get().expect("it is prepared"), l.nature()));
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
                let win = (*ctx.frame).base + win as usize;
                let limit = st.regs.capacity();
                let count = (argc & !(Helpers::GIVEN | Helpers::APPLIES)) as usize;
                let placed = if argc == Helpers::FORWARDS {
                    Self::forward(&*ctx.frame, st, win, limit)
                } else if argc & Helpers::AMID != 0 {
                    Self::spread_amid(a, &mut st.regs, win + 2, Amid::of(argc as u16), limit)
                } else if argc & Helpers::GIVEN == 0 {
                    Self::spread_in_place(a, &mut st.regs, win + 2, count, limit)
                } else {
                    Self::pass_on(a, &*ctx.frame, st, win, count, argc & Helpers::APPLIES != 0, limit)
                };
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
                    let construct = st.f().loaded.get().bytecode().insns[site.pc as usize].op() == Some(Op::Construct);
                    let f = st.f_mut();
                    (f.insn, f.pc) = (site.pc as usize, site.pc as usize + 1);
                    let base = f.base + win as usize;
                    let closure = (*st.regs.as_ptr().add(base)).as_object().and_then(|o| o.closure()).expect("the site's function");
                    let loaded = exe.code(&closure);
                    callee = loaded.prepared();
                    let top = base + usize::from(callee.registers).max(2 + usize::from(callee.params));
                    st.regs.set_len(top.max(st.regs.len()));
                    st.frames.push(Frame { func: closure.func, loaded: loaded.into(), pc: 0, insn: 0, base, registers: top - base, ret: ret as usize, side: Frame::NO_HEADER, argc: argc as usize, note: Frame::noted(construct), construct });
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
                        callee.heat.missed.borrow_mut().note(pc);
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

    /// Whether the instruction at `pc` met a proxy, and none of these.
    pub fn meets_proxies(&self, pc: usize) -> bool {
        self.cache(pc).and_then(|i| self.kinds.get(i as usize)) == Some(&crate::PROXY_KIND)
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
    pub const NOW: usize = ic::GlobalIc::NOW;
    pub const REALM: usize = ic::GlobalIc::REALM;
    pub const PLACE: usize = ic::GlobalIc::PLACE;
    pub const WRITABLE: usize = ic::GlobalIc::WRITABLE;
}

/// Which of the caches' fields machine code reads.
pub struct CacheLayout;

impl CacheLayout {
    pub const fn given(above: u8, slot: u16, gives: Gives) -> u64 {
        ic::Ic::given(above, slot, gives)
    }

    /// The most prototypes that a cache knows.
    pub const DEPTH: usize = ic::DEPTH;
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
    pub const fn place_of_new(slot: u32, depth: u8, over: bool) -> u64 {
        ic::Ic::place_of_new(slot, depth, over)
    }

    /// The same if an accessor was found: then the cache has no shape there.
    pub const fn place_of_accessor(slot: u32, above: u8) -> u64 {
        ic::Ic::place(slot, above, false) ^ ic::Ic::place(0, 0, false)
    }
}
