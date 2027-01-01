/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: compiles JavaScript modules and large scripts on other threads.
//!
//! Sites and extensions can have hundreds of modules, most of which arrive at about the same time.
//! Compiling them is most of the work before the first of them can run. Other scripts can be
//! megabytes long, and the page can be drawn and used while one of those compiles.

use std::collections::VecDeque;
use std::ffi::CStr;
use std::mem::MaybeUninit;
use std::sync::{Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use js::context::JSContext;
use js::glue::CompileGlobalScriptToStencil_C;
use js::jsapi::JS::CompileModuleScriptToStencil2;
use js::jsapi::{InstantiateOptions, JSObject, JSScript};
use js::offthread::FrontendContext;
use js::rust::wrappers2::{InstantiateGlobalStencil, InstantiateModuleStencil};
use js::rust::{
    CompileOptionsWrapper, OwningCompileOptionsWrapper, Stencil, transform_str_to_source_text,
};

use crate::scripting::script_execution::{ScriptOptions, fill_compile_options};

/// As for other scripts that compile on a thread.
const STACK_SIZE: usize = 2048 * 1024 - 2 * 4096;

/// Below this many bytes, a module compiles in less time than it takes to hand it over.
const WORTH_A_THREAD: usize = 4096;

/// Scripts that are not modules hold up the page while they compile, but going through a thread
/// lets other work in between. From this length on, it takes about 5 ms to compile one.
// Sanderling: lowered from 32 KiB to 16 KiB so 16-32 KiB classic scripts also parse off `Script#1`.
const LONG_SCRIPT: usize = 16 * 1024;

const MAX_THREADS: usize = 4;

/// How long a thread waits for more work before it ends.
const IDLE_LIMIT: Duration = Duration::from_secs(2);

type Job = Box<dyn FnOnce() + Send>;

struct Pool {
    jobs: VecDeque<Job>,
    idle: usize,
    running: usize,
    threads: Vec<JoinHandle<()>>,
}

static POOL: Mutex<Pool> = Mutex::new(Pool {
    jobs: VecDeque::new(),
    idle: 0,
    running: 0,
    threads: Vec::new(),
});
static NEW_JOB: Condvar = Condvar::new();

/// Has to be called before the JavaScript engine shuts down, which frees memory that the compiled
/// modules use.
pub(crate) fn finish() {
    let threads = {
        let mut pool = POOL.lock().unwrap();
        pool.jobs.clear();
        std::mem::take(&mut pool.threads)
    };
    NEW_JOB.notify_all();
    for thread in threads {
        _ = thread.join();
    }
}

fn work() {
    let mut pool = POOL.lock().unwrap();
    loop {
        if let Some(job) = pool.jobs.pop_front() {
            drop(pool);
            job();
            pool = POOL.lock().unwrap();
            continue;
        }
        pool.idle += 1;
        let (woken, _) = NEW_JOB.wait_timeout(pool, IDLE_LIMIT).unwrap();
        pool = woken;
        pool.idle -= 1;
        if pool.jobs.is_empty() {
            pool.running -= 1;
            return;
        }
    }
}

/// Runs the job on a thread, or gives it back if there cannot be one.
fn submit(job: Job) -> Result<(), Job> {
    let mut pool = POOL.lock().unwrap();
    if pool.idle <= pool.jobs.len() {
        let limit = thread::available_parallelism().map_or(1, |cores| cores.get());
        if pool.running < limit.min(MAX_THREADS) {
            pool.threads.retain(|thread| !thread.is_finished());
            let thread = thread::Builder::new()
                .name("ModuleCompiler".into())
                .stack_size(STACK_SIZE)
                .spawn(work);
            match thread {
                Ok(thread) => {
                    pool.threads.push(thread);
                    pool.running += 1;
                },
                Err(_) if pool.running == 0 => return Err(job),
                Err(_) => {},
            }
        }
    }
    pool.jobs.push_back(job);
    NEW_JOB.notify_one();
    Ok(())
}

/// A module or script that is compiled but does not belong to a page yet.
struct Compiled {
    stencil: Stencil,
    options: InstantiateOptions,
}

// SAFETY: A stencil does not change once it is made, and its reference count is atomic. The options
// are plain values.
#[expect(unsafe_code)]
unsafe impl Send for Compiled {}

pub(crate) struct CompiledModule(Compiled);

impl CompiledModule {
    /// Null, with an exception, if there is not enough memory.
    #[expect(unsafe_code)]
    pub(crate) fn instantiate(&self, cx: &mut JSContext) -> *mut JSObject {
        // SAFETY: The options are valid, and there may be no storage.
        unsafe {
            InstantiateModuleStencil(cx, &self.0.options, *self.0.stencil, std::ptr::null_mut())
        }
    }
}

pub(crate) struct CompiledScript(Compiled);

impl CompiledScript {
    /// Null, with an exception, if there is not enough memory.
    #[expect(unsafe_code)]
    pub(crate) fn instantiate(&self, cx: &mut JSContext) -> *mut JSScript {
        // SAFETY: The options are valid, and there may be no storage.
        unsafe {
            InstantiateGlobalStencil(cx, &self.0.options, *self.0.stencil, std::ptr::null_mut())
        }
    }
}

pub(crate) fn is_worth_a_thread(source: &str) -> bool {
    source.len() >= WORTH_A_THREAD
}

/// Whether a script that is not a module should compile on another thread.
pub(crate) fn is_long_script(source: &str) -> bool {
    source.len() >= LONG_SCRIPT
}

/// Compiles on another thread, and calls `done` there with the source and the module. The module is
/// `None` if the source has an error, which only compiling it in the page can describe.
pub(crate) fn compile(
    cx: &mut JSContext,
    source: String,
    url: &str,
    introduction_type: Option<&'static CStr>,
    line_number: u32,
    done: impl FnOnce(String, Option<CompiledModule>) + Send + 'static,
) {
    let options = fill_compile_options(
        cx,
        url,
        ScriptOptions::empty(),
        introduction_type,
        line_number,
    );
    compile_with(&options, source, compile_to_stencil, |source, module| {
        done(source, module.map(CompiledModule))
    });
}

/// The same for a script that is not a module.
pub(crate) fn compile_script(
    options: &CompileOptionsWrapper,
    source: String,
    done: impl FnOnce(String, Option<CompiledScript>) + Send + 'static,
) {
    compile_with(
        options,
        source,
        compile_script_to_stencil,
        |source, script| done(source, script.map(CompiledScript)),
    );
}

type Compiler = fn(&FrontendContext, &OwningCompileOptionsWrapper, &str) -> Option<Stencil>;

#[expect(unsafe_code)]
fn compile_with(
    options: &CompileOptionsWrapper,
    source: String,
    compiler: Compiler,
    done: impl FnOnce(String, Option<Compiled>) + Send + 'static,
) {
    let context = FrontendContext::new(None);
    // SAFETY: The options are valid as long as their wrapper.
    let base = unsafe { &(*options.ptr)._base };
    let instantiate_options = InstantiateOptions {
        skipFilenameValidation: base.skipFilenameValidation_,
        hideScriptFromDebugger: base.hideScriptFromDebugger_,
        deferDebugMetadata: base.deferDebugMetadata_,
        eagerDelazificationStrategy_: base.eagerDelazificationStrategy_,
        eagerBaselineStrategy_: base.eagerBaselineStrategy_,
    };
    let options = OwningCompileOptionsWrapper::new_for_fc(&context, options.ptr);
    let job = Box::new(move || {
        context.set_stack_quota(STACK_SIZE / 2);
        let compiled = compiler(&context, &options, &source).map(|stencil| Compiled {
            stencil,
            options: instantiate_options,
        });
        done(source, compiled);
    });
    if let Err(job) = submit(job) {
        job();
    }
}

/// See `compile_to_stencil` in `shared_script.rs` for why this uses the function for C.
#[expect(unsafe_code)]
fn compile_script_to_stencil(
    context: &FrontendContext,
    options: &OwningCompileOptionsWrapper,
    source: &str,
) -> Option<Stencil> {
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
    (!stencil.is_null()).then_some(stencil)
}

#[expect(unsafe_code)]
fn compile_to_stencil(
    context: &FrontendContext,
    options: &OwningCompileOptionsWrapper,
    source: &str,
) -> Option<Stencil> {
    let mut text = transform_str_to_source_text(source);
    // SAFETY: The context, options and text outlive the call.
    let stencil = unsafe {
        Stencil::from_raw(CompileModuleScriptToStencil2(
            **context,
            options.read_only(),
            &mut text,
        ))
    };
    (!stencil.is_null()).then_some(stencil)
}
