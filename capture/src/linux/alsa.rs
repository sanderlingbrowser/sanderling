//! Microphones through ALSA, for Linux without a sound server.

use std::ffi::{CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::fs;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use super::cameras::thing;
use super::library;
use crate::sound::{BLOCK, Blocks, RATE};
use crate::{Device, Effects, Kind, OnEnd, Problem, Running, failed};

type Object = *mut c_void;

library::functions! {
    snd_lib_error_set_handler(Option<extern "C" fn()>) -> c_int;
    snd_pcm_open(*mut Object, *const c_char, c_int, c_int) -> c_int;
    snd_pcm_close(Object) -> c_int;
    snd_pcm_set_params(Object, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int;
    snd_pcm_start(Object) -> c_int;
    snd_pcm_wait(Object, c_int) -> c_int;
    snd_pcm_readi(Object, *mut c_void, c_ulong) -> c_long;
    snd_pcm_recover(Object, c_int, c_int) -> c_int;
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

/// Lets ALSA change what the device gives into what we want.
const PREFIX: &str = "plughw:CARD=";

pub fn is_id(id: &str) -> bool {
    id.starts_with(PREFIX)
}

pub fn devices() -> Vec<Device> {
    let list = fs::read_to_string("/proc/asound/pcm").unwrap_or_default();
    let cards = fs::read_to_string("/proc/asound/cards").unwrap_or_default();
    let mut devices = Vec::new();
    for line in list.lines() {
        let Some((card, device, name, can_play, can_record)) = entry(line) else {
            continue;
        };
        let folder = format!("/proc/asound/card{card}");
        // The number of a card changes, but not its name.
        let Ok(id) = fs::read_to_string(format!("{folder}/id")) else {
            continue;
        };
        let label = card_label(&cards, card).map_or(name.into(), |card| format!("{card}, {name}"));
        let group = fs::canonicalize(format!("/sys/class/sound/card{card}/device"));
        let group = group.map(|path| thing(&path)).unwrap_or_default();
        for (kind, can) in [(Kind::Microphone, can_record), (Kind::Speaker, can_play)] {
            if can {
                devices.push(Device {
                    id: format!("{PREFIX}{},DEV={device}", id.trim()),
                    kind,
                    label: label.clone(),
                    group: group.clone(),
                    is_default: !devices.iter().any(|device: &Device| device.kind == kind),
                });
            }
        }
    }
    devices
}

/// Of a line such as `00-00: ALC257 Analog : ALC257 Analog : playback 1 : capture 1`.
fn entry(line: &str) -> Option<(u32, u32, &str, bool, bool)> {
    let mut parts = line.split(": ");
    let (card, device) = parts.next()?.split_once('-')?;
    let name = parts.next()?.trim();
    let can = |what| line.contains(what);
    Some((
        card.parse().ok()?,
        device.parse().ok()?,
        name,
        can(": playback "),
        can(": capture "),
    ))
}

/// Of lines such as ` 0 [PCH            ]: HDA-Intel - HDA Intel PCH`.
fn card_label(cards: &str, card: u32) -> Option<&str> {
    let line = cards.lines().find(|line| {
        let number = line.trim_start().split(' ').next();
        line.contains('[') && number.and_then(|number| number.parse().ok()) == Some(card)
    })?;
    Some(line.split_once(" - ")?.1.trim())
}

struct Pcm {
    functions: &'static Functions,
    pcm: Object,
}

// SAFETY: any thread may use it, one after the other.
unsafe impl Send for Pcm {}

impl Drop for Pcm {
    fn drop(&mut self) {
        // SAFETY: it is open.
        unsafe { (self.functions.snd_pcm_close)(self.pcm) };
    }
}

struct Microphone {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub fn open(
    id: Option<&str>,
    effects: Effects,
    start: impl FnOnce(u16, Effects) -> Blocks,
    on_end: OnEnd,
) -> Result<Running, Problem> {
    let functions = functions().ok_or(Problem::NotFound)?;
    // ALSA understands far more names than those of devices.
    if id.is_some_and(|id| devices().iter().all(|device| device.id != id)) {
        return Err(Problem::NotFound);
    }
    let name = CString::new(id.unwrap_or("default")).map_err(failed)?;
    let mut pcm = null_mut();
    // SAFETY: `drop` closes it. The numbers are: recording, without waiting, `f32`, interleaved,
    // one channel, that ALSA may change the rate, and microseconds.
    let pcm = unsafe {
        match (functions.snd_pcm_open)(&mut pcm, name.as_ptr(), 1, 1) {
            0.. => {}
            error => return Err(problem(error)),
        }
        let pcm = Pcm { functions, pcm };
        let format = if cfg!(target_endian = "little") {
            14
        } else {
            15
        };
        match (functions.snd_pcm_set_params)(pcm.pcm, format, 3, 1, RATE, 1, 40_000) {
            0.. => {}
            error => return Err(problem(error)),
        }
        (functions.snd_pcm_start)(pcm.pcm);
        pcm
    };
    let blocks = start(1, effects);
    let stop = Arc::new(AtomicBool::new(false));
    let is_over = stop.clone();
    let thread = std::thread::Builder::new()
        .name("Microphone".into())
        .spawn(move || listen(pcm, &is_over, blocks, on_end))
        .map_err(failed)?;
    Ok(Box::new(Microphone {
        stop,
        thread: Some(thread),
    }))
}

fn listen(pcm: Pcm, is_over: &AtomicBool, mut blocks: Blocks, on_end: OnEnd) {
    let mut data = [0.0f32; BLOCK * 4];
    let mut errors = 0;
    while !is_over.load(Ordering::Relaxed) {
        // SAFETY: it is open, and there is room for as many as asked for.
        let count = unsafe {
            (pcm.functions.snd_pcm_wait)(pcm.pcm, 100);
            (pcm.functions.snd_pcm_readi)(pcm.pcm, data.as_mut_ptr().cast(), data.len() as c_ulong)
        };
        if count > 0 {
            errors = 0;
            blocks.push(&data[..(count as usize).min(data.len())]);
        } else if count != 0 && count != -c_long::from(libc::EAGAIN) {
            errors += 1;
            // After sound was lost, or the computer slept.
            // SAFETY: as above.
            let result = unsafe {
                let result = (pcm.functions.snd_pcm_recover)(pcm.pcm, count as c_int, 1);
                (pcm.functions.snd_pcm_start)(pcm.pcm);
                result
            };
            if result < 0 || errors > 10 {
                drop(pcm);
                return on_end(problem(count as c_int));
            }
        }
    }
}

fn problem(error: c_int) -> Problem {
    match -error {
        libc::EBUSY => Problem::Busy,
        libc::EACCES | libc::EPERM => Problem::Denied,
        libc::ENOENT | libc::ENODEV | libc::ENXIO => Problem::NotFound,
        code => failed(std::io::Error::from_raw_os_error(code)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists() {
        let line = "01-00: USB Audio : USB Audio : capture 1";
        assert_eq!(entry(line), Some((1, 0, "USB Audio", false, true)));
        let line = "00-03: HDMI 0 : HDMI 0 : playback 1";
        assert_eq!(entry(line), Some((0, 3, "HDMI 0", true, false)));
        assert_eq!(entry("nonsense"), None);
        let cards = " 0 [PCH            ]: HDA-Intel - HDA Intel PCH\n\
                     \x20                     HDA Intel PCH at 0xf7f10000 irq 31\n\
                     \x20 1 [C920           ]: USB-Audio - HD Pro Webcam C920\n";
        assert_eq!(card_label(cards, 1), Some("HD Pro Webcam C920"));
        assert_eq!(card_label(cards, 2), None);
    }
}
