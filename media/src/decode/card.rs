//! The part of [`super::ffmpeg`] that decodes on the graphics card, through VA-API.
//!
//! FFmpeg has no functions for two things that it needs, so they are written into its structures.
//! Where they are there differs from version to version. [`Layout::fits`] looks whether what is
//! known to lie there does, and without that the processor decodes.
//!
//! In the browser, the process with the decoders opens the card before it locks itself in, see
//! [`crate::prepare_card`]. Later it could not, and this finds none.

use std::ffi::{CString, c_char, c_int, c_uint};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, Ordering};
use std::{env, fs, ptr};

use libloading::Library;

use super::ffmpeg::{self, CodecInfo, Frame, Object};
use super::{Ability, Failed, Profile};
use crate::format::Track;
use crate::library;

/// The number of VA-API among FFmpeg's ways to use a graphics card.
const VAAPI: c_int = 3;
/// The decoder makes its pictures itself if it has the device.
const WITH_DEVICE: c_int = 1;

/// Names the file of the card that decodes, where there are several.
const NODE: &str = "SANDERLING_RENDER_NODE";

/// `AVBufferRef`
#[repr(C)]
struct Reference {
    buffer: Object,
    data: *mut u8,
    size: usize,
}

/// `AVCodecHWConfig`
#[repr(C)]
struct Way {
    format: c_int,
    methods: c_int,
    device: c_int,
}

/// The start of `AVOption`
#[repr(C)]
struct Setting {
    name: *const c_char,
    help: *const c_char,
    offset: c_int,
}

type Choose = unsafe extern "C" fn(Object, *const c_int) -> c_int;

library::functions! {
    av_hwdevice_ctx_create(*mut *mut Reference, c_int, *const c_char, Object, c_int) -> c_int;
    av_hwframe_transfer_data(*mut Frame, *const Frame, c_int) -> c_int;
    av_buffer_ref(*const Reference) -> *mut Reference;
    av_buffer_unref(*mut *mut Reference);
    av_frame_unref(*mut Frame);
    av_dict_set(*mut Object, *const c_char, *const c_char, c_int) -> c_int;
    av_dict_free(*mut Object);
    av_opt_find(Object, *const c_char, *const c_char, c_int, c_int) -> *const Setting;
    avcodec_get_hw_config(*const CodecInfo, c_int) -> *const Way;
    avcodec_default_get_format(Object, *const c_int) -> c_int;
}

/// Where things are in FFmpeg's structures, in bytes from their start, on systems with 64 bits.
#[derive(Clone, Copy)]
struct Layout {
    /// In `AVCodecContext`: the function that chooses the format of the pictures, the device, and
    /// the flags right behind it, which are an option and so say themselves where they are.
    get_format: usize,
    hw_device_ctx: usize,
    hwaccel_flags: usize,
    /// In `AVHWDeviceContext`: its type, and what it has for VA-API.
    kind: usize,
    hwctx: usize,
}

impl Layout {
    /// For a version of libavcodec. These come from the headers of FFmpeg 4.4.5, 5.1.6, 6.1.1, 7.1,
    /// 8.0 and 9.0. Within a version nothing moves.
    fn of(version: u32) -> Option<Self> {
        let (get_format, hw_device_ctx, kind) = match version {
            58 => (152, 1032, 16),
            59 => (152, 872, 16),
            60 => (152, 864, 16),
            61..=63 => (192, 560, 8),
            _ => return None,
        };
        let hwaccel_flags = hw_device_ctx + 8;
        cfg!(target_pointer_width = "64")
            .then_some(Self { get_format, hw_device_ctx, hwaccel_flags, kind, hwctx: kind + 8 })
    }

    /// Whether a context that was just made has at these places what it must have.
    ///
    /// # Safety
    /// It has to be one of FFmpeg's, and at least as large as this says.
    unsafe fn fits(&self, functions: &Functions, context: Object) -> bool {
        // SAFETY: as above. The options are in tables of the library.
        unsafe {
            let flags = (functions.av_opt_find)(context, c"hwaccel_flags".as_ptr(), ptr::null(), 0, 0);
            // The first look keeps the others inside of the structure.
            !flags.is_null()
                && usize::try_from((*flags).offset) == Ok(self.hwaccel_flags)
                && context.byte_add(self.get_format).cast::<usize>().read()
                    == functions.avcodec_default_get_format as usize
                && context.byte_add(self.hw_device_ctx).cast::<usize>().read() == 0
        }
    }
}

pub struct Card {
    functions: Functions,
    layout: Layout,
    device: *mut Reference,
    /// FFmpeg's number for pictures that are on the card.
    format: c_int,
    pub abilities: Vec<Ability>,
}

