//! Calls of one function again and again from a native one, as `map` and `sort` make them.
//!
//! What such a call takes is made once: an execution with room for registers and frames, and a context for machine code. Each call then opens
//! the function's frame in it and enters its machine code. Anything out of the common goes the way of all calls, [`j8framework::Invoke::call`].

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::ptr::NonNull;

use j8framework::{Callback, Error, Forward, FuncId, Scope, Value};

use super::{Enter, Launcher, Machine, MachineCtx};
use crate::{Budget, ExecutionData, Executor, Flow, Frame, Loaded, LoadedRef, Running, STACK_LIMIT, State};

/// The function to call, as long as the heap's generation is the one it was looked at in.
#[derive(Clone, Copy)]
struct Target {
    generation: u64,
    loaded: LoadedRef,
    prepared: *const ExecutionData,
    launcher: &'static Launcher,
    enter: Enter,
    func: FuncId,
    registers: usize,
    params: usize,
    wraps_this: bool,
    keeps_args: bool,
}

/// What a [`Callback`] refers to by its `env`. Between two calls there are no values in it.
pub(crate) struct Ready {
    exe: *const (),
    target: Option<Target>,
    ctx: Option<MachineCtx>,
    budget: Option<Budget<'static>>,
    st: State<'static>,
}

/// Those that no callback uses.
#[expect(clippy::vec_box, reason = "what is taken out is the box")]
#[derive(Default)]
pub(crate) struct Spare(RefCell<Vec<Box<Ready>>>);

// SAFETY: they are used by the executor's thread only, and hold nothing of the heap's or of the executor's once they are here: both are looked up
// again before the next use.
unsafe impl Send for Spare {}

impl Spare {
    /// How many there are at most, and how many registers one may have to be kept.
    const MOST: usize = 8;
    const REGISTERS: usize = (1 << 10) + 2 * MachineCtx::MERGED;
}

impl Ready {
    /// What the function's callees find at the least without asking for more memory.
    const ROOM: usize = 256 + MachineCtx::MERGED;

    fn release(env: *mut ()) {
        // SAFETY: it is of `Executor::prepare_callback`, whose callback goes now, and the executor runs the function that had it.
        unsafe {
            let mut ready = Box::from_raw(env.cast::<Self>());
            let exe = &*ready.exe.cast::<Executor<'_>>();
            ready.target = None;
            let mut spare = exe.spare_callbacks.0.borrow_mut();
            if spare.len() < Spare::MOST && ready.st.regs.capacity() <= Spare::REGISTERS {
                spare.push(ready);
            }
        }
    }

