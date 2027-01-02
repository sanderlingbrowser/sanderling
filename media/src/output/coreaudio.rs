//! Sound through the default device of macOS, or one that is chosen. The system's output unit for the
//! default one goes along when the user picks another one.

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use objc2_audio_toolbox::*;
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::CFString;

use super::{BUFFER, Lost, Output};

type Frame = [f32; 2];

/// What waits to be heard. One thread writes and the system's own thread reads, without locks,
/// as that one must never wait.
struct Ring {
    frames: Box<[UnsafeCell<Frame>]>,
    /// How many have been read and written in all, which may start again at zero.
    read: AtomicUsize,
    written: AtomicUsize,
    /// How often the system has asked for sound.
    rounds: AtomicUsize,
    /// Gives only silence until this is set.
    playing: AtomicBool,
    rate: u32,
    made: Instant,
    /// When the system last asked, in microseconds since `made`, and for how long a time.
    asked: AtomicU64,
    length: AtomicU64,
    /// Whether it asks at the speed of the sound. Some devices take a few rounds at once and only
    /// begin later.
    steady: AtomicBool,
}

// SAFETY: each frame is only used by the thread whose turn it is, as the two counts tell.
unsafe impl Sync for Ring {}

impl Ring {
    fn new(size: usize, rate: u32) -> Self {
        Self {
            // Counts can only wrap if the size is a power of two.
            frames: (0..size.next_power_of_two()).map(|_| UnsafeCell::new([0.0; 2])).collect(),
            read: AtomicUsize::new(0),
            written: AtomicUsize::new(0),
            rounds: AtomicUsize::new(0),
            playing: AtomicBool::new(false),
            rate,
            made: Instant::now(),
            asked: AtomicU64::new(0),
            length: AtomicU64::new(0),
            steady: AtomicBool::new(false),
        }
    }

    fn time(&self) -> u64 {
        self.made.elapsed().as_micros() as u64
    }

    /// How much of what was taken last has been played since.
    fn played(&self) -> Duration {
        let since = self.time().saturating_sub(self.asked.load(Ordering::Relaxed));
        Duration::from_micros(since.min(self.length.load(Ordering::Relaxed)))
    }

    fn waiting(&self) -> usize {
        self.written.load(Ordering::Acquire).wrapping_sub(self.read.load(Ordering::Acquire))
    }

    /// Only for the thread that writes. What does not fit is dropped.
    fn write(&self, frames: &[Frame]) {
        let start = self.written.load(Ordering::Relaxed);
        let count = frames.len().min(self.frames.len() - self.waiting());
        for (at, frame) in frames[..count].iter().enumerate() {
            let place = &self.frames[start.wrapping_add(at) % self.frames.len()];
            // SAFETY: the reader comes here only after the count below.
            unsafe { *place.get() = *frame };
        }
        self.written.store(start.wrapping_add(count), Ordering::Release);
    }

    /// Only for the thread that reads. Silence takes the place of what is not there.
    fn read(&self, frames: &mut [Frame]) {
        let (now, length) = (self.time(), self.length.load(Ordering::Relaxed));
        if length > 0 && now.saturating_sub(self.asked.load(Ordering::Relaxed)) >= length / 2 {
            self.steady.store(true, Ordering::Relaxed);
        }
        self.asked.store(now, Ordering::Relaxed);
        let length = frames.len() as u64 * 1_000_000 / u64::from(self.rate);
        self.length.store(length, Ordering::Relaxed);
        self.rounds.fetch_add(1, Ordering::Relaxed);
        if !self.playing.load(Ordering::Acquire) {
            frames.fill([0.0; 2]);
            return;
        }
        let start = self.read.load(Ordering::Relaxed);
        let count = frames.len().min(self.waiting());
        let (heard, silent) = frames.split_at_mut(count);
        for (at, frame) in heard.iter_mut().enumerate() {
            let place = &self.frames[start.wrapping_add(at) % self.frames.len()];
            // SAFETY: the writer comes here only after the count below.
            *frame = unsafe { *place.get() };
        }
        silent.fill([0.0; 2]);
        self.read.store(start.wrapping_add(count), Ordering::Release);
    }

    /// Only while nobody reads.
    fn clear(&self) {
        self.read.store(self.written.load(Ordering::Relaxed), Ordering::Release);
    }
}

/// A device that has not begun by then is not waited for.
const LONGEST_START: Duration = Duration::from_secs(2);

pub struct Device {
    unit: AudioUnit,
    /// The unit has the address of this, so it lives until the unit is gone.
    ring: Box<Ring>,
    size: usize,
    rate: u32,
    running: bool,
    latency: Duration,
    checked: Instant,
    /// Since when the system asks for nothing, and how often it had asked by then.
    asked: (Instant, usize),
}

