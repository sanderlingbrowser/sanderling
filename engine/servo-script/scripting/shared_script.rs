/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: scripts that run in many documents, compiled once for the whole process.
//!
//! An ad blocker adds a megabyte of scripts to every page and frame. SpiderMonkey keeps a compiled
//! script apart from any page, as a "stencil" that all threads can read. A page only makes its own
//! functions from it, and shares the source text with the other pages.

use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};
use std::thread::{self, JoinHandle};

use js::context::JSContext;
use js::glue::CompileGlobalScriptToStencil_C;
use js::jsapi::{InstantiateOptions, JSScript};
use js::offthread::FrontendContext;
use js::rust::wrappers2::{Compile1, InstantiateGlobalStencil};
use js::rust::{
    CompileOptionsWrapper, OwningCompileOptionsWrapper, Stencil, transform_str_to_source_text,
};
use rustc_hash::FxHashMap;

use crate::scripting::script_execution::{ScriptOptions, fill_compile_options};

/// The stack of the thread that compiles, as for other scripts that compile on a thread.
const STACK_SIZE: usize = 2048 * 1024 - 2 * 4096;

/// Below this many bytes, a script compiles in less time than it takes to hand it over.
const WORTH_A_THREAD: usize = 4096;

const MAX_THREADS: usize = 4;

/// By the address of the source text, which the weak reference keeps from being used again.
type Scripts = FxHashMap<usize, (Weak<String>, Arc<SharedScript>)>;

static SCRIPTS: LazyLock<Mutex<Scripts>> = LazyLock::new(Mutex::default);

/// The threads that may still be compiling.
static THREADS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// Has to be called before the JavaScript engine shuts down, which frees memory that the compiled
/// scripts use.
pub(crate) fn forget_all() {
    for thread in std::mem::take(&mut *THREADS.lock().unwrap()) {
        _ = thread.join();
    }
    SCRIPTS.lock().unwrap().clear();
}

#[derive(Default)]
pub(crate) struct SharedScript {
    /// `None` inside if the script does not compile.
    stencil: OnceLock<Option<SharedStencil>>,
    /// Whether it was given to a thread.
    started: AtomicBool,
}

struct SharedStencil(Stencil);

// SAFETY: A stencil does not change once it is made, and its reference count is atomic.
#[expect(unsafe_code)]
unsafe impl Sync for SharedStencil {}

impl SharedScript {
    fn of(source: &Arc<String>) -> Arc<Self> {
        let mut scripts = SCRIPTS.lock().unwrap();
        let address = Arc::as_ptr(source) as usize;
        if let Some((_, script)) = scripts.get(&address) {
            return script.clone();
        }
        scripts.retain(|_, (source, _)| source.strong_count() > 0);
        let script = Arc::<Self>::default();
        scripts.insert(address, (Arc::downgrade(source), script.clone()));
        script
    }

    /// Starts to compile, on other threads, those scripts that are worth it and not compiled yet.
    #[expect(unsafe_code)]
    pub(crate) fn compile_ahead(
        cx: &mut JSContext,
        scripts: impl Iterator<Item = (Arc<String>, String)>,
    ) {
        let mut work = Vec::new();
        for (source, filename) in scripts {
            if source.len() < WORTH_A_THREAD {
                continue;
            }
            let script = Self::of(&source);
            if script.started.swap(true, Ordering::Relaxed) {
                continue;
            }
            let context = FrontendContext::new(None);
            let options = shared_options(cx, &filename);
            let options = OwningCompileOptionsWrapper::new_for_fc(&context, options.ptr);
            work.push((script, source, context, options));
        }
        // The longest first, as they are taken from the end.
        work.sort_by_key(|(_, source, ..)| source.len());
        let threads = thread::available_parallelism().map_or(1, |cores| cores.get());
        let threads = threads.min(MAX_THREADS).min(work.len());
        let work = Arc::new(Mutex::new(work));
        let compile = move |work: Arc<Mutex<Vec<_>>>| {
            loop {
                let next = work.lock().unwrap().pop();
                let Some((script, source, context, options)) = next else {
                    break;
                };
                let (script, source): (Arc<SharedScript>, Arc<String>) = (script, source);
                let (context, options): (FrontendContext, OwningCompileOptionsWrapper) =
                    (context, options);
                script
                    .stencil
                    .get_or_init(|| compile_to_stencil(&context, &options, &source, STACK_SIZE));
            }
        };
        let mut running = THREADS.lock().unwrap();
        running.retain(|thread| !thread.is_finished());
        for _ in 0..threads {
            let work = work.clone();
            // Without a thread, each script is compiled when it is first run.
            running.extend(
                thread::Builder::new()
                    .name("SharedScripts".into())
                    .stack_size(STACK_SIZE)
                    .spawn(move || compile(work)),
            );
        }
    }

    /// The function's script for the current realm. Null, with an exception, if it can't be made.
    #[expect(unsafe_code)]
    pub(crate) fn instantiate(
        cx: &mut JSContext,
        source: &Arc<String>,
        filename: &str,
    ) -> *mut JSScript {
        let options = shared_options(cx, filename);
        let script = Self::of(source);
        let shared = script.stencil.get_or_init(|| {
            let context = FrontendContext::new(None);
            let options = OwningCompileOptionsWrapper::new_for_fc(&context, options.ptr);
            compile_to_stencil(&context, &options, source, STACK_SIZE / 4)
        });
        let Some(stencil) = shared else {
            // Compiles it again, for the exception.
            let mut text = transform_str_to_source_text(source);
            // SAFETY: The options and the text outlive the call.
            return unsafe { Compile1(cx, options.ptr, &mut text) };
        };
        // SAFETY: The options are valid, and there may be no storage.
        unsafe {
            let base = &(*options.ptr)._base;
            let options = InstantiateOptions {
                skipFilenameValidation: base.skipFilenameValidation_,
                hideScriptFromDebugger: base.hideScriptFromDebugger_,
                deferDebugMetadata: base.deferDebugMetadata_,
                eagerDelazificationStrategy_: base.eagerDelazificationStrategy_,
                eagerBaselineStrategy_: base.eagerBaselineStrategy_,
            };
            InstantiateGlobalStencil(cx, &options, *stencil.0, std::ptr::null_mut())
        }
    }
}

/// `None` if the script does not compile.
///
/// SpiderMonkey's own `CompileGlobalScriptToStencil` returns a C++ object by value, in another way
/// on Windows than Rust expects, which crashes. The function used here writes it to a pointer.
#[expect(unsafe_code)]
fn compile_to_stencil(
    context: &FrontendContext,
    options: &OwningCompileOptionsWrapper,
    source: &str,
    stack: usize,
) -> Option<SharedStencil> {
    context.set_stack_quota(stack);
    let mut text = transform_str_to_source_text(source);
    let mut stencil = MaybeUninit::uninit();
    // SAFETY: The function always writes the stencil, null if it fails.
    let stencil = unsafe {
        CompileGlobalScriptToStencil_C(
            **context,
            options.read_only(),
            &mut text,
            stencil.as_mut_ptr(),
        );
        Stencil::from_raw(stencil.assume_init())
    };
    (!stencil.is_null()).then_some(SharedStencil(stencil))
}

fn shared_options(cx: &mut JSContext, filename: &str) -> CompileOptionsWrapper {
    fill_compile_options(cx, filename, ScriptOptions::empty(), None, 1)
}