// SAFETY: FFmpeg locks the device, counts references in a way that works from any thread, and the
// rest does not change.
unsafe impl Send for Card {}
unsafe impl Sync for Card {}

/// The card, if it can decode anything. Is looked for once.
pub fn get() -> Option<&'static Card> {
    static CARD: OnceLock<Option<Card>> = OnceLock::new();
    CARD.get_or_init(|| {
        let (version, libraries) = ffmpeg::libraries()?;
        let card = nodes().iter().find_map(|node| Card::open(node, version, &libraries));
        match &card {
            Some(card) => log::info!("The graphics card can decode {:?}", card.abilities),
            None => log::info!("No graphics card that decodes"),
        }
        card
    })
    .as_ref()
}

/// The files that give access to the cards, but not to the screen.
fn nodes() -> Vec<PathBuf> {
    if let Some(node) = env::var_os(NODE) {
        return vec![node.into()];
    }
    let mut nodes: Vec<PathBuf> = fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().as_bytes().starts_with(b"renderD"))
        .map(|entry| entry.path())
        .collect();
    nodes.sort();
    nodes
}

impl Card {
    fn open(node: &Path, version: u32, libraries: &[&'static Library]) -> Option<Self> {
        let layout = Layout::of(version)?;
        let node = CString::new(node.as_os_str().as_bytes()).ok()?;
        // SAFETY: the functions have these types in all of these versions. The device is one that
        // was just made, and is kept for good.
        unsafe {
            let functions = Functions::find(libraries)?;
            let mut options = ptr::null_mut();
            // Otherwise it would look for a screen with this name.
            let (name, value) = (c"connection_type", c"drm");
            (functions.av_dict_set)(&mut options, name.as_ptr(), value.as_ptr(), 0);
            let mut device = ptr::null_mut();
            let result = (functions.av_hwdevice_ctx_create)(
                &mut device,
                VAAPI,
                node.as_ptr(),
                options,
                0,
            );
            (functions.av_dict_free)(&mut options);
            if result < 0 || device.is_null() {
                log::info!("No VA-API with {node:?}: error {result}");
                return None;
            }
            let mut card = Self { functions, layout, device, format: -1, abilities: Vec::new() };
            card.abilities = card.display().and_then(|display| va::abilities(display)).unwrap_or_default();
            card.format = card.look_for_format()?;
            FORMAT.store(card.format, Ordering::Relaxed);
            // It costs memory, and this one is of no use.
            if card.abilities.is_empty() { None } else { Some(card) }
        }
    }

    /// The driver, as libva knows it.
    fn display(&self) -> Option<Object> {
        // SAFETY: the device is an `AVHWDeviceContext`, which has its type and what it has for that
        // type there. For VA-API, that starts with the display.
        unsafe {
            let context = (*self.device).data;
            let kind = context.add(self.layout.kind).cast::<c_int>().read();
            let special = context.add(self.layout.hwctx).cast::<*const Object>().read();
            (kind == VAAPI && !special.is_null()).then(|| special.read())
        }
        .filter(|display| !display.is_null())
    }

    /// FFmpeg can be built without VA-API for its decoders.
    fn look_for_format(&self) -> Option<c_int> {
        self.abilities.iter().find_map(|ability| self.way(ffmpeg::on_card(ability.profile.codec())?))
    }

    fn way(&self, info: *const CodecInfo) -> Option<c_int> {
        (0..32)
            // SAFETY: there is null after the last one.
            .map(|at| unsafe { (self.functions.avcodec_get_hw_config)(info, at).as_ref() })
            .take_while(Option::is_some)
            .flatten()
            .find(|way| way.device == VAAPI && way.methods & WITH_DEVICE != 0)
            .map(|way| way.format)
    }

    /// Whether it is worth trying. Small pictures cost the processor less than the way to the card
    /// and back.
    pub fn takes(&self, track: &Track) -> bool {
        !super::is_small(track.width, track.height)
            && self.abilities.iter().any(|ability| {
                ability.profile.codec() == track.codec
                    && track.width <= ability.width
                    && track.height <= ability.height
            })
            && ffmpeg::on_card(track.codec).and_then(|info| self.way(info)) == Some(self.format)
    }

    /// Lets a decoder that has not been opened use the card.
    ///
    /// # Safety
    /// The context has to be one that FFmpeg has just made.
    pub unsafe fn join(&self, context: Object) -> Result<(), Failed> {
        // SAFETY: `fits` has looked that this is where they are. FFmpeg frees the reference with
        // the context.
        unsafe {
            if !self.layout.fits(&self.functions, context) {
                return Err(Failed("this FFmpeg is not as expected".into()));
            }
            let device = (self.functions.av_buffer_ref)(self.device);
            if device.is_null() {
                return Err(Failed("out of memory".into()));
            }
            context.byte_add(self.layout.hw_device_ctx).cast::<*mut Reference>().write(device);
            context.byte_add(self.layout.get_format).cast::<Choose>().write(choose);
        }
        Ok(())
    }

    /// Copies a picture from the card, if it is there.
    pub fn fetch<'a>(&self, from: &'a mut Frame, to: &'a mut Frame) -> Result<&'a Frame, Failed> {
        if from.format != self.format {
            return Ok(from);
        }
        // SAFETY: both are frames of FFmpeg, and it makes room in the second one itself. The first
        // one goes back to the decoder, which has only a few.
        let result = unsafe {
            (self.functions.av_frame_unref)(to);
            let result = (self.functions.av_hwframe_transfer_data)(to, from, 0);
            to.pts = from.pts;
            (self.functions.av_frame_unref)(from);
            result
        };
        if result < 0 {
            return Err(Failed(format!("a picture stays on the graphics card: error {result}")));
        }
        Ok(to)
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        // SAFETY: it was made in `open`.
        unsafe { (self.functions.av_buffer_unref)(&mut self.device) };
    }
}

/// The same as in the only [`Card`]. FFmpeg's call says nothing about that.
static FORMAT: AtomicI32 = AtomicI32::new(-1);

/// FFmpeg calls this with the formats that a video can be decoded to, when it knows its profile. If
/// the card cannot do it, decoding fails, and [`super::ffmpeg`] starts again with the processor:
/// this context has only one thread.
unsafe extern "C" fn choose(_: Object, formats: *const c_int) -> c_int {
    let wanted = FORMAT.load(Ordering::Relaxed);
    // SAFETY: the list ends with -1.
    let mut formats = (0..).map(|at| unsafe { formats.add(at).read() }).take_while(|at| *at != -1);
    formats.find(|format| *format == wanted).unwrap_or(-1)
}

/// What libva says about the driver.
mod va {
    #![allow(non_snake_case)]

