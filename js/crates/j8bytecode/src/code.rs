//! Compiled functions: a function's code, and the unit of functions one source compiles to (Discussion #153,
//! topic 9).

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::{Constant, DebugTable, FunctionKind, HandlerEntry, Insn, ScopeInfo, SourcePosition, Table, Text};

/// How a register's word is read at a safepoint (3b).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A boxed JS value; scanned.
    Value,
    /// A WebAssembly GC reference; scanned.
    Ref,
    /// An unboxed scalar; not scanned.
    Raw,
}

/// The registers that are not `Kind::Value` at one safepoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindMap {
    /// The safepoint's instruction index.
    pub pc: u32,
    pub kinds: Box<[(u16, Kind)]>,
}

/// The code of one function.
///
/// `handlers` and `positions` count instructions, not bytes. Feedback entries and safepoints are not stored: an
/// instruction has a feedback entry when its opcode declares a kind, and is a safepoint when its opcode says so.
#[derive(Clone, Debug, Default)]
pub struct Code {
    pub insns: Table<Insn>,
    pub constants: Table<Constant>,
    pub handlers: Table<HandlerEntry>,
    pub positions: Table<SourcePosition>,
    pub debug: Option<Box<DebugTable>>,
    /// Declared parameters, not counting the callee (`r0`) and the receiver (`r1`).
    pub params: u16,
    /// The window size: callee, receiver, parameters, locals and temporaries.
    pub registers: u16,
    /// Safepoints where some register is not a boxed value, sorted by `pc`; a safepoint not listed has only values.
    pub kinds: Table<KindMap>,
    /// Sanderling: lazily cached bytecode digest (`(tag, sha256)`) for `j8cranelift::kept`.
    #[doc(hidden)]
    pub digest: std::sync::OnceLock<(u8, [u8; 32])>,
}

impl Code {
    /// Sanderling: returns the cached 32-byte digest for `tag` (e.g. `Nature` bits), computing and
    /// caching it once on first call. If the same `Code` is ever queried with a different `tag`,
    /// recomputes cleanly without returning a mismatched digest.
    #[inline]
    pub fn cached_digest(&self, tag: u8, compute: impl FnOnce() -> [u8; 32]) -> [u8; 32] {
        if let Some(&(cached_tag, digest)) = self.digest.get() {
            if cached_tag == tag {
                return digest;
            }
            return compute();
        }
        let digest = compute();
        let _ = self.digest.set((tag, digest));
        digest
    }

    /// The register, if any [`Op::SetNamed`] or [`Op::SetKeyed`] is there, that no instruction reads or writes: the last. What a setter returns can go there.
    pub fn unread(&self) -> u16 {
        self.registers.saturating_sub(1)
    }

    /// The kind of register `r` at the safepoint `pc`.
    pub fn kind(&self, pc: u32, r: u16) -> Kind {
        match self.kinds.binary_search_by_key(&pc, |m| m.pc) {
            Ok(i) => self.kinds[i].kinds.iter().find(|(x, _)| *x == r).map_or(Kind::Value, |&(_, k)| k),
            Err(_) => Kind::Value,
        }
    }

    /// The source position of the instruction `pc`.
    pub fn position_at(&self, pc: u32) -> Option<SourcePosition> {
        let i = self.positions.partition_point(|p| p.offset <= pc);
        i.checked_sub(1).map(|i| self.positions[i])
    }

    /// The statement positions, for breakpoints and stepping.
    pub fn statements(&self) -> &[SourcePosition] {
        self.debug.as_ref().map_or(&[], |d| &d.statements)
    }

    /// The named locals live at the instruction `pc`.
    pub fn locals_at(&self, pc: u32) -> impl Iterator<Item = &crate::LocalVariable> {
        self.debug.iter().flat_map(|d| &d.locals).filter(move |l| (l.start..l.end).contains(&pc))
    }

    /// The innermost exception handler covering the instruction `pc`.
    pub fn handler_at(&self, pc: u32) -> Option<&HandlerEntry> {
        self.handlers.iter().filter(|h| h.start <= pc && pc < h.end).min_by_key(|h| h.end - h.start)
    }
}

impl Code {
    /// Puts it with what lasts, for code that stays when the rest of its script goes.
    pub fn settle(&mut self) {
        self.insns.settle();
        self.constants.settle();
        self.constants.iter_mut().for_each(Constant::settle);
        self.handlers.settle();
        self.positions.settle();
    }
}

/// A compiled JS function.
#[derive(Clone, Debug)]
pub struct Function {
    pub name: Text,
    pub kind: FunctionKind,
    pub strict: bool,
    pub length: u16,
    /// Apart, as few functions have one.
    pub scope: Option<Box<ScopeInfo>>,
    pub source: Option<core::ops::Range<u32>>,
    /// Empty when it [`waits`](Self::waits). Shared by all that load the unit or a clone of it.
    pub code: Arc<Code>,
    /// How to compile the function on its first call, when that was left for later, and to compile it again.
    pub deferred: Option<Arc<dyn Deferred>>,
}

impl Function {
    /// Puts it apart from the code of scripts, most of which goes when their page is quiet. Its own only if that cannot be compiled again.
    pub fn settle(&mut self) {
        self.name.settle();
        if let Some(scope) = &mut self.scope {
            scope.settle();
        }
        if self.deferred.is_none() && let Some(code) = Arc::get_mut(&mut self.code) {
            code.settle();
        }
    }

    /// Whether its code was left for its first call.
    pub fn waits(&self) -> bool {
        self.deferred.is_some() && self.code.insns.is_empty()
    }
}

/// A function whose code can be written when it is called.
pub trait Deferred: core::fmt::Debug + Send + Sync {
    /// A unit whose function 0 is this one, followed by the functions inside it.
    fn compile(&self) -> Unit;

    /// Lets go of what only helps to compile more functions of the same script soon: most of those a script needs are called while it first runs.
    fn release(&self) {}

    /// Lets go of what it compiled to, too: the function can be compiled again, but may well not be asked for any more.
    fn forget(&self) {}
}

/// The functions of one script, module or eval; `Unit::MAIN` is the top level.
#[derive(Clone, Debug, Default)]
pub struct Unit {
    pub functions: Vec<Function>,
}

impl Unit {
    /// Lets go of all code that can be compiled again: these functions wait for a call now.
    pub fn forget(&mut self) {
        let none = Arc::default();
        for f in self.functions.iter_mut().filter(|f| f.deferred.is_some() && !f.waits()) {
            f.code = Arc::clone(&none);
        }
    }
}

impl Unit {
    pub const MAIN: u32 = 0;
}