/// Is called on the system's thread for sound. It must neither wait nor panic.
unsafe extern "C-unwind" fn render(
    ring: NonNull<c_void>,
    _: NonNull<AudioUnitRenderActionFlags>,
    _: NonNull<AudioTimeStamp>,
    _: u32,
    count: u32,
    buffers: *mut AudioBufferList,
) -> i32 {
    // SAFETY: the first is the address that `open` gave. There is one buffer, as the channels
    // are interleaved, and it says how large it is.
    unsafe {
        if let Some(buffers) = buffers.as_mut()
            && buffers.mNumberBuffers > 0
        {
            let buffer = &buffers.mBuffers[0];
            let count = (count as usize).min(buffer.mDataByteSize as usize / size_of::<Frame>());
            if !buffer.mData.is_null() {
                let frames = std::slice::from_raw_parts_mut(buffer.mData.cast::<Frame>(), count);
                ring.cast::<Ring>().as_ref().read(frames);
            }
        }
    }
    0
}

pub fn open(rate: u32, speaker: Option<&str>) -> Option<Device> {
    let speaker = match speaker {
        Some(id) => Some(find(id)?),
        None => None,
    };
    let mut wanted = AudioComponentDescription {
        componentType: kAudioUnitType_Output,
        componentSubType: match speaker {
            Some(_) => kAudioUnitSubType_HALOutput,
            None => kAudioUnitSubType_DefaultOutput,
        },
        componentManufacturer: kAudioUnitManufacturer_Apple,
        componentFlags: 0,
        componentFlagsMask: 0,
    };
    let mut unit: AudioUnit = ptr::null_mut();
    // SAFETY: the component is checked, and the unit belongs to the caller.
    unsafe {
        let component = AudioComponentFindNext(ptr::null_mut(), NonNull::from(&mut wanted));
        if component.is_null()
            || AudioComponentInstanceNew(component, NonNull::from(&mut unit)) != 0
            || unit.is_null()
        {
            return None;
        }
    }
    let size = (BUFFER.as_secs_f64() * f64::from(rate)) as usize;
    let mut device = Device {
        unit,
        ring: Box::new(Ring::new(size, rate)),
        size,
        rate,
        running: false,
        latency: Duration::ZERO,
        checked: Instant::now(),
        asked: (Instant::now(), 0),
    };
    let format = AudioStreamBasicDescription {
        mSampleRate: rate.into(),
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: 8,
        mFramesPerPacket: 1,
        mBytesPerFrame: 8,
        mChannelsPerFrame: 2,
        mBitsPerChannel: 32,
        mReserved: 0,
    };
    let callback = AURenderCallbackStruct {
        inputProc: Some(render),
        inputProcRefCon: ptr::from_ref(&*device.ring).cast_mut().cast(),
    };
    let set = speaker.is_none_or(|speaker| device.choose(speaker))
        && device.set(kAudioUnitProperty_StreamFormat, &format)
        && device.set(kAudioUnitProperty_SetRenderCallback, &callback)
        // SAFETY: it is set up. This fails if there is no device.
        && unsafe { AudioUnitInitialize(device.unit) } == 0;
    // On failure, dropping it cleans up.
    if !set {
        return None;
    }
    // Some devices take half a second to begin. Whoever opens one does that before a clock runs.
    device.run();
    let begin = Instant::now();
    while !device.ring.steady.load(Ordering::Relaxed) && begin.elapsed() < LONGEST_START {
        std::thread::sleep(Duration::from_millis(2));
    }
    device.latency = device.latency();
    Some(device)
}

/// Reads a property that is a single number or a list. Returns how much of it was filled.
fn property<T>(object: AudioObjectID, name: u32, scope: u32, value: &mut T) -> usize {
    let mut address = AudioObjectPropertyAddress {
        mSelector: name,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut size = size_of::<T>() as u32;
    // SAFETY: there is room for as many bytes as is said.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&mut address),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(value).cast(),
        )
    };
    if status == 0 { size as usize } else { 0 }
}

/// The device that the system has under this name now.
fn find(id: &str) -> Option<AudioObjectID> {
    let id = CFString::from_str(id);
    let id: *const CFString = &*id;
    let mut address = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyTranslateUIDToDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let (mut device, mut size) = (0 as AudioObjectID, size_of::<AudioObjectID>() as u32);
    // SAFETY: it reads the address of the string, which lives until the end, and there is room for
    // the number.
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject as AudioObjectID,
            NonNull::from(&mut address),
            size_of_val(&id) as u32,
            ptr::from_ref(&id).cast(),
            NonNull::from(&mut size),
            NonNull::from(&mut device).cast(),
        )
    };
    (status == 0 && device != kAudioObjectUnknown).then_some(device)
}

impl Device {
    /// Plays through this device. Only for the unit that is not for the default one.
    fn choose(&self, speaker: AudioObjectID) -> bool {
        // SAFETY: the number is copied.
        let status = unsafe {
            AudioUnitSetProperty(
                self.unit,
                kAudioOutputUnitProperty_CurrentDevice,
                kAudioUnitScope_Global,
                0,
                ptr::from_ref(&speaker).cast(),
                size_of::<AudioObjectID>() as u32,
            )
        };
        status == 0
    }

    /// Sets what comes into the unit.
    fn set<T>(&self, name: AudioUnitPropertyID, value: &T) -> bool {
        // SAFETY: the value is copied.
        let status = unsafe {
            AudioUnitSetProperty(
                self.unit,
                name,
                kAudioUnitScope_Input,
                0,
                ptr::from_ref(value).cast(),
                size_of::<T>() as u32,
            )
        };
        status == 0
    }