    fn budget(a: &Scope<'_, '_>) -> Budget<'static> {
        // SAFETY: the flags live as long as the isolate, and no budget is used after the call that it is for.
        Budget::new(unsafe { &*core::ptr::from_ref(a.stop) }, None)
    }

    /// Looks at the function that `callee` is: false if it has no machine code to call directly.
    fn look(&mut self, exe: &Executor<'_>, a: &mut Scope<'_, '_>, callee: Value<'_>) -> bool {
        self.target = None;
        let Some(closure) = callee.as_object().and_then(|o| o.closure()) else { return false };
        let loaded = exe.code(&closure);
        let (Some(prepared), Some(enter), Some(launcher)) = (loaded.prepared.get(), loaded.prepared.get().and_then(|p| p.heat.enter.get()), exe.launcher.get()) else { return false };
        prepared.heat.used.set(true);
        if exe.tier.is_some() || exe.debug.is_some() {
            return false;
        }
        let registers = usize::from(prepared.heat.registers.get());
        if registers == 0 {
            return false;
        }
        self.st.regs.reserve(registers + Self::ROOM);
        self.target = Some(Target {
            generation: a.mc.generation(),
            loaded: LoadedRef::from(loaded),
            prepared: &raw const **prepared,
            launcher,
            enter,
            func: closure.func,
            registers,
            params: usize::from(prepared.params),
            wraps_this: loaded.wraps_this.get(),
            keeps_args: prepared.keeps_args,
        });
        let budget = self.budget.insert(Self::budget(a));
        // SAFETY: as in `enter`: the execution is of this scope while it is used.
        let st = unsafe { &mut *(&raw mut self.st).cast::<State<'_>>() };
        self.ctx = Some(MachineCtx::new(exe, launcher, a, st, prepared, budget));
        true
    }

    /// Calls the function, unless that takes more than the common case.
    ///
    /// # Safety
    /// The callback is one of [`Executor::prepare_callback`].
    unsafe fn enter<'scope, 'x>(a: &mut Scope<'scope, 'x>, cb: &Callback<'scope>, args: &[Value<'scope>]) -> Option<Value<'scope>> {
        // SAFETY: the caller's. A callback is called by the native function that made it only, never while it runs.
        let ready = unsafe { &mut *cb.env.cast::<Self>() };
        // SAFETY: the executor runs the native function.
        let exe = unsafe { &*ready.exe.cast::<Executor<'_>>() };
        // What a safe call has to do, and whatever the flags ask for, is for the long way.
        if a.stop.is_set() || a.gc_safe.get() || a.profiler.is_enabled() {
            return None;
        }
        let generation = a.mc.generation();
        if ready.target.is_none_or(|t| t.generation != generation) && !ready.look(exe, a, cb.callee) {
            return None;
        }
        let target = ready.target?;
        let level = exe.depth.get() + 1;
        let (here, left) = a.stack_left();
        let outer = exe.active.0.get()?;
        if level >= STACK_LIMIT || left == 0 {
            return None;
        }
        let this = if !target.wraps_this || cb.this.as_object().is_some() {
            cb.this
        } else if cb.this.is_nullish() {
            Value::Object(a.context.global_this())
        } else {
            return None;
        };
        // SAFETY: there is nothing in it, and there will be nothing when this returns.
        let st = unsafe { &mut *(&raw mut ready.st).cast::<State<'scope>>() };
        let argc = args.len().min(target.params);
        // SAFETY: `look` made room for all registers, of which there are two and the parameters at least. The function writes those that are not
        // written here before anything looks at them.
        unsafe {
            let window = st.regs.as_mut_ptr();
            window.write(cb.callee);
            window.add(1).write(this);
            // A few words are written faster one by one than by a call that copies them.
            if let &[x] = args {
                if argc == 1 {
                    window.add(2).write(x);
                }
            } else if let (2, &[x, y, ..]) = (argc, args) {
                window.add(2).write(x);
                window.add(3).write(y);
            } else {
                core::ptr::copy_nonoverlapping(args.as_ptr(), window.add(2), argc);
            }
            st.regs.set_len(target.registers);
        }
        let mut side = Frame::NO_HEADER;
        if target.keeps_args {
            side = 0;
            st.side.extend_from_slice(&[Value::Undefined, Value::Uninit]);
            st.side.extend_from_slice(args);
        }
        // The result goes to a register as well if the frame is not closed by the machine code.
        st.frames.push(Frame { func: target.func, loaded: target.loaded, pc: Frame::ENTERED[0], insn: Frame::ENTERED[1], base: 0, registers: target.registers, ret: 0, side, argc: args.len(), note: if target.keeps_args { Frame::SLOW } else { Frame::PLAIN }, construct: false });
        st.outer = level;
        ready.budget = Some(Self::budget(a));
        let around = exe.owed.take();
        let open = exe.meter.as_ref().map(|m| m.open().get());
        if let (Some(m), Some(open)) = (&exe.meter, open) {
            m.open().set(open.saturating_add(around));
        }
        let ctx = ready.ctx.as_mut()?;
        ctx.of_call(exe, a, generation, st);
        let returned = {
            let _depth = exe.at_depth(level);
            let _raw = exe.raw_frame(a.stop);
            let running = Running { state: NonNull::from(&*st).cast(), owner: a.mc.owner(), outer: Some(outer) };
            exe.active.0.set(Some(NonNull::from(&running)));
            // SAFETY: it is the function's machine code, whose data that is, and its frame is the last one.
            let returned = unsafe { ctx.launch_called(target.launcher, target.prepared, (target.enter, Machine::called(argc, target.params)), here, left) };
            // SAFETY: the caller's.
            let returned = returned.or_else(|| unsafe { Self::go_on(exe, a, cb, target.launcher) });
            exe.active.0.set(Some(outer));
            returned
        };
        if let (Some(m), Some(open)) = (&exe.meter, open) {
            m.open().set(open);
        }
        exe.owe(ready.budget.as_ref()?.unpaid().saturating_add(around));
        ready.st.regs.clear();
        ready.st.side.clear();
        ready.st.frames.clear();
        returned
    }

    /// What a [`j8framework::CallbackRun`] returns for `r`.
    #[inline]
    fn given<'scope>(cb: &Callback<'scope>, r: Result<Value<'scope>, Error>) -> Option<Value<'scope>> {
        r.map_err(|e| cb.failed.set(Some(e))).ok()
    }

    /// Goes on where the machine code left off.
    ///
    /// # Safety
    /// As for [`Self::enter`], which calls this.
    #[cold]
    #[inline(never)]
    unsafe fn go_on<'scope>(exe: &Executor<'_>, a: &mut Scope<'scope, '_>, cb: &Callback<'scope>, launcher: &Launcher) -> Option<Value<'scope>> {
        let ready = cb.env.cast::<Self>();
        // SAFETY: as in `enter`.
        let (st, ctx, budget) = unsafe { (&mut *(&raw mut (*ready).st).cast::<State<'scope>>(), (*ready).ctx.as_mut().expect("it ran"), (*ready).budget.as_mut().expect("it ran")) };
        // SAFETY: what is next is of the last frame.
        let last = unsafe { ctx.launch_rest(exe, a, launcher) };
        let r = exe.run_out(a, st, budget, last);
        st.message = Value::default();
        Self::given(cb, r.map(|v| v.expect("only the outermost execution pauses")))
    }

    /// Calls a native function, which takes nothing but the call.
    ///
    /// # Safety
    /// As for [`Self::enter`].
    unsafe fn enter_native<'scope, 'x>(a: &mut Scope<'scope, 'x>, cb: &Callback<'scope>, args: &[Value<'scope>]) -> Option<Value<'scope>> {
        // SAFETY: the executor runs the native function that has the callback.
        let exe = unsafe { &*cb.env.cast::<Executor<'_>>() };
        let native = cb.callee.as_object()?.native()?;
        let level = exe.depth.get() + 1;
        if a.gc_safe.get() || level >= STACK_LIMIT || a.stack_left().1 == 0 {
            return None;
        }
        let _raw = exe.raw_frame(a.stop);
        Self::given(cb, exe.native_at(a, level, Value::Undefined, |a| (native.f)(a, cb.this, args)))
    }
}

impl MachineCtx {
    /// Sets what may be another at each call.
    #[inline]
    fn of_call<'scope>(&mut self, exe: &Executor<'_>, a: &mut Scope<'scope, '_>, generation: u64, st: &mut State<'scope>) {
        self.types = a.context.type_names.as_ptr().cast();
        self.text = (&raw const a.context.string_proto).cast();
        self.scope = (&raw const a.context.script_scope).cast();
        self.callees = exe.callees.of(generation);
        self.a = core::ptr::from_mut(a).cast();
        self.st = core::ptr::from_mut(st).cast();
    }

    /// Calls the function of the only frame of an execution, at `here` on the native stack, of which so much is `left`. None if it did not return
    /// by itself: then the rest is for [`Self::launch_rest`].
    ///
    /// # Safety
    /// That `enter` is the function's, with its data `prepared`. The scope that [`Self::of_call`] was given is the one of the result.
    #[inline]
    unsafe fn launch_called<'scope>(&mut self, launcher: &Launcher, prepared: *const ExecutionData, (enter, number): (Enter, u32), here: usize, left: usize) -> Option<Value<'scope>> {
        // SAFETY: the caller's. All that the context refers to lives until this returns and is used by nothing else meanwhile.
        unsafe {
            let st = &mut *self.st.cast::<State<'scope>>();
            let room = Self::room(st);
            let bottom = st.frames.as_mut_ptr();
            let limit = Self::limit(st);
            let regs = st.regs.as_mut_ptr();
            self.bottom = bottom;
            self.frames = bottom.add(room);
            self.frame = bottom;
            // The function returns as if other machine code had called it, so that no frame is left then.
            self.floor = core::ptr::null_mut();
            self.stack = here - (left / Self::SHARE).min(Self::STACK_ROOM);
            self.regs = regs.cast_const().cast();
            self.limit = regs.cast_const().add(limit).cast();
            self.top = regs.add(st.regs.len()).cast();
            (launcher.launch)(self, regs.cast(), number, prepared, enter);
            (self.frame.cast_const() == bottom.cast_const().wrapping_sub(1)).then(|| Value::from_bits(self.came))
        }
    }

    /// Runs what the machine code went to when it was left, as [`Executor::run_machine`] does, and gives what the last instruction came to.
    ///
    /// # Safety
    /// As for [`Self::launch`].
    unsafe fn launch_rest<'scope>(&mut self, exe: &Executor<'_>, a: &Scope<'scope, '_>, launcher: &Launcher) -> Result<Flow<'scope>, Error> {
        // SAFETY: the caller's.
        unsafe {
            while let Some(next) = self.next.take() {
                self.launch(exe, a, launcher, next);
            }
            let st = &mut *self.st.cast::<State<'scope>>();
            let top = st.frames.last().map_or(0, Frame::top);
            st.regs.resize(top, Value::Undefined);
            let left = match self.left.take().unwrap_or(Ok(Flow::Next)) {
                Ok(Flow::Next) => Ok(Flow::Turn),
                left => left,
            };
            left.map(|flow| core::mem::transmute::<Flow<'static>, Flow<'scope>>(flow))
        }
    }
}

