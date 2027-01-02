//! Isolates, contexts and what the embedder and the executor give them.

mod context;
mod engine;
mod error;
mod isolate;
mod json_record;
mod parallel;
mod platform;
mod profiler;
mod scope;
mod script_text;
mod stack;
mod terminate;

pub use context::{Context, FastBuiltin, FastCall, FastOut, FastTable, Intrinsics, LastMatch, RegExpCompiled, RegExpLiteral, RegExpLiteralEntry, RegExpPristine, WellKnown, BuiltinNext, EntryFn, StepFn};
pub use engine::{ScriptKind, Source};
pub use error::Error;
pub(crate) use isolate::HeapLimit;
pub use isolate::{CreateParams, HeapLimitCallback, HeapRoomCallback, Isolate, Parked};
pub use json_record::JsonRecordProbe;
#[cfg(all(target_os = "linux", feature = "crossheap"))]
pub use isolate::{ErasedBrand, Shares};
pub use parallel::Par;
pub use platform::Pool;
pub use platform::{AsyncJob, CodeSource, ModuleFingerprint, ModuleLoad, ModuleLookup, Platform, Settle, Task, TimerRequest, Timers};
pub use profiler::{Counter, FuncId, Profiler};
pub use scope::{Callback, CallbackRun, CodeKind, Invoke, Resume, Scope, Step, Visiting};
pub use script_text::{Reading, ScriptText};
pub use stack::{CallSite, Captured};
pub use terminate::{Answer, IsolateHandle, Termination, Wake};
