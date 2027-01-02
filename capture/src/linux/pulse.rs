//! Microphones and speakers through PulseAudio, or PipeWire, which speaks the same language.

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::cameras::thing;
use super::library;
use crate::sound::{BLOCK, Blocks, RATE};
use crate::{Device, Effects, Kind, OnEnd, Problem, Running};

type Object = *mut c_void;
type Told = unsafe extern "C" fn(Object, Object);
type AboutServer = unsafe extern "C" fn(Object, *const Server, Object);
type AboutDevice = unsafe extern "C" fn(Object, *const About, c_int, Object);

/// For the server to answer.
const TIMEOUT: Duration = Duration::from_secs(2);

const CONTEXT_READY: c_int = 4;
const STREAM_READY: c_int = 2;
const STREAM_FAILED: c_int = 3;
const OPERATION_RUNNING: c_int = 0;
/// Small pieces at once, and for a device that was chosen, no other in its place.
const ADJUST: c_int = 0x2000;
const STAY: c_int = 0x200;
/// Speakers, microphones, and which of them are the default.
const CHANGES: c_int = 0x1 | 0x2 | 0x80;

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

#[repr(C)]
struct Server {
    texts: [*const c_char; 4],
    format: Format,
    default_speaker: *const c_char,
    default_microphone: *const c_char,
}

/// The start of what the server tells of a speaker or a microphone. They only differ in which of
/// the other kind belongs to them.
#[repr(C)]
struct About {
    name: *const c_char,
    index: u32,
    label: *const c_char,
    format: Format,
    channels: [u32; 33],
    module: u32,
    volume: [u32; 33],
    is_mute: c_int,
    /// For microphones, of which speaker they repeat the sound.
    other: u32,
    other_name: *const c_char,
    latency: u64,
    driver: *const c_char,
    flags: c_int,
    properties: Object,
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
    pa_context_get_server_info(Object, AboutServer, Object) -> Object;
    pa_context_get_source_info_list(Object, AboutDevice, Object) -> Object;
    pa_context_get_sink_info_list(Object, AboutDevice, Object) -> Object;
    pa_context_set_subscribe_callback(Object, unsafe extern "C" fn(Object, c_int, u32, Object), Object);
    pa_context_subscribe(Object, c_int, *const c_void, Object) -> Object;
    pa_operation_get_state(Object) -> c_int;
    pa_operation_cancel(Object);
    pa_operation_unref(Object);
    pa_proplist_gets(Object, *const c_char) -> *const c_char;
    pa_stream_new(Object, *const c_char, *const Format, *const c_void) -> Object;
    pa_stream_unref(Object);
    pa_stream_connect_record(Object, *const c_char, *const Sizes, c_int) -> c_int;
    pa_stream_disconnect(Object) -> c_int;
    pa_stream_get_state(Object) -> c_int;
    pa_stream_set_state_callback(Object, Option<Told>, Object);
    pa_stream_set_read_callback(Object, Option<unsafe extern "C" fn(Object, usize, Object)>, Object);
    pa_stream_peek(Object, *mut *const c_void, *mut usize) -> c_int;
    pa_stream_drop(Object) -> c_int;
}

fn functions() -> Option<&'static Functions> {
    static FUNCTIONS: OnceLock<Option<Functions>> = OnceLock::new();
    FUNCTIONS
        // SAFETY: the library does nothing when it is loaded, and its interface is fixed.
        .get_or_init(|| unsafe { Functions::find(&[library::open(&["libpulse.so.0"])?]) })
        .as_ref()
}

/// Why something was not found through a server.
#[derive(Debug, PartialEq, Eq)]
pub enum Missing {
    Server,
    Device,
}

/// A connection to the server.
pub struct Connection {
    functions: &'static Functions,
    /// Has a thread that talks to the server. The others are only used under its lock.
    main: Object,
    context: Object,
}

// SAFETY: the library allows any thread to use them under the lock.
unsafe impl Send for Connection {}

