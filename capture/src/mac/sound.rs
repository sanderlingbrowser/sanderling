//! Microphones and speakers through Core Audio.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;

use objc2_audio_toolbox::*;
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::{CFRetained, CFString};

use crate::sound::{BLOCK, Blocks, RATE};
use crate::{Access, Device, Effects, Kind, OnEnd, Permission, Problem, Running, failed};

/// The group of what is in the computer itself.
pub const BUILT_IN: &str = "built-in";

fn address(name: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: name,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// Reads a property that is a list of numbers.
fn numbers(object: AudioObjectID, name: u32, scope: u32) -> Vec<u32> {
    let mut address = address(name, scope);
    let address = NonNull::from(&mut address);
    let mut size = 0u32;
    // SAFETY: there is room for as many bytes as is said.
    unsafe {
        let bytes = NonNull::from(&mut size);
        if AudioObjectGetPropertyDataSize(object, address, 0, ptr::null(), bytes) != 0 {
            return Vec::new();
        }
        let mut list = vec![0u32; (size as usize / 4).min(4096)];
        if list.is_empty() {
            return list;
        }
        size = list.len() as u32 * 4;
        let (bytes, data) = (NonNull::from(&mut size), NonNull::from(&mut *list).cast());
        if AudioObjectGetPropertyData(object, address, 0, ptr::null(), bytes, data) != 0 {
            return Vec::new();
        }
        list.truncate(size as usize / 4);
        list
    }
}

fn number(object: AudioObjectID, name: u32) -> u32 {
    let numbers = numbers(object, name, kAudioObjectPropertyScopeGlobal);
    numbers.first().copied().unwrap_or(0)
}

fn text(object: AudioObjectID, name: u32) -> Option<String> {
    let mut address = address(name, kAudioObjectPropertyScopeGlobal);
    let mut text: *const CFString = ptr::null();
    let mut size = size_of_val(&text) as u32;
    // SAFETY: these properties are strings, and they belong to who asks.
    unsafe {
        let status = AudioObjectGetPropertyData(
            object,
            NonNull::from(&mut address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut text).cast(),
        );
        if status != 0 {
            return None;
        }
        let text = CFRetained::from_raw(NonNull::new(text.cast_mut())?);
        Some(text.to_string())
    }
}

struct Found {
    object: AudioObjectID,
    device: Device,
}

fn find(kind: Kind) -> Vec<Found> {
    let (scope, default) = match kind {
        Kind::Speaker => (
            kAudioObjectPropertyScopeOutput,
            kAudioHardwarePropertyDefaultOutputDevice,
        ),
        _ => (
            kAudioObjectPropertyScopeInput,
            kAudioHardwarePropertyDefaultInputDevice,
        ),
    };
    let system = kAudioObjectSystemObject as AudioObjectID;
    let default = number(system, default);
    let all = numbers(
        system,
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
    );
    let devices = all.into_iter().filter_map(|object| {
        if numbers(object, kAudioDevicePropertyStreams, scope).is_empty() {
            return None;
        }
        let id = text(object, kAudioDevicePropertyDeviceUID)?;
        // The system makes these for taking echo out.
        if id.starts_with("VPAUAggregateAudioDevice")
            || number(object, kAudioDevicePropertyIsHidden) != 0
        {
            return None;
        }
        let label = text(object, kAudioObjectPropertyName).unwrap_or_default();
        let transport = number(object, kAudioDevicePropertyTransportType);
        let is_built_in = transport == kAudioDeviceTransportTypeBuiltIn;
        Some(Found {
            object,
            device: Device {
                id,
                kind,
                group: if is_built_in {
                    BUILT_IN.into()
                } else {
                    label.clone()
                },
                label,
                is_default: object == default,
            },
        })
    });
    devices.collect()
}

pub fn devices() -> Vec<Device> {
    let found = find(Kind::Microphone)
        .into_iter()
        .chain(find(Kind::Speaker));
    found.map(|found| found.device).collect()
}

type OnNews = Box<dyn FnMut() + Send>;

/// Calls back when a property changes, until it is dropped.
pub struct Listener {
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
    /// This stays for ever, as the system may still be on its way to it when it has been told to
    /// stop. It is empty then.
    on_news: &'static Mutex<Option<OnNews>>,
}

unsafe extern "C-unwind" fn hear_news(
    _: AudioObjectID,
    _: u32,
    _: NonNull<AudioObjectPropertyAddress>,
    on_news: *mut c_void,
) -> i32 {
    // SAFETY: it is the address of a `Listener::on_news`.
    let on_news = unsafe { &*on_news.cast::<Mutex<Option<OnNews>>>() };
    if let Some(on_news) = &mut *on_news.lock().unwrap_or_else(PoisonError::into_inner) {
        on_news();
    }
    0
}

impl Listener {
    pub fn new(object: AudioObjectID, name: u32, on_news: OnNews) -> Self {
        let on_news: &'static _ = Box::leak(Box::new(Mutex::new(Some(on_news))));
        let mut new = Self {
            object,
            address: address(name, kAudioObjectPropertyScopeGlobal),
            on_news,
        };
        let data = ptr::from_ref(on_news).cast_mut().cast();
        // SAFETY: what is called has the right types, and its data stay for ever.
        unsafe {
            let address = NonNull::from(&mut new.address);
            AudioObjectAddPropertyListener(object, address, Some(hear_news), data);
        }
        new
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let data = ptr::from_ref(self.on_news).cast_mut().cast();
        // SAFETY: as above.
        unsafe {
            let address = NonNull::from(&mut self.address);
            AudioObjectRemovePropertyListener(self.object, address, Some(hear_news), data);
        }
        // Waits for a call that is under way.
        *self.on_news.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

fn format(channels: u16) -> AudioStreamBasicDescription {
    let bytes = u32::from(channels) * 4;
    AudioStreamBasicDescription {
        mSampleRate: RATE.into(),
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: bytes,
        mFramesPerPacket: 1,
        mBytesPerFrame: bytes,
        mChannelsPerFrame: channels.into(),
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

pub fn open(
    id: Option<&str>,
    effects: Effects,
    start: impl FnOnce(u16, Effects) -> Blocks,
    on_end: OnEnd,
) -> Result<Running, Problem> {
    // Otherwise the system would ask now, and send silence until there is an answer.
    if super::permission(Access::Microphone) != Permission::Granted {
        return Err(Problem::Denied);
    }
    let microphones = find(Kind::Microphone);
    let found = match id {
        Some(id) => microphones.iter().find(|found| found.device.id == id),
        None => microphones
            .iter()
            .find(|found| found.device.is_default)
            .or(microphones.first()),
    };
    let found = found.ok_or(Problem::NotFound)?;
    let device: Running = if effects.echo_cancellation {
        // The system takes out noise together with echo, and cannot do one alone.
        let blocks = start(1, Effects::NONE);
        // By itself, the unit goes with the default.
        let chosen = id.map(|_| found.object);
        Box::new(Unit::open(chosen, effects.auto_gain, blocks)?)
    } else {
        let streams = numbers(
            found.object,
            kAudioDevicePropertyStreams,
            kAudioObjectPropertyScopeInput,
        );
        // Voices are in the middle, and cleaning them takes half as long like this.
        let channels = match effects {
            Effects::NONE => streams.first().map_or(1, |stream| channels(*stream)),
            _ => 1,
        };
        let blocks = start(channels, effects);
        Box::new(Queue::open(&found.device.id, channels, blocks)?)
    };
    let mut on_end = Some(on_end);
    let object = found.object;
    let is_alive = kAudioDevicePropertyDeviceIsAlive;
    let listener = Listener::new(
        object,
        is_alive,
        Box::new(move || {
            // One that is gone has no properties either, which reads as zero.
            if number(object, is_alive) == 0
                && let Some(on_end) = on_end.take()
            {
                on_end(Problem::NotFound);
            }
        }),
    );
    // The listener goes first.
    Ok(Box::new((listener, device)))
}

/// One or two, whichever is nearer to what a stream has.
fn channels(stream: AudioObjectID) -> u16 {
    let mut address = address(
        kAudioStreamPropertyVirtualFormat,
        kAudioObjectPropertyScopeGlobal,
    );
    let mut format = self::format(1);
    let mut size = size_of_val(&format) as u32;
    // SAFETY: there is room for the format.
    unsafe {
        AudioObjectGetPropertyData(
            stream,
            NonNull::from(&mut address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut format).cast(),
        );
    }
    format.mChannelsPerFrame.clamp(1, 2) as u16
}

/// A microphone as it is. The system changes the rate.
struct Queue {
    queue: AudioQueueRef,
    /// The queue has the address of this.
    _blocks: Box<Blocks>,
}

// SAFETY: a queue may be used on any thread, and the blocks only by its own.
unsafe impl Send for Queue {}

unsafe extern "C-unwind" fn hear_queue(
    blocks: *mut c_void,
    queue: AudioQueueRef,
    buffer: AudioQueueBufferRef,
    _: NonNull<AudioTimeStamp>,
    _: u32,
    _: *const AudioStreamPacketDescription,
) {
    // SAFETY: the first is the address of `Queue::_blocks`, and only the queue's thread comes
    // here. The buffer has as many bytes as it says.
    unsafe {
        let about = &*buffer;
        let count = about.mAudioDataByteSize as usize / size_of::<f32>();
        let data = std::slice::from_raw_parts(about.mAudioData.as_ptr().cast::<f32>(), count);
        (*blocks.cast::<Blocks>()).push(data);
        // Fails when it is stopping.
        AudioQueueEnqueueBuffer(queue, buffer, 0, ptr::null());
    }
}

impl Queue {
    fn open(id: &str, channels: u16, blocks: Blocks) -> Result<Self, Problem> {
        let mut blocks = Box::new(blocks);
        let mut format = format(channels);
        let mut queue: AudioQueueRef = ptr::null_mut();
        // SAFETY: what is made is checked, and `drop` gives it back.
        unsafe {
            let status = AudioQueueNewInput(
                NonNull::from(&mut format),
                Some(hear_queue),
                (&raw mut *blocks).cast(),
                // A thread of its own.
                None,
                None,
                0,
                NonNull::from(&mut queue),
            );
            check("a queue", status)?;
            let new = Self {
                queue,
                _blocks: blocks,
            };
            let name = CFString::from_str(id);
            let mut name: *const CFString = &*name;
            let data = NonNull::from(&mut name).cast();
            let size = size_of_val(&name) as u32;
            check(
                "picking the microphone",
                AudioQueueSetProperty(queue, kAudioQueueProperty_CurrentDevice, data, size),
            )?;
            for _ in 0..4 {
                let mut buffer: AudioQueueBufferRef = ptr::null_mut();
                let bytes = BLOCK as u32 * format.mBytesPerFrame;
                check(
                    "a buffer",
                    AudioQueueAllocateBuffer(queue, bytes, NonNull::from(&mut buffer)),
                )?;
                check(
                    "a buffer",
                    AudioQueueEnqueueBuffer(queue, buffer, 0, ptr::null()),
                )?;
            }
            check("starting", AudioQueueStart(queue, ptr::null()))?;
            Ok(new)
        }
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        // SAFETY: with `true`, both wait until nothing is called any more.
        unsafe {
            AudioQueueStop(self.queue, true);
            AudioQueueDispose(self.queue, true);
        }
    }
}

fn check(what: &str, status: i32) -> Result<(), Problem> {
    match status {
        0 => Ok(()),
        _ => Err(failed(format!("{what}: {status}"))),
    }
}

/// The system's own unit for calls, which knows what the speakers play.
struct Unit {
    unit: AudioUnit,
    /// The unit has the address of this. Gone before the thread is waited for.
    heard: Option<Box<Heard>>,
    thread: Option<JoinHandle<()>>,
}

// SAFETY: a unit may be used on any thread, one after the other.
unsafe impl Send for Unit {}

struct Heard {
    unit: AudioUnit,
    room: Vec<f32>,
    /// To a thread that has the time to do more. This one must never wait, and sending does not.
    sender: Sender<Vec<f32>>,
}

/// The most frames that come at once.
const MOST: usize = 8192;

unsafe extern "C-unwind" fn hear_unit(
    heard: NonNull<c_void>,
    flags: NonNull<AudioUnitRenderActionFlags>,
    time: NonNull<AudioTimeStamp>,
    _: u32,
    count: u32,
    _: *mut AudioBufferList,
) -> i32 {
    // SAFETY: the first is the address of `Unit::heard`, and only this thread uses it. There is
    // room for as many frames as is said.
    unsafe {
        let heard = &mut *heard.cast::<Heard>().as_ptr();
        let count = count as usize;
        if count > heard.room.len() {
            return 0;
        }
        let mut buffers = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: (count * size_of::<f32>()) as u32,
                mData: heard.room.as_mut_ptr().cast(),
            }],
        };
        let (flags, buffers) = (flags.as_ptr(), NonNull::from(&mut buffers));
        let status = AudioUnitRender(heard.unit, flags, time, 1, count as u32, buffers);
        if status == 0 {
            let _ = heard.sender.send(heard.room[..count].to_vec());
        }
        0
    }
}

/// The unit also wants to play something.
unsafe extern "C-unwind" fn play_silence(
    _: NonNull<c_void>,
    flags: NonNull<AudioUnitRenderActionFlags>,
    _: NonNull<AudioTimeStamp>,
    _: u32,
    _: u32,
    buffers: *mut AudioBufferList,
) -> i32 {
    // SAFETY: there is one buffer, as the format has one channel, and it says how large it is.
    unsafe {
        if let Some(buffers) = buffers.as_mut()
            && buffers.mNumberBuffers > 0
            && !buffers.mBuffers[0].mData.is_null()
        {
            let buffer = &buffers.mBuffers[0];
            ptr::write_bytes(buffer.mData.cast::<u8>(), 0, buffer.mDataByteSize as usize);
        }
        *flags.as_ptr() |= AudioUnitRenderActionFlags::UnitRenderAction_OutputIsSilence;
    }
    0
}

impl Unit {
    fn open(
        chosen: Option<AudioObjectID>,
        auto_gain: bool,
        mut blocks: Blocks,
    ) -> Result<Self, Problem> {
        let mut wanted = AudioComponentDescription {
            componentType: kAudioUnitType_Output,
            componentSubType: kAudioUnitSubType_VoiceProcessingIO,
            componentManufacturer: kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        let mut unit: AudioUnit = ptr::null_mut();
        // SAFETY: the component is checked, and the unit belongs to the caller.
        unsafe {
            let component = AudioComponentFindNext(ptr::null_mut(), NonNull::from(&mut wanted));
            if component.is_null() {
                return Err(failed("no unit for calls"));
            }
            check(
                "a unit",
                AudioComponentInstanceNew(component, NonNull::from(&mut unit)),
            )?;
        }
        let (sender, sounds) = channel::<Vec<f32>>();
        // On failure, dropping it cleans up.
        let mut new = Self {
            unit,
            heard: Some(Box::new(Heard {
                unit,
                room: vec![0.0; MOST],
                sender,
            })),
            thread: None,
        };
        let thread = std::thread::Builder::new()
            .name("Microphone".into())
            .spawn(move || sounds.iter().for_each(|sound| blocks.push(&sound)));
        new.thread = Some(thread.map_err(failed)?);
        let heard = new.heard.as_deref().map_or(ptr::null(), ptr::from_ref);

        // Of the unit, 0 is the side of the speaker and 1 that of the microphone.
        let (all, input, output) = (
            kAudioUnitScope_Global,
            kAudioUnitScope_Input,
            kAudioUnitScope_Output,
        );
        let format = format(1);
        let callback = |call| AURenderCallbackStruct {
            inputProc: call,
            inputProcRefCon: heard.cast_mut().cast(),
        };
        new.set(kAudioOutputUnitProperty_EnableIO, input, 1, &1u32)?;
        if let Some(device) = chosen {
            new.set(kAudioOutputUnitProperty_CurrentDevice, all, 1, &device)?;
        }
        new.set(kAudioUnitProperty_StreamFormat, output, 1, &format)?;
        new.set(kAudioUnitProperty_StreamFormat, input, 0, &format)?;
        new.set(
            kAudioUnitProperty_MaximumFramesPerSlice,
            all,
            0,
            &(MOST as u32),
        )?;
        let calls = callback(Some(hear_unit));
        new.set(kAudioOutputUnitProperty_SetInputCallback, all, 0, &calls)?;
        let calls = callback(Some(play_silence));
        new.set(kAudioUnitProperty_SetRenderCallback, input, 0, &calls)?;
        let gain = u32::from(auto_gain);
        let _ = new.set(kAUVoiceIOProperty_VoiceProcessingEnableAGC, all, 0, &gain);
        // Other sound becomes softer, which is meant for calls outside of a browser. Since macOS 14
        // one can ask for less of it.
        let ducking = AUVoiceIOOtherAudioDuckingConfiguration {
            mEnableAdvancedDucking: 0,
            mDuckingLevel: AUVoiceIOOtherAudioDuckingLevel::Min,
        };
        let _ = new.set(
            kAUVoiceIOProperty_OtherAudioDuckingConfiguration,
            all,
            0,
            &ducking,
        );
        // SAFETY: it is set up.
        unsafe {
            check("setting up", AudioUnitInitialize(unit))?;
            check("starting", AudioOutputUnitStart(unit))?;
        }
        Ok(new)
    }

    fn set<T>(&self, name: u32, scope: u32, side: u32, value: &T) -> Result<(), Problem> {
        // SAFETY: the value is copied.
        let status = unsafe {
            let (data, size) = (ptr::from_ref(value).cast(), size_of::<T>() as u32);
            AudioUnitSetProperty(self.unit, name, scope, side, data, size)
        };
        check(&format!("property {name}"), status)
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        // SAFETY: after these, the unit does not call back any more.
        unsafe {
            AudioOutputUnitStop(self.unit);
            AudioUnitUninitialize(self.unit);
            AudioComponentInstanceDispose(self.unit);
        }
        // Without a sender, the thread ends.
        self.heard = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