    /// How long it takes from the unit to the ear. It is a lot for wireless headphones.
    fn latency(&self) -> Duration {
        let (mut device, mut size) = (0 as AudioObjectID, size_of::<AudioObjectID>() as u32);
        // SAFETY: there is room for the number.
        let status = unsafe {
            AudioUnitGetProperty(
                self.unit,
                kAudioOutputUnitProperty_CurrentDevice,
                kAudioUnitScope_Global,
                0,
                NonNull::from(&mut device).cast(),
                NonNull::from(&mut size),
            )
        };
        let mut rate = 0f64;
        property(
            device,
            kAudioDevicePropertyNominalSampleRate,
            kAudioObjectPropertyScopeGlobal,
            &mut rate,
        );
        if status != 0 || rate < 1000.0 {
            return Duration::from_millis(10);
        }
        let number = |object, name| {
            let mut value = 0u32;
            property(object, name, kAudioObjectPropertyScopeOutput, &mut value);
            value
        };
        let mut frames = [
            kAudioDevicePropertyLatency,
            kAudioDevicePropertySafetyOffset,
            kAudioDevicePropertyBufferFrameSize,
        ]
        .map(|name| u64::from(number(device, name)))
        .iter()
        .sum::<u64>();
        let mut streams = [0 as AudioObjectID; 16];
        let scope = kAudioObjectPropertyScopeOutput;
        if property(device, kAudioDevicePropertyStreams, scope, &mut streams) >= 4 {
            let mut value = 0u32;
            let scope = kAudioObjectPropertyScopeGlobal;
            property(streams[0], kAudioStreamPropertyLatency, scope, &mut value);
            frames += u64::from(value);
        }
        Duration::from_secs_f64((frames as f64 / rate).min(2.0))
    }

    /// Lets the system ask for sound.
    fn run(&mut self) {
        if !self.running {
            // SAFETY: no preconditions. If it fails, `room` sees that later.
            unsafe { AudioOutputUnitStart(self.unit) };
            self.running = true;
            self.asked.0 = Instant::now();
        }
    }

    /// Whether the system has stopped asking for sound although it should, for example because
    /// the last device is gone.
    fn is_stuck(&mut self) -> bool {
        let rounds = self.ring.rounds.load(Ordering::Relaxed);
        if !self.running || rounds != self.asked.1 {
            self.asked = (Instant::now(), rounds);
        }
        self.asked.0.elapsed() > Duration::from_secs(3)
    }
}

impl Output for Device {
    fn room(&mut self) -> Result<usize, Lost> {
        if self.is_stuck() {
            return Err(Lost);
        }
        if self.checked.elapsed() > Duration::from_secs(1) {
            self.checked = Instant::now();
            self.latency = self.latency();
        }
        Ok(self.size.saturating_sub(self.ring.waiting()))
    }

    fn write(&mut self, frames: &[Frame]) -> Result<(), Lost> {
        self.ring.write(frames);
        Ok(())
    }

    fn delay(&mut self) -> Duration {
        let waiting = self.ring.waiting() as f64 / f64::from(self.rate);
        // The latency has the whole of what the system took last, so that this goes down evenly
        // and not in steps.
        Duration::from_secs_f64(waiting) + self.latency.saturating_sub(self.ring.played())
    }

    fn start(&mut self) {
        self.ring.playing.store(true, Ordering::Release);
        self.run();
    }

    fn stop(&mut self) {
        // SAFETY: no preconditions. After it, `render` is not called any more.
        unsafe { AudioOutputUnitStop(self.unit) };
        self.running = false;
        self.ring.playing.store(false, Ordering::Release);
    }

    fn clear(&mut self) {
        // As on Windows, this only works while it is stopped.
        if !self.ring.playing.load(Ordering::Relaxed) {
            self.ring.clear();
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: after these, the unit does not use the ring any more.
        unsafe {
            AudioOutputUnitStop(self.unit);
            AudioUnitUninitialize(self.unit);
            AudioComponentInstanceDispose(self.unit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring() {
        let ring = Ring::new(5, 48_000);
        ring.playing.store(true, Ordering::Relaxed);
        // Counts go past the largest number.
        ring.read.store(usize::MAX - 2, Ordering::Relaxed);
        ring.written.store(usize::MAX - 2, Ordering::Relaxed);
        let mut heard = [[9.0; 2]; 4];
        for round in 0..5 {
            let frames: Vec<Frame> = (0..3).map(|at| [(round * 3 + at) as f32; 2]).collect();
            ring.write(&frames);
            assert_eq!(ring.waiting(), 3);
            ring.read(&mut heard);
            assert_eq!(heard[..3], frames);
            assert_eq!(heard[3], [0.0; 2]);
        }
        ring.write(&[[1.0; 2]; 20]);
        assert_eq!(ring.waiting(), 8);
        ring.clear();
        assert_eq!(ring.waiting(), 0);
    }
}