impl Connection {
    fn new() -> Option<Self> {
        let functions = functions()?;
        let mut new = Self {
            functions,
            main: null_mut(),
            context: null_mut(),
        };
        // SAFETY: what is made is checked, and `drop` frees it. The thread runs only after `start`.
        unsafe {
            new.main = (functions.pa_threaded_mainloop_new)();
            if new.main.is_null() {
                return None;
            }
            let api = (functions.pa_threaded_mainloop_get_api)(new.main);
            new.context = (functions.pa_context_new)(api, c"Sanderling".as_ptr());
            if new.context.is_null()
                || (functions.pa_context_connect)(new.context, null(), 0, null()) < 0
                || (functions.pa_threaded_mainloop_start)(new.main) < 0
            {
                return None;
            }
            let state = || (functions.pa_context_get_state)(new.context);
            new.until(CONTEXT_READY, state).then_some(new)
        }
    }

    /// The thread's loop does nothing in the meantime.
    fn locked<T>(&self, action: impl FnOnce() -> T) -> T {
        // SAFETY: the loop exists. It is not locked twice, as no `action` calls this.
        unsafe { (self.functions.pa_threaded_mainloop_lock)(self.main) };
        let result = action();
        // SAFETY: as above.
        unsafe { (self.functions.pa_threaded_mainloop_unlock)(self.main) };
        result
    }

