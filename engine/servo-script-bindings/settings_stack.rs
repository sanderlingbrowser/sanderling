/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::thread;

use js::context::JSContext;
use js::jsapi::{HideScriptedCaller, UnhideScriptedCaller};
use js::rust::Runtime;

use crate::DomTypes;
use crate::interfaces::{DomHelpers, GlobalScopeHelpers};
use crate::root::Dom;

#[derive(Debug, Eq, JSTraceable, PartialEq)]
pub enum StackEntryKind {
    Incumbent,
    Entry,
}

#[cfg_attr(crown, expect(crown::unrooted_must_root))]
#[derive(JSTraceable)]
pub struct StackEntry<D: DomTypes> {
    pub global: Dom<D::GlobalScope>,
    pub kind: StackEntryKind,
}

/// Marks the upper halves of the vector registers as unused, before script runs.
///
/// SpiderMonkey's machine code for WebAssembly mixes the old and the new encoding of
/// 128-bit vector instructions. On Intel processors that is many times slower while the
/// upper halves are in use, and some native code leaves them so.
#[expect(unsafe_code)]
#[inline]
fn clear_upper_vector_state() {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx") {
        // SAFETY: the processor has AVX, and no Rust code keeps a value in the upper half
        // of a vector register across a call, as the calling convention does not allow it.
        unsafe { std::arch::x86_64::_mm256_zeroupper() };
    }
}

/// Wrapper that pushes and pops entries from the script settings stack.
///
/// <https://html.spec.whatwg.org/multipage/#prepare-to-run-script>
/// <https://html.spec.whatwg.org/multipage/#clean-up-after-running-script>
pub fn run_a_script<D, R, C>(cx: &mut C, global: &D::GlobalScope, f: impl FnOnce(&mut C) -> R) -> R
where
    C: AsMut<JSContext>,
    D: DomTypes,
{
    let settings_stack = <D as DomHelpers<D>>::settings_stack();
    let _span = settings_stack.with(|stack| {
        trace!("Prepare to run script with {:p}", global);
        let mut stack = stack.borrow_mut();
        stack.push(StackEntry {
            global: Dom::from_ref(global),
            kind: StackEntryKind::Entry,
        });
        profile_traits::info_span!("ScriptEvaluate", url = global.get_url().to_string()).entered()
    });
    clear_upper_vector_state();
    let result = f(cx);
    let stack_is_empty = settings_stack.with(|stack| {
        let mut stack = stack.borrow_mut();
        let entry = stack.pop().unwrap();
        assert_eq!(
            &*entry.global as *const D::GlobalScope, global as *const D::GlobalScope,
            "Dropped AutoEntryScript out of order."
        );
        assert_eq!(entry.kind, StackEntryKind::Entry);
        trace!("Clean up after running script with {:p}", &*entry.global);
        stack.is_empty()
    });

    // Step 5
    if stack_is_empty && !thread::panicking() {
        global.perform_a_microtask_checkpoint(cx.as_mut());
    }
    result
}

