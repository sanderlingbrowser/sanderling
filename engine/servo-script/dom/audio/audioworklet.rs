/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::OnceCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use servo_media::audio::param::ParamRate;

use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::window::Window;
use crate::dom::worklet::{DedicatedWorkletThread, Worklet, WorkletScheduler};
use crate::dom::workletglobalscope::{WorkletGlobalScopeInit, WorkletGlobalScopeType};

/// What a class of a worklet says about one of its parameters.
#[derive(Clone)]
pub(crate) struct Parameter {
    pub(crate) name: String,
    pub(crate) default: f32,
    pub(crate) min: f32,
    pub(crate) max: f32,
    pub(crate) rate: ParamRate,
}

/// What the page and its worklet both know.
pub(crate) struct AudioWorkletShared {
    pub(crate) sample_rate: f32,
    /// The classes that the worklet has registered.
    /// <https://webaudio.github.io/web-audio-api/#node-name-to-parameter-descriptor-map>
    processors: Mutex<HashMap<String, Vec<Parameter>>>,
}

impl AudioWorkletShared {
    pub(crate) fn processors(&self) -> MutexGuard<'_, HashMap<String, Vec<Parameter>>> {
        self.processors.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// <https://webaudio.github.io/web-audio-api/#audioworklet>
#[dom_struct]
pub(crate) struct AudioWorklet {
    worklet: Worklet,
    #[no_trace]
    #[ignore_malloc_size_of = "Shared with the worklet"]
    shared: Arc<AudioWorkletShared>,
    /// Runs from the first module on.
    #[no_trace]
    #[ignore_malloc_size_of = "Rc"]
    thread: Rc<OnceCell<Rc<DedicatedWorkletThread>>>,
}

impl AudioWorklet {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        sample_rate: f32,
    ) -> DomRoot<AudioWorklet> {
        let shared = Arc::new(AudioWorkletShared {
            sample_rate,
            processors: Default::default(),
        });
        let mut init = WorkletGlobalScopeInit::from(window);
        init.audio = Some(shared.clone());
        let thread = Rc::<OnceCell<Rc<DedicatedWorkletThread>>>::default();
        let started = thread.clone();
        let origin = window.upcast::<GlobalScope>().origin();
        let shares_memory = script_bindings::shared_memory::is_isolated(&origin);
        let start = Box::new(move || {
            let thread = started
                .get_or_init(|| Rc::new(DedicatedWorkletThread::spawn(init, shares_memory)));
            thread.clone() as Rc<_>
        });
        let worklet = AudioWorklet {
            worklet: Worklet::new_inherited(window, WorkletGlobalScopeType::Audio, start),
            shared,
            thread,
        };
        reflect_dom_object(cx, Box::new(worklet), window)
    }

    pub(crate) fn shared(&self) -> &Arc<AudioWorkletShared> {
        &self.shared
    }

    /// `None` before the first module.
    pub(crate) fn scheduler(&self) -> Option<WorkletScheduler> {
        Some(self.thread.get()?.scheduler(self.worklet.worklet_id()))
    }
}
