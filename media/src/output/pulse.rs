//! Sound through PulseAudio, or PipeWire, which speaks the same language. The server moves the
//! sound when the user picks another device.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::{BUFFER, Lost, Output};
use crate::library;

type Object = *mut c_void;

/// For the server to answer.
const TIMEOUT: Duration = Duration::from_secs(2);
const FRAME: usize = size_of::<[f32; 2]>();

const CONTEXT_READY: c_int = 4;
const STREAM_READY: c_int = 2;
/// It waits, tells how much it has played, and keeps no more than asked for.
const FLAGS: c_int = 0x1 | 0x2 | 0x8 | 0x2000;

#[repr(C)]
struct Format {
    kind: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct Sizes {
    most: u32,
    target: u32,
    before_start: u32,
    request: u32,
    fragment: u32,
}

library::functions! {
    pa_threaded_mainloop_new() -> Object;
    pa_threaded_mainloop_free(Object);
    pa_threaded_mainloop_start(Object) -> c_int;
    pa_threaded_mainloop_stop(Object);
    pa_threaded_mainloop_lock(Object);
    pa_threaded_mainloop_unlock(Object);
    pa_threaded_mainloop_get_api(Object) -> Object;
    pa_context_new(Object, *const c_char) -> Object;
    pa_context_connect(Object, *const c_char, c_int, *const c_void) -> c_int;
    pa_context_disconnect(Object);
    pa_context_unref(Object);
    pa_context_get_state(Object) -> c_int;
    pa_stream_new(Object, *const c_char, *const Format, *const c_void) -> Object;
    pa_stream_unref(Object);
    pa_stream_connect_playback(Object, *const c_char, *const Sizes, c_int, *const c_void, Object) -> c_int;
    pa_stream_disconnect(Object) -> c_int;
    pa_stream_get_state(Object) -> c_int;
    pa_stream_writable_size(Object) -> usize;
    pa_stream_write(Object, *const c_void, usize, *const c_void, i64, c_int) -> c_int;
    pa_stream_get_latency(Object, *mut u64, *mut c_int) -> c_int;
    pa_stream_cork(Object, c_int, *const c_void, Object) -> Object;
    pa_stream_flush(Object, *const c_void, Object) -> Object;
    pa_operation_unref(Object);
}

fn functions() -> Option<&'static Functions> {
    static FUNCTIONS: OnceLock<Option<Functions>> = OnceLock::new();
    FUNCTIONS
        // SAFETY: the library does nothing when it is loaded, and its interface is fixed.
        .get_or_init(|| unsafe { Functions::find(&[library::open(&["libpulse.so.0"])?]) })
        .as_ref()
}

pub struct Device {
    functions: &'static Functions,
    /// Has a thread that talks to the server. The others are only used under its lock.
    main: Object,
    context: Object,
    stream: Object,
    rate: u32,
    size: usize,
}

/// Why there is no sound through a server.
pub enum Missing {
    Server,
    /// There is one, but it does not play anything.
    Device,
}

pub fn open(rate: u32, device: Option<&str>) -> Result<Device, Missing> {
    let speaker = device.map(CString::new).transpose().map_err(|_| Missing::Device)?;
    let functions = functions().ok_or(Missing::Server)?;
    let size = (BUFFER.as_secs_f64() * f64::from(rate)) as usize;
    let mut device =
        Device { functions, main: null_mut(), context: null_mut(), stream: null_mut(), rate, size };
    // SAFETY: what is made is checked, and `drop` frees it. The thread runs only after `start`.
    unsafe {
        device.main = (functions.pa_threaded_mainloop_new)();
        if device.main.is_null() {
            return Err(Missing::Server);
        }
        let api = (functions.pa_threaded_mainloop_get_api)(device.main);
        device.context = (functions.pa_context_new)(api, c"Sanderling".as_ptr());
        if device.context.is_null()
            || (functions.pa_context_connect)(device.context, null(), 0, null()) < 0
            || (functions.pa_threaded_mainloop_start)(device.main) < 0
        {
            return Err(Missing::Server);
        }
        device
            .until(CONTEXT_READY, |device| (functions.pa_context_get_state)(device.context))
            .ok_or(Missing::Server)?;
        device
            .locked(|device| device.connect(c"Playback", speaker.as_deref()))
            .and_then(|()| {
                device.until(STREAM_READY, |device| (functions.pa_stream_get_state)(device.stream))
            })
            .ok_or(Missing::Device)?;
    }
    Ok(device)
}

impl Device {
    /// The thread's loop does nothing in the meantime.
    fn locked<T>(&mut self, action: impl FnOnce(&mut Self) -> T) -> T {
        // SAFETY: the loop exists. It is not locked twice, as no `action` calls this.
        unsafe { (self.functions.pa_threaded_mainloop_lock)(self.main) };
        let result = action(self);
        // SAFETY: as above.
        unsafe { (self.functions.pa_threaded_mainloop_unlock)(self.main) };
        result
    }