/// Sanderling: fused equivalent of [`run_a_script`] + optional [`run_a_callback`] for
/// [`crate::callback::call_setup`]. Halves TLS lookups and `RefCell` borrows on `settings_stack`,
/// and passes `cx` directly to `HideScriptedCaller`/`UnhideScriptedCaller` instead of looking up
/// `Runtime::get()`.
#[inline]
pub(crate) fn run_a_script_and_callback<D, R>(
    cx: &mut JSContext,
    entry_global: &D::GlobalScope,
    incumbent_global: Option<&D::GlobalScope>,
    f: impl FnOnce(&mut JSContext) -> R,
) -> R
where
    D: DomTypes,
{
    let settings_stack = <D as DomHelpers<D>>::settings_stack();
    let _span = settings_stack.with(|stack| {
        trace!("Prepare to run script with {:p}", entry_global);
        let mut stack = stack.borrow_mut();
        stack.push(StackEntry {
            global: Dom::from_ref(entry_global),
            kind: StackEntryKind::Entry,
        });
        if let Some(incumbent) = incumbent_global {
            trace!("Prepare to run a callback with {:p}", incumbent);
            stack.push(StackEntry {
                global: Dom::from_ref(incumbent),
                kind: StackEntryKind::Incumbent,
            });
        }
        profile_traits::info_span!("ScriptEvaluate", url = entry_global.get_url().to_string())
            .entered()
    });
    clear_upper_vector_state();
    if incumbent_global.is_some() {
        // <https://html.spec.whatwg.org/multipage/#prepare-to-run-a-callback>
        // Step 2-3.
        unsafe {
            HideScriptedCaller(cx.raw_cx());
        }
    }
    let result = f(cx);
    if incumbent_global.is_some() {
        // <https://html.spec.whatwg.org/multipage/#clean-up-after-running-a-callback>
        // Step 1-2.
        unsafe {
            UnhideScriptedCaller(cx.raw_cx());
        }
    }
    let stack_is_empty = settings_stack.with(|stack| {
        let mut stack = stack.borrow_mut();
        if let Some(incumbent) = incumbent_global {
            let entry = stack.pop().unwrap();
            debug_assert_eq!(
                &*entry.global as *const D::GlobalScope,
                incumbent as *const D::GlobalScope,
                "Dropped AutoIncumbentScript out of order."
            );
            debug_assert_eq!(entry.kind, StackEntryKind::Incumbent);
            trace!(
                "Clean up after running a callback with {:p}",
                &*entry.global
            );
        }
        let entry = stack.pop().unwrap();
        debug_assert_eq!(
            &*entry.global as *const D::GlobalScope,
            entry_global as *const D::GlobalScope,
            "Dropped AutoEntryScript out of order."
        );
        debug_assert_eq!(entry.kind, StackEntryKind::Entry);
        trace!("Clean up after running script with {:p}", &*entry.global);
        stack.is_empty()
    });

    // Step 5
    if stack_is_empty && !thread::panicking() {
        entry_global.perform_a_microtask_checkpoint(cx);
    }
    result
}

/// Wrapper that pushes and pops entries from the script settings stack.
///
/// <https://html.spec.whatwg.org/multipage/#prepare-to-run-a-callback>
/// <https://html.spec.whatwg.org/multipage/#clean-up-after-running-a-callback>
pub fn run_a_callback<D: DomTypes, R>(global: &D::GlobalScope, f: impl FnOnce() -> R) -> R {
    let settings_stack = <D as DomHelpers<D>>::settings_stack();
    let cx = Runtime::get().expect("Creating a new incumbent script after runtime shutdown");
    // <https://html.spec.whatwg.org/multipage/#prepare-to-run-a-callback>
    // Step 2-3.
    unsafe {
        HideScriptedCaller(cx.as_ptr());
    }
    settings_stack.with(|stack| {
        trace!("Prepare to run a callback with {:p}", global);
        // Step 1.
        let mut stack = stack.borrow_mut();
        stack.push(StackEntry {
            global: Dom::from_ref(global),
            kind: StackEntryKind::Incumbent,
        });
    });
    let result = f();
    // <https://html.spec.whatwg.org/multipage/#clean-up-after-running-a-callback>
    settings_stack.with(|stack| {
        // Step 4.
        let mut stack = stack.borrow_mut();
        let entry = stack.pop().unwrap();
        // Step 3.
        assert_eq!(
            &*entry.global as *const D::GlobalScope as usize,
            global as *const D::GlobalScope as usize,
            "Dropped AutoIncumbentScript out of order."
        );
        assert_eq!(entry.kind, StackEntryKind::Incumbent);
        trace!(
            "Clean up after running a callback with {:p}",
            &*entry.global
        );
    });
    unsafe {
        // Step 1-2.
        UnhideScriptedCaller(cx.as_ptr());
    }
    result
}