    /// Waits for a state. Those that follow it mean that something went wrong.
    fn until(&self, wanted: c_int, state: impl Fn() -> c_int) -> bool {
        let start = Instant::now();
        loop {
            let state = self.locked(&state);
            if state >= wanted || start.elapsed() > TIMEOUT {
                return state == wanted;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Asks the server for something, and waits until all of it is there. The library calls back
    /// only until then.
    fn ask(&self, question: impl FnOnce() -> Object) -> Option<()> {
        let operation = self.locked(question);
        if operation.is_null() {
            return None;
        }
        // SAFETY: the operation exists until this gives it back.
        unsafe {
            let functions = self.functions;
            let is_done = self.until(OPERATION_RUNNING + 1, || {
                (functions.pa_operation_get_state)(operation)
            });
            self.locked(|| {
                if !is_done {
                    (functions.pa_operation_cancel)(operation);
                }
                (functions.pa_operation_unref)(operation);
            });
            is_done.then_some(())
        }
    }

    /// All microphones and speakers, with how many channels they have.
    fn devices(&self) -> Option<Vec<(Device, u8)>> {
        let mut list = List {
            functions: self.functions,
            kind: Kind::Microphone,
            defaults: Default::default(),
            devices: Vec::new(),
        };
        let functions = self.functions;
        let list = &raw mut list;
        // SAFETY: the callbacks get the address of the list, which outlives them, and only they
        // use it while a question is open.
        unsafe {
            let context = self.context;
            self.ask(|| (functions.pa_context_get_server_info)(context, hear_server, list.cast()))?;
            self.ask(|| {
                (functions.pa_context_get_source_info_list)(context, hear_device, list.cast())
            })?;
            (*list).kind = Kind::Speaker;
            self.ask(|| {
                (functions.pa_context_get_sink_info_list)(context, hear_device, list.cast())
            })?;
            Some(std::mem::take(&mut (*list).devices))
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let functions = self.functions;
        if self.main.is_null() {
            return;
        }
        // SAFETY: once the thread has stopped, nobody else uses them. Stopping one that never
        // started does nothing.
        unsafe {
            (functions.pa_threaded_mainloop_stop)(self.main);
            if !self.context.is_null() {
                (functions.pa_context_disconnect)(self.context);
                (functions.pa_context_unref)(self.context);
            }
            (functions.pa_threaded_mainloop_free)(self.main);
        }
    }
}

struct List {
    functions: &'static Functions,
    /// Of those that come now.
    kind: Kind,
    defaults: [String; 2],
    devices: Vec<(Device, u8)>,
}

/// Safety: `text` must be null or a string.
unsafe fn copy(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: see above.
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

unsafe extern "C" fn hear_server(_: Object, server: *const Server, list: Object) {
    // SAFETY: the list is that of `devices`, and the texts are there for as long as this runs.
    unsafe {
        if let Some(server) = server.as_ref() {
            let list = &mut *list.cast::<List>();
            list.defaults = [
                copy(server.default_microphone),
                copy(server.default_speaker),
            ];
        }
    }
}

unsafe extern "C" fn hear_device(_: Object, about: *const About, end: c_int, list: Object) {
    // SAFETY: as above.
    unsafe {
        let Some(about) = about.as_ref().filter(|_| end == 0) else {
            return;
        };
        let list = &mut *list.cast::<List>();
        // For each speaker there is a microphone that repeats what it plays. That is nobody's
        // voice, and nothing that a page may listen to.
        if list.kind == Kind::Microphone && about.other != u32::MAX {
            return;
        }
        let id = copy(about.name);
        let property = |name: &CStr| {
            copy((list.functions.pa_proplist_gets)(
                about.properties,
                name.as_ptr(),
            ))
        };
        let path = property(c"sysfs.path");
        let group = if path.is_empty() {
            // Wireless ones have an address instead.
            property(c"device.string")
        } else {
            thing(
                Path::new("/sys")
                    .join(path.trim_start_matches('/'))
                    .as_path(),
            )
        };
        let default = &list.defaults[usize::from(list.kind == Kind::Speaker)];
        let device = Device {
            is_default: id == *default,
            id,
            kind: list.kind,
            label: copy(about.label),
            group,
        };
        list.devices.push((device, about.format.channels));
    }
}

/// None if there is no server.
pub fn devices() -> Option<Vec<Device>> {
    let devices = Connection::new()?.devices()?;
    Some(devices.into_iter().map(|(device, _)| device).collect())
}

pub struct Changes {
    // Goes first, as its thread calls the other.
    _connection: Connection,
    _on_change: Box<Box<dyn Fn() + Send + Sync>>,
}

pub fn changes(on_change: Box<dyn Fn() + Send + Sync>) -> Option<Changes> {
    unsafe extern "C" fn hear(_: Object, _: c_int, _: u32, on_change: Object) {
        // SAFETY: it is the address of the function below.
        unsafe { (*on_change.cast::<Box<dyn Fn() + Send + Sync>>())() };
    }
    let connection = Connection::new()?;
    let on_change = Box::new(on_change);
    let functions = connection.functions;
    // SAFETY: the function lives until the connection is gone.
    unsafe {
        let data = (&raw const *on_change).cast_mut().cast();
        connection.locked(|| {
            (functions.pa_context_set_subscribe_callback)(connection.context, hear, data)
        });
        connection.ask(|| {
            (functions.pa_context_subscribe)(connection.context, CHANGES, null(), null_mut())
        })?;
    }
    Some(Changes {
        _connection: connection,
        _on_change: on_change,
    })
}

/// A microphone that is there and not open yet.
pub struct Found {
    connection: Connection,
    name: CString,
    channels: u8,
    is_chosen: bool,
}

pub fn open(id: Option<&str>) -> Result<Found, Missing> {
    let connection = Connection::new().ok_or(Missing::Server)?;
    let devices = connection.devices().ok_or(Missing::Server)?;
    // The server's default may be one of those that repeat a speaker, if there is no other.
    let microphones = || {
        devices
            .iter()
            .filter(|(device, _)| device.kind == Kind::Microphone)
    };
    let found = match id {
        Some(id) => microphones().find(|(device, _)| device.id == id),
        None => microphones()
            .find(|(device, _)| device.is_default)
            .or_else(|| microphones().next()),
    };
    let (device, channels) = found.ok_or(Missing::Device)?;
    Ok(Found {
        name: CString::new(&*device.id).map_err(|_| Missing::Device)?,
        channels: *channels,
        is_chosen: id.is_some(),
        connection,
    })
}

struct Microphone {
    // Its thread has stopped before the stream and what it calls are gone.
    connection: Connection,
    stream: Object,
    heard: Box<Heard>,
}

// SAFETY: see `Connection`. What is called is `Send`.
unsafe impl Send for Microphone {}

/// Only for the thread of the connection.
struct Heard {
    functions: &'static Functions,
    blocks: Blocks,
    on_end: Cell<Option<OnEnd>>,
}

impl Found {
    pub fn start(
        self,
        effects: Effects,
        start: impl FnOnce(u16, Effects) -> Blocks,
        on_end: OnEnd,
    ) -> Result<Running, Problem> {
        // Voices are in the middle, and cleaning them takes half as long like this.
        let channels = if effects == Effects::NONE {
            self.channels.clamp(1, 2)
        } else {
            1
        };
        let functions = self.connection.functions;
        let mut microphone = Microphone {
            connection: self.connection,
            stream: null_mut(),
            heard: Box::new(Heard {
                functions,
                blocks: start(channels.into(), effects),
                on_end: Cell::new(None),
            }),
        };
        // `f32` in the order of bytes that this processor has.
        let kind = if cfg!(target_endian = "little") { 5 } else { 6 };
        let format = Format {
            kind,
            rate: RATE,
            channels,
        };
        let sizes = Sizes {
            most: u32::MAX,
            target: u32::MAX,
            before_start: u32::MAX,
            request: u32::MAX,
            fragment: (BLOCK * usize::from(channels) * size_of::<f32>()) as u32,
        };
        let flags = if self.is_chosen {
            ADJUST | STAY
        } else {
            ADJUST
        };
        let context = microphone.connection.context;
        let data: Object = (&raw mut *microphone.heard).cast();
        // SAFETY: the context is connected, what is pointed to is copied, and what is called gets
        // the address of `heard`, which lives until the thread has stopped.
        let stream = microphone.connection.locked(|| unsafe {
            let name = c"Microphone".as_ptr();
            let stream = (functions.pa_stream_new)(context, name, &format, null());
            if !stream.is_null() {
                (functions.pa_stream_set_read_callback)(stream, Some(hear_sound), data);
                (functions.pa_stream_connect_record)(stream, self.name.as_ptr(), &sizes, flags);
            }
            stream
        });
        if stream.is_null() {
            return Err(crate::failed("no stream"));
        }
        microphone.stream = stream;
        // SAFETY: the stream exists.
        let state = || unsafe { (functions.pa_stream_get_state)(stream) };
        if !microphone.connection.until(STREAM_READY, state) {
            return Err(crate::failed("the microphone does not start"));
        }
        // SAFETY: as above, and nobody else uses `heard` under the lock.
        let is_over = microphone.connection.locked(|| unsafe {
            (*data.cast::<Heard>()).on_end.set(Some(on_end));
            (functions.pa_stream_set_state_callback)(stream, Some(hear_state), data);
            (functions.pa_stream_get_state)(stream) >= STREAM_FAILED
        });
        if is_over {
            return Err(Problem::NotFound);
        }
        Ok(Box::new(microphone))
    }
}

unsafe extern "C" fn hear_sound(stream: Object, _: usize, heard: Object) {
    // SAFETY: the address is that of `heard` above, and only this thread uses the blocks. The
    // data are there until `drop`.
    unsafe {
        let heard = heard.cast::<Heard>();
        let functions = (*heard).functions;
        loop {
            let (mut data, mut length) = (null(), 0);
            if (functions.pa_stream_peek)(stream, &mut data, &mut length) < 0 || length == 0 {
                return;
            }
            let count = length / size_of::<f32>();
            // There may be a hole where sound was lost. The time of the next shows that.
            if !data.is_null() && data.cast::<f32>().is_aligned() {
                (*heard)
                    .blocks
                    .push(std::slice::from_raw_parts(data.cast(), count));
            }
            (functions.pa_stream_drop)(stream);
        }
    }
}

unsafe extern "C" fn hear_state(stream: Object, heard: Object) {
    // SAFETY: as above.
    unsafe {
        let heard = heard.cast::<Heard>();
        if ((*heard).functions.pa_stream_get_state)(stream) >= STREAM_FAILED
            && let Some(on_end) = (*heard).on_end.take()
        {
            on_end(Problem::NotFound);
        }
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        let functions = self.connection.functions;
        if self.stream.is_null() {
            return;
        }
        // SAFETY: the thread does nothing under the lock, and afterwards it does not call back.
        self.connection.locked(|| unsafe {
            (functions.pa_stream_set_read_callback)(self.stream, None, null_mut());
            (functions.pa_stream_set_state_callback)(self.stream, None, null_mut());
            (functions.pa_stream_disconnect)(self.stream);
            (functions.pa_stream_unref)(self.stream);
        });
        // The server has to hear of it before the connection goes, which it does.
        self.heard.on_end.take();
    }
}
