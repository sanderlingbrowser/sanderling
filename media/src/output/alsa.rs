//! Sound through ALSA, for Linux without a sound server.

use std::ffi::{CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::time::Duration;

use super::{BUFFER, Lost, Output};
use crate::library;

type Object = *mut c_void;

const PREPARED: c_int = 2;
const PAUSED: c_int = 6;

library::functions! {
    snd_lib_error_set_handler(Option<extern "C" fn()>) -> c_int;
    snd_pcm_open(*mut Object, *const c_char, c_int, c_int) -> c_int;
    snd_pcm_close(Object) -> c_int;
    snd_pcm_set_params(Object, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int;
    snd_pcm_avail_update(Object) -> c_long;
    snd_pcm_writei(Object, *const c_void, c_ulong) -> c_long;
    snd_pcm_recover(Object, c_int, c_int) -> c_int;
    snd_pcm_delay(Object, *mut c_long) -> c_int;
    snd_pcm_state(Object) -> c_int;
    snd_pcm_start(Object) -> c_int;
    snd_pcm_pause(Object, c_int) -> c_int;
    snd_pcm_drop(Object) -> c_int;
    snd_pcm_prepare(Object) -> c_int;
}

/// ALSA writes to the terminal otherwise. It passes arguments, which are not looked at.
extern "C" fn ignore() {}

fn functions() -> Option<&'static Functions> {
    static FUNCTIONS: OnceLock<Option<Functions>> = OnceLock::new();
    FUNCTIONS
        // SAFETY: the library does nothing when it is loaded, and its interface is fixed. The
        // caller removes the arguments, so a function may ignore them.
        .get_or_init(|| unsafe {
            let functions = Functions::find(&[library::open(&["libasound.so.2"])?])?;
            (functions.snd_lib_error_set_handler)(Some(ignore));
            Some(functions)
        })
        .as_ref()
}

pub struct Device {
    functions: &'static Functions,
    pcm: Object,
    rate: u32,
    size: usize,
    running: bool,
}

pub fn open(rate: u32, device: Option<&str>) -> Option<Device> {
    let functions = functions()?;
    let name = CString::new(device.unwrap_or("default")).ok()?;
    let mut pcm = null_mut();
    // SAFETY: `drop` closes it. The numbers are: playing, without waiting, `f32`, interleaved,
    // two channels, and that ALSA may change the rate.
    unsafe {
        if (functions.snd_pcm_open)(&mut pcm, name.as_ptr(), 0, 1) < 0 {
            return None;
        }
        let mut device = Device { functions, pcm, rate, size: 0, running: false };
        let format = if cfg!(target_endian = "little") { 14 } else { 15 };
        let latency = BUFFER.as_micros() as c_uint;
        if (functions.snd_pcm_set_params)(pcm, format, 3, 2, rate, 1, latency) < 0 {
            return None;
        }
        device.size = usize::try_from((functions.snd_pcm_avail_update)(pcm)).ok()?;
        Some(device)
    }
}

impl Device {
    /// After sound came too late, or the computer slept.
    fn recover(&mut self, error: c_long) -> Result<(), Lost> {
        // SAFETY: the device is open, here and below.
        let result = unsafe { (self.functions.snd_pcm_recover)(self.pcm, error as c_int, 1) };
        if result < 0 { Err(Lost) } else { Ok(()) }
    }

    fn state(&self) -> c_int {
        unsafe { (self.functions.snd_pcm_state)(self.pcm) }
    }
}

impl Output for Device {
    fn room(&mut self) -> Result<usize, Lost> {
        for _ in 0..2 {
            let room = unsafe { (self.functions.snd_pcm_avail_update)(self.pcm) };
            if room >= 0 {
                return Ok((room as usize).min(self.size));
            }
            self.recover(room)?;
        }
        Err(Lost)
    }

    fn write(&mut self, mut frames: &[[f32; 2]]) -> Result<(), Lost> {
        let mut tries = 0;
        while !frames.is_empty() {
            let (data, count) = (frames.as_ptr().cast(), frames.len() as c_ulong);
            // SAFETY: there are as many frames as it says.
            let written = unsafe { (self.functions.snd_pcm_writei)(self.pcm, data, count) };
            if written > 0 {
                frames = &frames[written as usize..];
                continue;
            }
            tries += 1;
            if tries > 2 {
                return Err(Lost);
            }
            self.recover(written)?;
        }
        if self.running && self.state() == PREPARED {
            unsafe { (self.functions.snd_pcm_start)(self.pcm) };
        }
        Ok(())
    }

    fn delay(&mut self) -> Duration {
        let mut frames = 0;
        let result = unsafe { (self.functions.snd_pcm_delay)(self.pcm, &mut frames) };
        let frames = if result < 0 { 0 } else { frames.max(0) };
        Duration::from_secs_f64(frames as f64 / f64::from(self.rate))
    }

    fn start(&mut self) {
        self.running = true;
        unsafe {
            if self.state() == PAUSED {
                (self.functions.snd_pcm_pause)(self.pcm, 0);
            } else {
                // Fails if there is nothing to play. `write` tries again.
                (self.functions.snd_pcm_start)(self.pcm);
            }
        }
    }

    fn stop(&mut self) {
        self.running = false;
        // Not all devices can pause. Those lose what has not been heard.
        if unsafe { (self.functions.snd_pcm_pause)(self.pcm, 1) } < 0 {
            self.clear();
        }
    }

    fn clear(&mut self) {
        unsafe {
            (self.functions.snd_pcm_drop)(self.pcm);
            (self.functions.snd_pcm_prepare)(self.pcm);
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { (self.functions.snd_pcm_close)(self.pcm) };
    }
}