impl Executor<'_> {
    /// What calls `callee` with `this`, once for each time that a native function wants to.
    pub(crate) fn prepare_callback<'scope>(&self, a: &mut Scope<'scope, '_>, mut callee: Value<'scope>, mut this: Value<'scope>) -> Callback<'scope> {
        // A bound function that has no arguments of its own only stands for another with another receiver.
        while let Some(bound) = callee.as_object().and_then(|o| o.bound_to()) {
            (callee, this) = bound;
        }
        let mut cb = Callback::from((callee, this));
        // One of another realm takes the long way there.
        let Some(o) = callee.as_object().filter(|&o| !a.is_elsewhere(o)) else { return cb };
        if o.native().is_some_and(|n| n.forward == Forward::No) {
            cb.run = Some(Ready::enter_native);
            cb.arity = usize::MAX;
            cb.env = core::ptr::from_ref(self).cast_mut().cast();
        } else if let Some(closure) = o.closure() {
            let loaded: &Loaded = self.code(&closure);
            if loaded.class_constructor || self.launcher.get().is_none() || self.tier.is_some() || self.debug.is_some() {
                return cb;
            }
            if loaded.body.get().is_none() {
                self.compile_deferred(a.mc, loaded);
            }
            self.bytecode_of(loaded);
            let prepared = loaded.prepared();
            let spare = self.spare_callbacks.0.borrow_mut().pop();
            let mut ready = spare.unwrap_or_else(|| {
                let st = State { frames: Vec::with_capacity(crate::FRAMES_RESERVED), ..State::default() };
                Box::new(Ready { exe: core::ptr::null(), target: None, ctx: None, budget: None, st })
            });
            ready.exe = core::ptr::from_ref(self).cast();
            cb.run = Some(Ready::enter);
            cb.arity = if prepared.keeps_args { usize::MAX } else { usize::from(prepared.params) };
            cb.env = Box::into_raw(ready).cast();
            cb.release = Some(|env| Ready::release(env));
        }
        cb
    }
}