    /// Waits for a state. Those that follow it mean that something went wrong.
    fn until(&mut self, wanted: c_int, state: impl Fn(&Self) -> c_int) -> Option<()> {
        let start = Instant::now();
        loop {
            let state = self.locked(|device| state(device));
            if state == wanted {
                return Some(());
            }
            if state > wanted || start.elapsed() > TIMEOUT {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Only under the lock.
    fn connect(&mut self, name: &CStr, speaker: Option<&CStr>) -> Option<()> {
        // Two channels of `f32`, in the order of bytes that this processor has.
        let kind = if cfg!(target_endian = "little") { 5 } else { 6 };
        let format = Format { kind, rate: self.rate, channels: 2 };
        let sizes = Sizes {
            most: u32::MAX,
            target: (self.size * FRAME) as u32,
            // Plays whatever there is.
            before_start: 0,
            request: u32::MAX,
            fragment: u32::MAX,
        };
        // SAFETY: the context is connected, and what is pointed to is copied.
        unsafe {
            let functions = self.functions;
            self.stream = (functions.pa_stream_new)(self.context, name.as_ptr(), &format, null());
            (!self.stream.is_null()
                && (functions.pa_stream_connect_playback)(
                    self.stream,
                    speaker.map_or(null(), CStr::as_ptr),
                    &sizes,
                    FLAGS,
                    null(),
                    null_mut(),
                ) >= 0)
                .then_some(())
        }
    }

    /// Only under the lock.
    fn writable(&self) -> Result<usize, Lost> {
        // SAFETY: the stream exists.
        unsafe {
            if (self.functions.pa_stream_get_state)(self.stream) != STREAM_READY {
                return Err(Lost);
            }
            match (self.functions.pa_stream_writable_size)(self.stream) {
                usize::MAX => Err(Lost),
                // More than the buffer has room for after it ran empty.
                bytes => Ok((bytes / FRAME).min(self.size)),
            }
        }
    }

    fn ask(&mut self, action: impl FnOnce(&Functions, Object) -> Object) {
        self.locked(|device| {
            let operation = action(device.functions, device.stream);
            if !operation.is_null() {
                // SAFETY: it goes on without this reference.
                unsafe { (device.functions.pa_operation_unref)(operation) };
            }
        });
    }
}

impl Output for Device {
    fn room(&mut self) -> Result<usize, Lost> {
        self.locked(|device| device.writable())
    }

    fn write(&mut self, frames: &[[f32; 2]]) -> Result<(), Lost> {
        self.locked(|device| {
            // SAFETY: the frames are copied, as no function to free them is given.
            let result = unsafe {
                let data = frames.as_ptr().cast();
                (device.functions.pa_stream_write)(device.stream, data, size_of_val(frames), null(), 0, 0)
            };
            if result < 0 { Err(Lost) } else { Ok(()) }
        })
    }

    fn delay(&mut self) -> Duration {
        self.locked(|device| {
            let (mut time, mut negative) = (0, 0);
            // SAFETY: the stream exists.
            let result = unsafe {
                (device.functions.pa_stream_get_latency)(device.stream, &mut time, &mut negative)
            };
            if result >= 0 {
                return Duration::from_micros(if negative == 0 { time } else { 0 });
            }
            // The server has not said yet how long it takes.
            let waiting = device.size - device.writable().unwrap_or(device.size);
            Duration::from_secs_f64(waiting as f64 / f64::from(device.rate))
        })
    }

    fn start(&mut self) {
        // SAFETY: the stream exists, here and below.
        self.ask(|functions, stream| unsafe { (functions.pa_stream_cork)(stream, 0, null(), null_mut()) });
    }

    fn stop(&mut self) {
        self.ask(|functions, stream| unsafe { (functions.pa_stream_cork)(stream, 1, null(), null_mut()) });
    }

    fn clear(&mut self) {
        self.ask(|functions, stream| unsafe { (functions.pa_stream_flush)(stream, null(), null_mut()) });
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        let functions = self.functions;
        if self.main.is_null() {
            return;
        }
        // SAFETY: once the thread has stopped, nobody else uses them. Stopping one that never
        // started does nothing.
        unsafe {
            (functions.pa_threaded_mainloop_stop)(self.main);
            if !self.stream.is_null() {
                (functions.pa_stream_disconnect)(self.stream);
                (functions.pa_stream_unref)(self.stream);
            }
            if !self.context.is_null() {
                (functions.pa_context_disconnect)(self.context);
                (functions.pa_context_unref)(self.context);
            }
            (functions.pa_threaded_mainloop_free)(self.main);
        }
    }
}
