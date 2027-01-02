/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: where the scripts run that make sound for `AudioWorkletNode`s.

use std::cell::Cell;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::SyncSender;
use std::sync::Arc;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::jsapi::{HandleValueArray, Heap, IsCallable, IsConstructor, JSObject};
use js::jsval::{JSVal, ObjectValue, UndefinedValue};
use js::rust::wrappers2::{Call, Construct1, JS_ClearPendingException, JS_FreezeObject, JS_NewPlainObject, NewArrayObject};
use js::rust::{HandleValue, ToBoolean};
use js::typedarray::Float32;
use script_bindings::callback::{HasCallbackHolder, RootedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::interfaces::HasOrigin;
use script_bindings::reflector::DomObject;
use script_bindings::settings_stack::run_a_script;
use servo_base::id::PipelineId;
use servo_constellation_traits::StructuredSerializedData;
use servo_media::audio::worklet_node::{WorkletAnswer, WorkletBlock};
use servo_url::{MutableOrigin, ServoUrl};

use crate::dom::audio::audioworklet::{AudioWorkletShared, Parameter};
use crate::dom::audio::audioworkletprocessor::AudioWorkletProcessor;
use crate::dom::bindings::buffer_source::create_buffer_source;
use crate::dom::bindings::codegen::Bindings::AudioWorkletGlobalScopeBinding;
use crate::dom::bindings::codegen::Bindings::AudioWorkletGlobalScopeBinding::{
    AudioParamDescriptor, AudioWorkletGlobalScopeMethods, AudioWorkletProcessorConstructor,
};
use crate::dom::bindings::conversions::{get_property, get_property_jsval, root_from_object};
use crate::dom::bindings::error::{Error, ErrorInfo, Fallible, error_info_from_pending_exception};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::structuredclone;
use crate::dom::bindings::utils::set_dictionary_property;
use crate::dom::globalscope::GlobalScope;
use crate::dom::messageport::MessagePort;
use crate::dom::worklet::WorkletExecutor;
use crate::dom::workletglobalscope::{WorkletGlobalScope, WorkletGlobalScopeInit};
use crate::conversions::Convert;
use crate::realms::enter_auto_realm;

const BLOCK: usize = 128;

/// Tells the page that a processor has thrown.
pub(crate) type TellFailure = Box<dyn Fn(ErrorInfo) + Send>;

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Processor {
    object: Dom<AudioWorkletProcessor>,
    /// Their names, in the order of the values.
    parameters: Vec<String>,
    #[no_trace]
    #[ignore_malloc_size_of = "Fn"]
    tell_failure: Rc<TellFailure>,
}

/// <https://webaudio.github.io/web-audio-api/#audioworkletglobalscope>
#[dom_struct]
pub(crate) struct AudioWorkletGlobalScope {
    worklet_global: WorkletGlobalScope,
    #[no_trace]
    #[ignore_malloc_size_of = "Shared with the page"]
    shared: Arc<AudioWorkletShared>,
    frame: Cell<u64>,
    /// <https://webaudio.github.io/web-audio-api/#node-name-to-processor-constructor-map>
    #[ignore_malloc_size_of = "mozjs"]
    constructors: DomRefCell<HashMap<String, Box<Heap<JSVal>>>>,
    /// By the numbers of their nodes.
    processors: DomRefCell<HashMap<u64, Processor>>,
    /// <https://webaudio.github.io/web-audio-api/#pending-processor-construction-data>
    pending_port: MutNullableDom<MessagePort>,
}

impl AudioWorkletGlobalScope {
    pub(crate) fn new(
        cx: &mut JSContext,
        pipeline_id: PipelineId,
        base_url: ServoUrl,
        inherited_secure_context: Option<bool>,
        executor: WorkletExecutor,
        init: &WorkletGlobalScopeInit,
        closing: Arc<AtomicBool>,
    ) -> DomRoot<AudioWorkletGlobalScope> {
        let global = Box::new(AudioWorkletGlobalScope {
            worklet_global: WorkletGlobalScope::new_inherited(
                pipeline_id,
                base_url,
                inherited_secure_context,
                executor,
                init,
                closing,
            ),
            shared: init.audio.clone().expect("Only audio worklets have this global"),
            frame: Cell::new(0),
            constructors: Default::default(),
            processors: Default::default(),
            pending_port: Default::default(),
        });
        AudioWorkletGlobalScopeBinding::Wrap::<crate::DomTypeHolder>(cx, &global.origin(), global)
    }

    pub(crate) fn take_pending_port(&self) -> Option<DomRoot<MessagePort>> {
        let port = self.pending_port.get();
        self.pending_port.set(None);
        port
    }

    /// <https://webaudio.github.io/web-audio-api/#AudioWorkletProcessor-instantiation>
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn make_processor(
        &self,
        cx: &mut JSContext,
        node: u64,
        name: &str,
        options: StructuredSerializedData,
        parameters: Vec<String>,
        frame: u64,
        tell_failure: TellFailure,
    ) {
        self.frame.set(frame);
        let mut realm = enter_auto_realm(cx, self);
        let cx = &mut *realm;
        let made = run_a_script::<crate::DomTypeHolder, _, _>(cx, self.upcast(), |cx| {
            self.construct(cx, name, options)
        });
        self.pending_port.set(None);
        match made {
            Ok(object) => {
                let processor = Processor {
                    object: Dom::from_ref(&*object),
                    parameters,
                    tell_failure: Rc::new(tell_failure),
                };
                self.processors.borrow_mut().insert(node, processor);
            },
            Err(error) => tell_failure(describe(cx, error)),
        }
    }

    #[expect(unsafe_code)]
    fn construct(
        &self,
        cx: &mut JSContext,
        name: &str,
        options: StructuredSerializedData,
    ) -> Fallible<DomRoot<AudioWorkletProcessor>> {
        rooted!(&in(cx) let mut constructor = UndefinedValue());
        match self.constructors.borrow().get(name) {
            Some(known) => constructor.set(known.get()),
            None => return Err(Error::InvalidState(None)),
        }
        rooted!(&in(cx) let mut options_value = UndefinedValue());
        let ports =
            structuredclone::read(cx, self.upcast(), options, options_value.handle_mut())?;
        self.pending_port.set(ports.first().map(|port| &**port));
        rooted!(&in(cx) let arguments = vec![options_value.get()]);
        rooted!(&in(cx) let mut object = std::ptr::null_mut::<JSObject>());
        // SAFETY: all of them are rooted.
        let is_made = unsafe {
            Construct1(
                cx,
                constructor.handle(),
                &HandleValueArray::from(&arguments),
                object.handle_mut(),
            )
        };
        if !is_made {
            return Err(Error::JSFailed);
        }
        // SAFETY: the object is rooted.
        unsafe { root_from_object::<AudioWorkletProcessor>(cx, object.get()) }.map_err(|()| {
            Error::Type(c"The constructor has not made an AudioWorkletProcessor".to_owned())
        })
    }

    pub(crate) fn forget_processor(&self, node: u64) {
        self.processors.borrow_mut().remove(&node);
    }

    /// <https://webaudio.github.io/web-audio-api/#rendering-loop>, the part for a processor.
    pub(crate) fn process(
        &self,
        cx: &mut JSContext,
        node: u64,
        block: WorkletBlock,
        answer: SyncSender<WorkletAnswer>,
    ) {
        self.frame.set(block.frame);
        let mut given = WorkletAnswer {
            outputs: Vec::new(),
            goes_on: false,
            has_failed: false,
        };
        let known = self.processors.borrow().get(&node).map(|processor| {
            (
                DomRoot::from_ref(&*processor.object),
                processor.parameters.clone(),
                processor.tell_failure.clone(),
            )
        });
        let Some((processor, parameters, tell_failure)) = known else {
            given.has_failed = true;
            let _ = answer.send(given);
            return;
        };
        let mut realm = enter_auto_realm(cx, self);
        let cx = &mut *realm;
        let result = run_a_script::<crate::DomTypeHolder, _, _>(cx, self.upcast(), |cx| {
            call(cx, &processor, &parameters, &block, &mut given.outputs)
        });
        match result {
            Ok(goes_on) => given.goes_on = goes_on,
            Err(error) => {
                given.outputs.clear();
                given.has_failed = true;
                self.forget_processor(node);
                tell_failure(describe(cx, error));
            },
        }
        let _ = answer.send(given);
    }
}

/// Calls `process` of a processor. Whether it wants to go on without inputs.
#[expect(unsafe_code)]
fn call(
    cx: &mut JSContext,
    processor: &AudioWorkletProcessor,
    names: &[String],
    block: &WorkletBlock,
    outputs: &mut Vec<Vec<f32>>,
) -> Fallible<bool> {
    rooted!(&in(cx) let this = processor.reflector().get_jsobject().get());
    rooted!(&in(cx) let this_value = ObjectValue(this.get()));
    rooted!(&in(cx) let mut process = UndefinedValue());
    get_property_jsval(cx, this.handle(), c"process", process.handle_mut())?;
    if !process.is_object() || unsafe { !IsCallable(process.to_object()) } {
        return Err(Error::Type(c"The processor has no process method".to_owned()));
    }

    rooted!(&in(cx) let mut given = Vec::<JSVal>::with_capacity(block.inputs.len()));
    for input in &block.inputs {
        rooted!(&in(cx) let mut channels = Vec::<JSVal>::with_capacity(input.len()));
        for channel in input {
            let samples = samples(cx, channel)?;
            channels.push(samples);
        }
        let channels = list(cx, &HandleValueArray::from(&channels))?;
        given.push(channels);
    }
    rooted!(&in(cx) let inputs = list(cx, &HandleValueArray::from(&given))?);

    // All the channels of all the outputs, to read them afterwards.
    rooted!(&in(cx) let mut wanted = Vec::<JSVal>::new());
    rooted!(&in(cx) let mut given = Vec::<JSVal>::with_capacity(block.outputs.len()));
    for count in &block.outputs {
        rooted!(&in(cx) let mut channels = Vec::<JSVal>::with_capacity(usize::from(*count)));
        for _ in 0..*count {
            let samples = samples(cx, &[0.; BLOCK])?;
            channels.push(samples);
            wanted.push(samples);
        }
        let channels = list(cx, &HandleValueArray::from(&channels))?;
        given.push(channels);
    }
    rooted!(&in(cx) let made = list(cx, &HandleValueArray::from(&given))?);

    rooted!(&in(cx) let parameters = unsafe { JS_NewPlainObject(cx) });
    if parameters.is_null() {
        return Err(Error::JSFailed);
    }
    for (name, values) in names.iter().zip(&block.parameters) {
        rooted!(&in(cx) let values = samples(cx, values)?);
        let Ok(name) = std::ffi::CString::new(name.as_str()) else {
            continue;
        };
        set_dictionary_property(cx, parameters.handle(), &name, values.handle())
            .map_err(|()| Error::JSFailed)?;
    }

    rooted!(&in(cx) let arguments = vec![inputs.get(), made.get(), ObjectValue(parameters.get())]);
    rooted!(&in(cx) let mut result = UndefinedValue());
    // SAFETY: all of them are rooted.
    let has_run = unsafe {
        Call(
            cx,
            this_value.handle(),
            process.handle(),
            &HandleValueArray::from(&arguments),
            result.handle_mut(),
        )
    };
    if !has_run {
        return Err(Error::JSFailed);
    }

    let mut wanted = wanted.iter();
    for count in &block.outputs {
        let mut samples = vec![0.; usize::from(*count) * BLOCK];
        for channel in samples.chunks_exact_mut(BLOCK) {
            let Some(value) = wanted.next() else {
                break;
            };
            typedarray!(&in(cx) let array: Float32Array = value.to_object());
            // One that the script has given away is silent.
            if let Ok(array) = array {
                // SAFETY: nothing else runs while it is read.
                let array = unsafe { array.as_slice() };
                if let Some(array) = array.filter(|array| array.len() == BLOCK) {
                    channel.copy_from_slice(array);
                }
            }
        }
        outputs.push(samples);
    }
    // SAFETY: the value is rooted.
    Ok(unsafe { ToBoolean(result.handle()) })
}

fn samples(cx: &mut JSContext, values: &[f32]) -> Fallible<JSVal> {
    rooted!(&in(cx) let mut array = std::ptr::null_mut::<JSObject>());
    create_buffer_source::<Float32>(cx, values, array.handle_mut()).map_err(|()| Error::JSFailed)?;
    Ok(ObjectValue(array.get()))
}

/// A frozen array.
#[expect(unsafe_code)]
fn list(cx: &mut JSContext, values: &HandleValueArray) -> Fallible<JSVal> {
    // SAFETY: the values are rooted, and the array is before it is frozen.
    unsafe {
        rooted!(&in(cx) let array = NewArrayObject(cx, values));
        if array.is_null() || !JS_FreezeObject(cx, array.handle()) {
            return Err(Error::JSFailed);
        }
        Ok(ObjectValue(array.get()))
    }
}

/// What to tell the page about an error. The exception is not pending any more then.
#[expect(unsafe_code)]
fn describe(cx: &mut JSContext, error: Error) -> ErrorInfo {
    let global = GlobalScope::from_current_realm(&mut js::realm::CurrentRealm::assert(cx));
    rooted!(&in(cx) let mut value = UndefinedValue());
    if !matches!(error, Error::JSFailed) {
        crate::dom::bindings::error::throw_dom_exception(cx, &global, error);
    }
    let info = error_info_from_pending_exception(cx, value.handle_mut());
    // SAFETY: the context is that of this thread.
    unsafe { JS_ClearPendingException(cx) };
    info.unwrap_or_else(|| ErrorInfo {
        message: "The processor was stopped".into(),
        filename: String::new(),
        lineno: 0,
        column: 0,
    })
}

impl AudioWorkletGlobalScopeMethods<crate::DomTypeHolder> for AudioWorkletGlobalScope {
    /// <https://webaudio.github.io/web-audio-api/#dom-audioworkletglobalscope-registerprocessor>
    #[expect(unsafe_code)]
    fn RegisterProcessor(
        &self,
        cx: &mut JSContext,
        name: DOMString,
        constructor: RootedCallback<AudioWorkletProcessorConstructor>,
    ) -> Fallible<()> {
        let name = name.to_string();
        // Steps 1 and 2.
        if name.is_empty() {
            return Err(Error::NotSupported(Some("The name is empty".into())));
        }
        if self.constructors.borrow().contains_key(&name) {
            return Err(Error::NotSupported(Some(format!(
                "{name} is already registered"
            ))));
        }
        // Step 3.
        rooted!(&in(cx) let constructor = constructor.callback_holder().get());
        if unsafe { !IsConstructor(constructor.get()) } {
            return Err(Error::Type(c"Not a constructor".to_owned()));
        }
        // Steps 4 and 5.
        rooted!(&in(cx) let mut prototype = UndefinedValue());
        get_property_jsval(cx, constructor.handle(), c"prototype", prototype.handle_mut())?;
        if !prototype.is_object() {
            return Err(Error::Type(c"The prototype is not an object".to_owned()));
        }
        // Steps 6 and 7.
        let descriptors: Vec<AudioParamDescriptor> =
            get_property(cx, constructor.handle(), c"parameterDescriptors", ())?
                .unwrap_or_default();
        let mut parameters = Vec::<Parameter>::with_capacity(descriptors.len());
        for descriptor in descriptors {
            let parameter = Parameter {
                name: descriptor.name.to_string(),
                default: *descriptor.defaultValue,
                min: *descriptor.minValue,
                max: *descriptor.maxValue,
                rate: descriptor.automationRate.convert(),
            };
            if parameters.iter().any(|known| known.name == parameter.name) {
                return Err(Error::NotSupported(Some(format!(
                    "There are two parameters {}",
                    parameter.name
                ))));
            }
            if !(parameter.min..=parameter.max).contains(&parameter.default) {
                return Err(Error::InvalidState(Some(format!(
                    "The default value of {} is out of its range",
                    parameter.name
                ))));
            }
            parameters.push(parameter);
        }
        // Step 8. It has to be where it stays before it is set.
        let mut constructors = self.constructors.borrow_mut();
        if let Entry::Vacant(entry) = constructors.entry(name.clone()) {
            entry
                .insert(Box::new(Heap::default()))
                .set(ObjectValue(constructor.get()));
        }
        drop(constructors);
        // Step 9. The page sees it before it hears that the module has run.
        self.shared.processors().insert(name, parameters);
        Ok(())
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audioworkletglobalscope-currentframe>
    fn CurrentFrame(&self) -> u64 {
        self.frame.get()
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audioworkletglobalscope-currenttime>
    fn CurrentTime(&self) -> Finite<f64> {
        Finite::wrap(self.frame.get() as f64 / f64::from(self.shared.sample_rate))
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audioworkletglobalscope-samplerate>
    fn SampleRate(&self) -> Finite<f32> {
        Finite::wrap(self.shared.sample_rate)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audioworkletglobalscope-renderquantumsize>
    fn RenderQuantumSize(&self) -> u32 {
        BLOCK as u32
    }
}

impl HasOrigin for AudioWorkletGlobalScope {
    fn origin(&self) -> MutableOrigin {
        self.upcast::<WorkletGlobalScope>().origin()
    }
}