    use super::*;

    library::functions! {
        vaMaxNumProfiles(Object) -> c_int;
        vaQueryConfigProfiles(Object, *mut c_int, *mut c_int) -> c_int;
        vaMaxNumEntrypoints(Object) -> c_int;
        vaQueryConfigEntrypoints(Object, c_int, *mut c_int, *mut c_int) -> c_int;
        vaGetConfigAttributes(Object, c_int, c_int, *mut Attribute, c_int) -> c_int;
    }

    /// `VAConfigAttrib`
    #[repr(C)]
    struct Attribute {
        kind: c_int,
        value: c_uint,
    }

    const DECODE: c_int = 1;
    const MOST_WIDTH: c_int = 18;
    const MOST_HEIGHT: c_int = 19;
    const NOT_SAID: c_uint = 0x8000_0000;

    fn profile(number: c_int) -> Option<Profile> {
        Some(match number {
            13 => Profile::H264Baseline,
            6 => Profile::H264Main,
            7 => Profile::H264High,
            17 => Profile::Hevc,
            14 => Profile::Vp8,
            19 => Profile::Vp9,
            32 => Profile::Av1,
            _ => return None,
        })
    }

    /// # Safety
    /// The display must have been initialized.
    pub unsafe fn abilities(display: Object) -> Option<Vec<Ability>> {
        // SAFETY: FFmpeg has loaded this library already. The functions have these types since its
        // first version, and write at most as many numbers as they say before.
        unsafe {
            let functions = Functions::find(&[library::open(&["libva.so.2"])?])?;
            let list = |most: c_int, fill: &dyn Fn(*mut c_int, *mut c_int) -> c_int| {
                let mut numbers = vec![0; most.clamp(0, 1024) as usize];
                let mut count = 0;
                let is_fine = fill(numbers.as_mut_ptr(), &mut count) == 0;
                numbers.truncate(if is_fine { count.max(0) as usize } else { 0 });
                numbers
            };
            let profiles = list((functions.vaMaxNumProfiles)(display), &|numbers, count| {
                (functions.vaQueryConfigProfiles)(display, numbers, count)
            });
            let mut abilities = Vec::new();
            for number in profiles {
                let Some(profile) = profile(number) else {
                    continue;
                };
                let ways = list((functions.vaMaxNumEntrypoints)(display), &|numbers, count| {
                    (functions.vaQueryConfigEntrypoints)(display, number, numbers, count)
                });
                if !ways.contains(&DECODE) {
                    continue;
                }
                let mut most =
                    [MOST_WIDTH, MOST_HEIGHT].map(|kind| Attribute { kind, value: NOT_SAID });
                (functions.vaGetConfigAttributes)(display, number, DECODE, most.as_mut_ptr(), 2);
                // All cards with a decoder can do this much.
                let [width, height] = most.map(|most| match most.value {
                    0 | NOT_SAID.. => 1920,
                    value => value,
                });
                abilities.push(Ability { profile, width, height });
            }
            Some(abilities)
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::tests::{alone, parts};
    use super::super::{Picture, is_small, video};
    use crate::format::{Micros, Sample, Track};
    use crate::pretended;

    const INSIDE: &str = "decode::card::tests::inside";

    fn with_card(fault: &str) {
        let _alone = alone();
        pretended::run(INSIDE, fault);
    }

    #[test]
    fn works() {
        with_card("");
    }

    #[test]
    fn has_ten_bits() {
        with_card("deep");
    }

    #[test]
    fn refuses() {
        with_card("refuses");
    }

    #[test]
    fn is_blind() {
        with_card("blind");
    }

    #[test]
    fn fails_at_once() {
        with_card("0");
    }

    #[test]
    fn fails_later() {
        with_card("20");
    }

    /// The pictures of a film, and which of them came from the card.
    fn decode(data: &'static [u8], by_processor: bool, wanted: usize) -> (Vec<Picture>, bool) {
        let (track, samples) = parts(data);
        assert!(!is_small(track.width, track.height));
        let mut decoder = video(&track, by_processor).unwrap();
        let mut pictures = Vec::new();
        for sample in &samples {
            if decoder.decode(sample, &mut pictures).is_err() {
                return (pictures, false);
            }
        }
        if decoder.finish(&mut pictures).is_err() {
            return (pictures, false);
        }
        assert_eq!(pictures.len(), wanted);
        // A jump back to the start.
        decoder.flush();
        let mut again = Vec::new();
        for sample in &samples[..50] {
            decoder.decode(sample, &mut again).unwrap();
        }
        assert!(again.len() > 20);
        assert_eq!(again[0].pts, pictures[0].pts);
        assert_eq!(from_card(&again[0]), from_card(&pictures[0]));
        (pictures, true)
    }

    /// Whether it is the paint. All of it has to be, then.
    fn from_card(picture: &Picture) -> bool {
        let (bright, colors) =
            picture.pixels.split_at(picture.width as usize * picture.height as usize);
        let same = |bytes: &[u8], paint: [u8; 2]| bytes.chunks_exact(2).all(|pair| pair == paint);
        let is_paint = same(bright, [150; 2]) && same(colors, [40, 210]);
        assert!(is_paint || bright.iter().any(|value| *value != bright[0]), "nothing in it");
        is_paint
    }

    #[test]
    fn inside() {
        let Some(fault) = pretended::fault() else {
            return;
        };
        let card = super::get().expect("the card is there");
        assert!(card.abilities.len() == 7);
        assert!(card.abilities.iter().all(|ability| ability.width == 4096));

        let file = include_bytes!("../../tests/files/large.frag.mp4");
        let (track, _) = parts(file);
        for ability in &card.abilities {
            let codec = ability.profile.codec();
            let large = |width| Track { codec, width, height: 1080, ..track.clone() };
            assert!(card.takes(&large(1920)), "{codec:?}");
            assert!(!card.takes(&large(5000)) && !card.takes(&large(100)));
        }
        let times: Vec<Micros> = {
            let mut times: Vec<_> =
                parts(file).1.iter().map(|sample: &Sample| sample.pts).collect();
            times.sort();
            times
        };
        let (own, is_whole) = decode(file, true, times.len());
        assert!(is_whole && !own.iter().any(from_card));

        let (pictures, is_whole) = decode(file, false, times.len());
        let shown: Vec<Micros> = pictures.iter().map(|picture| picture.pts).collect();
        let painted = pictures.iter().filter(|picture| from_card(picture)).count();
        match fault.as_str() {
            "" | "deep" => {
                assert!(is_whole);
                assert_eq!(painted, times.len());
                assert_eq!(shown, times);
                let after = &pictures[0];
                assert_eq!((after.width, after.height), (640, 360));
            },
            // The player goes on with the processor, see its tests.
            "20" => {
                assert!(!is_whole);
                assert_eq!(painted, pictures.len());
                assert!((10..=20).contains(&painted), "{painted}");
                assert_eq!(shown, times[..painted]);
            },
            // Nobody notices anything.
            _ => {
                assert!(is_whole);
                assert_eq!(painted, 0);
                assert_eq!(shown, times);
                for (one, other) in pictures.iter().zip(&own) {
                    assert!(one.pixels[..] == other.pixels[..]);
                }
            },
        }
        println!("saw it all");
    }
}
