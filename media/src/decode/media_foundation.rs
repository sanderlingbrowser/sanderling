//! Decodes with Media Foundation, which has the codecs of Windows, on the graphics card if it
//! can. So Sanderling comes with no codecs of its own.
//!
//! The functions are looked up when they are first needed. The "N" editions of Windows do not
//! have them, and Sanderling must start there too.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use servo_base::generic_channel::{GenericSharedMemory, GenericSharedMemoryPool};
use servo_media_player::video::{VideoColor, VideoMatrix};
use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice3;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows::core::{
    GUID, HRESULT, HSTRING, IUnknown, Interface, PCSTR, PCWSTR, PWSTR, Result, s, w,
};

use super::{
    Ability, AudioDecoder, Failed, FromStore, Picture, Pixels, Profile, Sound, VideoDecoder,
    avc_units, picture_size, start_config, threads,
};
use crate::format::{Codec, Kind, Sample, Track};
use crate::support::COMMON_SIZES;

/// Media Foundation counts in units of 100 nanoseconds.
pub const TICKS: i64 = 10;

/// What Windows says of a decoder from the store: where its library is, and what its class is called.
/// Microsoft has not written these down.
const STORE_LIBRARY: GUID = GUID::from_u128(0x7347c815_79fc_4ad9_877d_acdf5f46685e);
const STORE_CLASS: GUID = GUID::from_u128(0xde106d30_42fb_4767_808d_0fcc6811b0b9);

/// The decoders that the browser has found for this process.
static STORE: Mutex<Vec<(Codec, FromStore)>> = Mutex::new(Vec::new());

fn store() -> MutexGuard<'static, Vec<(Codec, FromStore)>> {
    STORE.lock().unwrap_or_else(|error| error.into_inner())
}

pub fn use_store(codec: Codec, found: Vec<FromStore>) {
    let mut store = store();
    if !store.iter().any(|(known, _)| *known == codec) {
        store.extend(found.into_iter().map(|decoder| (codec, decoder)));
    }
}

pub fn list_store(codec: Codec) -> Vec<FromStore> {
    use_com();
    let decoders = functions().map(|functions| functions.decoders(codec)).unwrap_or_default();
    let list = decoders.iter().filter_map(|decoder| {
        let library = text(decoder, &STORE_LIBRARY)?;
        Some(FromStore { library, class: text(decoder, &STORE_CLASS)? })
    });
    list.collect()
}

fn text(attributes: &IMFAttributes, key: &GUID) -> Option<String> {
    let (mut text, mut length) = (PWSTR::null(), 0);
    // SAFETY: on success, the text ends with a zero and belongs to this function.
    unsafe {
        attributes.GetAllocatedString(key, &mut text, &mut length).ok()?;
        let result = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast()));
        result
    }
}

impl FromStore {
    /// As the Windows Runtime would do it.
    fn start(&self) -> Result<IMFTransform> {
        type GetFactory = unsafe extern "system" fn(*mut c_void, Out) -> HRESULT;
        type Make = unsafe extern "system" fn(*mut c_void, Out) -> HRESULT;

        let (path, class) = (HSTRING::from(&self.library), HSTRING::from(&self.class));
        // SAFETY: Windows has named this library. It stays loaded. The types are those of the
        // Windows Runtime: a string is one pointer, which is only borrowed, and what is made
        // belongs to this function.
        unsafe {
            let library = LoadLibraryExW(&path, None, LOAD_WITH_ALTERED_SEARCH_PATH)?;
            let get = GetProcAddress(library, s!("DllGetActivationFactory")).ok_or(E_FAIL)?;
            let get: GetFactory = std::mem::transmute(get);
            let mut factory = std::ptr::null_mut();
            get(std::mem::transmute_copy(&class), &mut factory).ok()?;
            let factory = IUnknown::from_raw(factory);
            // `IActivationFactory::ActivateInstance` comes after the six functions of
            // `IInspectable`.
            let table = *factory.as_raw().cast::<*const Make>();
            let mut decoder = std::ptr::null_mut();
            (*table.add(6))(factory.as_raw(), &mut decoder).ok()?;
            IUnknown::from_raw(decoder).cast()
        }
    }
}

const OPUS_DECODER: GUID = GUID::from_u128(0x63e17c10_2d43_4c42_8fe3_8d8b63e46a6a);

impl From<windows::core::Error> for Failed {
    fn from(error: windows::core::Error) -> Self {
        Failed(error.to_string())
    }
}

type Out = *mut *mut c_void;

pub struct Functions {
    pub create_type: unsafe extern "system" fn(Out) -> HRESULT,
    pub create_sample: unsafe extern "system" fn(Out) -> HRESULT,
    pub create_buffer: unsafe extern "system" fn(u32, Out) -> HRESULT,
    pub create_manager: unsafe extern "system" fn(*mut u32, Out) -> HRESULT,
    pub enumerate: unsafe extern "system" fn(
        GUID,
        u32,
        *const MFT_REGISTER_TYPE_INFO,
        *const MFT_REGISTER_TYPE_INFO,
        *mut *mut Option<IMFActivate>,
        *mut u32,
    ) -> HRESULT,
}

fn library(name: PCWSTR) -> Option<HMODULE> {
    // SAFETY: only looks in the folder of Windows.
    unsafe { LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok() }
}

pub fn functions() -> Option<&'static Functions> {
    static FUNCTIONS: OnceLock<Option<Functions>> = OnceLock::new();
    FUNCTIONS
        .get_or_init(|| {
            let library = library(w!("mfplat.dll"))?;
            // SAFETY: these are the types of the functions in Microsoft's documentation.
            unsafe {
                let get = |name: PCSTR| GetProcAddress(library, name);
                let startup: unsafe extern "system" fn(u32, u32) -> HRESULT =
                    std::mem::transmute(get(s!("MFStartup"))?);
                let functions = Functions {
                    create_type: std::mem::transmute(get(s!("MFCreateMediaType"))?),
                    create_sample: std::mem::transmute(get(s!("MFCreateSample"))?),
                    create_buffer: std::mem::transmute(get(s!("MFCreateMemoryBuffer"))?),
                    create_manager: std::mem::transmute(get(s!("MFCreateDXGIDeviceManager"))?),
                    enumerate: std::mem::transmute(get(s!("MFTEnumEx"))?),
                };
                startup(MF_VERSION, MFSTARTUP_LITE).is_ok().then_some(functions)
            }
        })
        .as_ref()
}

/// COM for this thread. It is left on, as the threads that use it end soon after.
pub fn use_com() {
    // SAFETY: a thread that has it in another mode keeps that, which also works here.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

impl Functions {
    pub fn media_type(&self) -> Result<IMFMediaType> {
        create(self.create_type)
    }

    pub fn sample(&self, size: u32) -> Result<(IMFSample, IMFMediaBuffer)> {
        let sample: IMFSample = create(self.create_sample)?;
        let mut buffer = std::ptr::null_mut();
        // SAFETY: on success, it is a buffer that belongs to the caller.
        let buffer = unsafe {
            (self.create_buffer)(size, &mut buffer).ok()?;
            IMFMediaBuffer::from_raw(buffer)
        };
        // SAFETY: both were just made.
        unsafe { sample.AddBuffer(&buffer)? };
        Ok((sample, buffer))
    }

    pub fn input(&self, data: &[u8], pts: i64, duration: i64) -> Result<IMFSample> {
        // Start codes make the data larger than what was in the file.
        let size = u32::try_from(data.len()).map_err(|_| E_FAIL)?;
        let (sample, buffer) = self.sample(size.max(1))?;
        // SAFETY: the buffer is as large as the data.
        unsafe {
            let mut start = std::ptr::null_mut();
            buffer.Lock(&mut start, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), start, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(size)?;
            sample.SetSampleTime(pts * TICKS)?;
            sample.SetSampleDuration(duration * TICKS)?;
        }
        Ok(sample)
    }

    fn decoders(&self, codec: Codec) -> Vec<IMFActivate> {
        let Some((major, format)) = formats(codec) else {
            return Vec::new();
        };
        let input = MFT_REGISTER_TYPE_INFO { guidMajorType: major, guidSubtype: format };
        let category = match codec.kind() {
            Kind::Video => MFT_CATEGORY_VIDEO_DECODER,
            Kind::Audio => MFT_CATEGORY_AUDIO_DECODER,
        };
        let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER;
        let mut list = std::ptr::null_mut();
        let mut count = 0;
        // SAFETY: the list has `count` entries and has to be freed, and so have they.
        unsafe {
            let result = (self.enumerate)(
                category,
                flags.0 as u32,
                &input,
                std::ptr::null(),
                &mut list,
                &mut count,
            );
            if result.is_err() || list.is_null() {
                return Vec::new();
            }
            let found = (0..count as usize).filter_map(|at| list.add(at).read()).collect();
            CoTaskMemFree(Some(list.cast()));
            found
        }
    }

    fn decoder(&self, codec: Codec) -> Result<IMFTransform> {
        for activate in self.decoders(codec) {
            // SAFETY: no preconditions.
            if let Ok(transform) = unsafe { activate.ActivateObject::<IMFTransform>() } {
                return Ok(transform);
            }
        }
        let from_store: Vec<_> =
            store().iter().filter(|(known, _)| *known == codec).map(|(_, found)| found.clone()).collect();
        for decoder in from_store {
            match decoder.start() {
                Ok(transform) => return Ok(transform),
                Err(error) => log::warn!("The decoder {} did not start: {error}", decoder.class),
            }
        }
        if codec == Codec::Opus {
            // It is there but not always listed.
            // SAFETY: no preconditions.
            return unsafe { CoCreateInstance(&OPUS_DECODER, None, CLSCTX_INPROC_SERVER) };
        }
        Err(E_FAIL.into())
    }
}

pub fn create<T: Interface>(make: unsafe extern "system" fn(Out) -> HRESULT) -> Result<T> {
    let mut object = std::ptr::null_mut();
    // SAFETY: on success, it is such an object and belongs to the caller.
    unsafe {
        make(&mut object).ok()?;
        Ok(T::from_raw(object))
    }
}

fn formats(codec: Codec) -> Option<(GUID, GUID)> {
    Some(match codec {
        Codec::H264 => (MFMediaType_Video, MFVideoFormat_H264),
        // Only there with an extension from the Store, which many computers come with.
        Codec::Hevc => (MFMediaType_Video, MFVideoFormat_HEVC),
        Codec::Vp8 => (MFMediaType_Video, MFVideoFormat_VP80),
        Codec::Vp9 => (MFMediaType_Video, MFVideoFormat_VP90),
        Codec::Av1 => (MFMediaType_Video, MFVideoFormat_AV1),
        Codec::Aac => (MFMediaType_Audio, MFAudioFormat_AAC),
        Codec::Opus => (MFMediaType_Audio, MFAudioFormat_Opus),
        Codec::Pcm => return None,
    })
}

pub fn supports(codec: Codec) -> bool {
    use_com();
    // Codecs from the Store are listed even if they are missing for this user, so it is tried.
    functions().is_some_and(|functions| functions.decoder(codec).is_ok())
}

/// What the card decodes in the only format that is taken from it.
pub fn abilities() -> Vec<Ability> {
    use_com();
    let Some(functions) = functions() else {
        return Vec::new();
    };
    let Some(device) = Device::get(functions) else {
        return Vec::new();
    };
    let Ok(video) = device.device.cast::<ID3D11VideoDevice>() else {
        return Vec::new();
    };
    // Media Foundation goes no further with H.264.
    let avc = (D3D11_DECODER_PROFILE_H264_VLD_NOFGT, 4096);
    let known = [
        (Profile::H264Baseline, avc),
        (Profile::H264Main, avc),
        (Profile::H264High, avc),
        (Profile::Hevc, (D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, 8192)),
        (Profile::Vp8, (D3D11_DECODER_PROFILE_VP8_VLD, 4096)),
        (Profile::Vp9, (D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0, 8192)),
        (Profile::Av1, (D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0, 8192)),
    ];
    // SAFETY: only asks the device, which allows several threads.
    unsafe {
        let profiles: Vec<GUID> = (0..video.GetVideoDecoderProfileCount())
            .filter_map(|number| video.GetVideoDecoderProfile(number).ok())
            .collect();
        let decodes = |guid: GUID, width: u32, height: u32| {
            let description = D3D11_VIDEO_DECODER_DESC {
                Guid: guid,
                SampleWidth: width,
                SampleHeight: height,
                OutputFormat: DXGI_FORMAT_NV12,
            };
            video.GetVideoDecoderConfigCount(&description).is_ok_and(|count| count > 0)
        };
        let has_nv12 = |guid: GUID| {
            video.CheckVideoDecoderFormat(&guid, DXGI_FORMAT_NV12).is_ok_and(|answer| answer.as_bool())
        };
        // The card is of no use without a decoder of Windows that gives it the work.
        let is_used = |codec: Codec| {
            functions
                .decoder(codec)
                .and_then(|transform| transform.GetAttributes()?.GetUINT32(&MF_SA_D3D11_AWARE))
                .is_ok_and(|aware| aware != 0)
        };
        known
            .into_iter()
            .filter(|(profile, (guid, _))| {
                profiles.contains(guid) && has_nv12(*guid) && is_used(profile.codec())
            })
            .filter_map(|(profile, (guid, most))| {
                let (width, height) = COMMON_SIZES
                    .into_iter()
                    .find(|(width, height)| *width <= most && decodes(guid, *width, *height))?;
                Some(Ability { profile, width, height })
            })
            .collect()
    }
}

pub fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

/// A decoder with what is needed to get something out of it.
pub struct Transform {
    pub functions: &'static Functions,
    pub transform: IMFTransform,
    /// If it brings its own samples for the output.
    pub provides: bool,
    pub size: u32,
}

pub enum Output {
    Sample(IMFSample),
    NewFormat,
    Nothing,
}

impl Transform {
    pub fn start(&mut self) -> Result<()> {
        self.look_at_output()?;
        // SAFETY: no preconditions, here and in the other messages.
        unsafe {
            self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
        }
    }

    pub fn look_at_output(&mut self) -> Result<()> {
        // SAFETY: the types have been set.
        let info = unsafe { self.transform.GetOutputStreamInfo(0)? };
        let provides = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
        self.provides = info.dwFlags & provides as u32 != 0;
        self.size = info.cbSize;
        Ok(())
    }

    /// Takes the first output type that is wanted.
    pub fn set_output(&self, wanted: impl Fn(&IMFMediaType) -> bool) -> Result<IMFMediaType> {
        for number in 0.. {
            // SAFETY: fails after the last one.
            let kind = unsafe { self.transform.GetOutputAvailableType(0, number)? };
            if wanted(&kind) {
                // SAFETY: it is one that the decoder offered.
                unsafe { self.transform.SetOutputType(0, &kind, 0)? };
                return Ok(kind);
            }
        }
        unreachable!()
    }

    /// Whether it was taken. If not, there is output to get first.
    pub fn send(&self, sample: &IMFSample) -> Result<bool> {
        // SAFETY: no preconditions.
        match unsafe { self.transform.ProcessInput(0, sample, 0) } {
            Err(error) if error.code() == MF_E_NOTACCEPTING => Ok(false),
            result => result.map(|()| true),
        }
    }

    pub fn receive(&self) -> Result<Output> {
        let own = if self.provides { None } else { Some(self.functions.sample(self.size.max(1))?.0) };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(own),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0;
        // SAFETY: what the decoder puts in the buffer belongs to this function.
        let (result, sample) = unsafe {
            let result = self.transform.ProcessOutput(0, &mut buffers, &mut status);
            let [mut buffer] = buffers;
            ManuallyDrop::drop(&mut buffer.pEvents);
            (result, ManuallyDrop::take(&mut buffer.pSample))
        };
        match result {
            Ok(()) => Ok(sample.map_or(Output::Nothing, Output::Sample)),
            Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Output::Nothing),
            Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(Output::NewFormat),
            Err(error) => Err(error),
        }
    }

    pub fn message(&self, message: MFT_MESSAGE_TYPE) -> Result<()> {
        // SAFETY: these messages have no parameter.
        unsafe { self.transform.ProcessMessage(message, 0) }
    }
}

impl Drop for Transform {
    fn drop(&mut self) {
        let _ = self.message(MFT_MESSAGE_NOTIFY_END_STREAMING);
    }
}

/// The graphics card. All videos share it, as each device costs tens of megabytes.
struct Device {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    manager: IMFDXGIDeviceManager,
}

// SAFETY: Direct3D is told to protect itself against several threads, and COM is used without
// apartments here.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

impl Device {
    fn get(functions: &Functions) -> Option<Arc<Self>> {
        static DEVICE: Mutex<Weak<Device>> = Mutex::new(Weak::new());
        let mut device = DEVICE.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(device) = device.upgrade()
            // SAFETY: no preconditions.
            && unsafe { device.device.GetDeviceRemovedReason() }.is_ok()
        {
            return Some(device);
        }
        let new = Arc::new(Self::new(functions).ok()?);
        *device = Arc::downgrade(&new);
        Some(new)
    }

    fn new(functions: &Functions) -> Result<Self> {
        type Create = unsafe extern "system" fn(
            *mut c_void,
            D3D_DRIVER_TYPE,
            HMODULE,
            D3D11_CREATE_DEVICE_FLAG,
            *const c_void,
            u32,
            u32,
            Out,
            *mut i32,
            Out,
        ) -> HRESULT;
        // SAFETY: the type is that of Microsoft's documentation. On success, the objects belong
        // to this function.
        unsafe {
            let create = library(w!("d3d11.dll"))
                .and_then(|library| GetProcAddress(library, s!("D3D11CreateDevice")))
                .ok_or(E_FAIL)?;
            let create: Create = std::mem::transmute(create);
            let (mut device, mut context) = (std::ptr::null_mut(), std::ptr::null_mut());
            create(
                std::ptr::null_mut(),
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                std::ptr::null(),
                0,
                D3D11_SDK_VERSION,
                &mut device,
                std::ptr::null_mut(),
                &mut context,
            )
            .ok()?;
            let device = ID3D11Device::from_raw(device);
            let context = ID3D11DeviceContext::from_raw(context);
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, std::ptr::null_mut());
            (functions.create_manager)(&mut token, &mut manager).ok()?;
            let manager = IMFDXGIDeviceManager::from_raw(manager);
            manager.ResetDevice(&device, token)?;
            Ok(Self { device, context, manager })
        }
    }
}

struct Video {
    transform: Transform,
    device: Option<Arc<Device>>,
    /// Where the graphics card puts a picture so that it can be read, with its size.
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    /// For H.264 and HEVC: the parameter sets, and how long the lengths are.
    avc: Option<(Vec<u8>, usize)>,
    /// Whether the parameter sets have to be sent.
    first: bool,
    shape: Shape,
    memory: GenericSharedMemoryPool,
}

/// Where the visible part is in the decoder's pictures.
#[derive(Clone, Copy, Default)]
struct Shape {
    coded_width: u32,
    coded_height: u32,
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    color: VideoColor,
}

impl Shape {
    fn new(kind: &IMFMediaType) -> Result<Self> {
        // SAFETY: only reads attributes.
        unsafe {
            let size = kind.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let mut shape = Self {
                coded_width: (size >> 32) as u32,
                coded_height: size as u32,
                width: (size >> 32) as u32,
                height: size as u32,
                ..Self::default()
            };
            let mut area = [0u8; size_of::<MFVideoArea>()];
            if kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).is_ok() {
                let area: MFVideoArea = std::ptr::read_unaligned(area.as_ptr().cast());
                let (left, top) = (area.OffsetX.value.max(0) as u32, area.OffsetY.value.max(0) as u32);
                let (width, height) = (area.Area.cx.max(0) as u32, area.Area.cy.max(0) as u32);
                if width > 0
                    && height > 0
                    && left + width <= shape.coded_width
                    && top + height <= shape.coded_height
                {
                    // The colours are at half the size.
                    (shape.left, shape.top) = (left & !1, top & !1);
                    (shape.width, shape.height) = (width, height);
                }
            }
            let matrix = kind.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0) as i32;
            shape.color.matrix = if matrix == MFVideoTransferMatrix_BT601.0 {
                VideoMatrix::Rec601
            } else if matrix == MFVideoTransferMatrix_BT709.0 || shape.height >= 720 {
                VideoMatrix::Rec709
            } else {
                VideoMatrix::Rec601
            };
            let range = kind.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(0) as i32;
            shape.color.full_range = range == MFNominalRange_0_255.0;
            Ok(shape)
        }
    }

    fn size(&self) -> usize {
        picture_size(self.width, self.height)
    }

    /// Copies the visible part. `start` is the coded picture, whose lines are `pitch` apart.
    ///
    /// # Safety
    ///
    /// There must be `lines` lines of brightness and half as many of colours, each as long as
    /// the coded width.
    unsafe fn copy(&self, start: *const u8, pitch: usize, lines: usize, pixels: &mut [u8]) {
        let (width, height) = (self.width as usize, self.height as usize);
        let (left, top) = (self.left as usize, self.top as usize);
        let mut pixels = Pixels(pixels);
        // SAFETY: `new` has checked that the visible part is inside the coded one.
        unsafe {
            for line in 0..height {
                let from = start.add((top + line) * pitch + left);
                pixels.put(std::slice::from_raw_parts(from, width));
            }
            for line in 0..height.div_ceil(2) {
                let from = start.add((lines + top / 2 + line) * pitch + left);
                pixels.put(std::slice::from_raw_parts(from, width.div_ceil(2) * 2));
            }
        }
    }
}

impl Video {
    fn new(track: &Track, device: Option<Arc<Device>>) -> Result<Self> {
        let functions = functions().ok_or(E_FAIL)?;
        let transform = functions.decoder(track.codec)?;
        let (major, format) = formats(track.codec).ok_or(E_FAIL)?;
        // SAFETY: the attributes have the types that the documentation gives.
        unsafe {
            if let Some(device) = &device {
                let aware = transform.GetAttributes()?.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0);
                if aware == 0 {
                    return Err(E_FAIL.into());
                }
                transform.ProcessMessage(
                    MFT_MESSAGE_SET_D3D_MANAGER,
                    device.manager.as_raw() as usize,
                )?;
            }
            if track.live
                && let Ok(attributes) = transform.GetAttributes()
            {
                // Not every decoder knows it, and those may hold pictures back.
                let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            if device.is_none()
                && let Ok(attributes) = transform.GetAttributes()
            {
                // By itself, Windows takes as many as there are processors.
                let _ = attributes.SetUINT32(&CODECAPI_AVDecNumWorkerThreads, threads(track));
            }
            let input = functions.media_type()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &major)?;
            input.SetGUID(&MF_MT_SUBTYPE, &format)?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, pair(track.width.max(16), track.height.max(16)))?;
            input.SetUINT32(
                &MF_MT_INTERLACE_MODE,
                MFVideoInterlace_MixedInterlaceOrProgressive.0 as u32,
            )?;
            input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            transform.SetInputType(0, &input, 0)?;
        }
        let mut video = Self {
            transform: Transform { functions, transform, provides: false, size: 0 },
            device,
            staging: None,
            avc: None,
            first: true,
            shape: Shape::default(),
            memory: GenericSharedMemoryPool::default(),
        };
        if matches!(track.codec, Codec::H264 | Codec::Hevc) {
            video.avc = Some(start_config(track.codec, &track.config).ok_or(E_FAIL)?);
        }
        video.choose_output()?;
        video.transform.start()?;
        Ok(video)
    }

    fn choose_output(&mut self) -> Result<()> {
        let kind = self.transform.set_output(|kind| {
            // SAFETY: only reads an attribute.
            unsafe { kind.GetGUID(&MF_MT_SUBTYPE) }.is_ok_and(|format| format == MFVideoFormat_NV12)
        })?;
        self.shape = Shape::new(&kind)?;
        self.transform.look_at_output()
    }

    fn send(&mut self, sample: &Sample, out: &mut Vec<Picture>) -> Result<()> {
        let mut units = Vec::new();
        let data = match &self.avc {
            Some((sets, length)) => {
                units.reserve(sample.data.len() + sets.len() + 64);
                if self.first || sample.key {
                    units.extend_from_slice(sets);
                }
                avc_units(&sample.data, *length, &mut units);
                &units[..]
            },
            None => &sample.data[..],
        };
        self.first = false;
        let input = self.transform.functions.input(data, sample.pts, sample.duration)?;
        for _ in 0..8 {
            let taken = self.transform.send(&input)?;
            self.receive(out)?;
            if taken {
                return Ok(());
            }
        }
        Err(E_FAIL.into())
    }

    fn receive(&mut self, out: &mut Vec<Picture>) -> Result<()> {
        loop {
            match self.transform.receive()? {
                Output::Sample(sample) => out.push(self.picture(&sample)?),
                Output::NewFormat => self.choose_output()?,
                Output::Nothing => return Ok(()),
            }
        }
    }

    fn picture(&mut self, sample: &IMFSample) -> Result<Picture> {
        let shape = self.shape;
        // SAFETY: the sizes come from the texture or the buffer itself, and are checked.
        let pixels = unsafe {
            let buffer = sample.GetBufferByIndex(0)?;
            if let (Some(device), Ok(texture)) = (self.device.clone(), buffer.cast::<IMFDXGIBuffer>()) {
                self.read_texture(&device, &texture)?
            } else if let Ok(buffer) = buffer.cast::<IMF2DBuffer2>() {
                let (mut start, mut pitch) = (std::ptr::null_mut(), 0);
                let (mut whole, mut length) = (std::ptr::null_mut(), 0);
                buffer.Lock2DSize(
                    MF2DBuffer_LockFlags_Read,
                    &mut start,
                    &mut pitch,
                    &mut whole,
                    &mut length,
                )?;
                // The decoder can hand out a smaller buffer than the last format it named.
                let lines = shape.coded_height as usize;
                let needed = (pitch.max(0) as usize).checked_mul(lines + lines.div_ceil(2));
                let left = (length as usize)
                    .checked_sub((start as usize).wrapping_sub(whole as usize));
                let fits = needed.zip(left).is_some_and(|(needed, left)| needed <= left);
                let fits = fits && pitch.max(0) as u32 >= shape.coded_width.next_multiple_of(2);
                let pixels = self.memory.filled(shape.size(), |pixels| {
                    if !fits {
                        return Err(E_FAIL);
                    }
                    shape.copy(start, pitch as usize, lines, pixels);
                    Ok(())
                });
                buffer.Unlock2D()?;
                pixels?
            } else {
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut start, mut length) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut start, None, Some(&mut length))?;
                let fits = length as usize >= picture_size(shape.coded_width, shape.coded_height);
                let pixels = self.memory.filled(shape.size(), |pixels| {
                    if !fits {
                        return Err(E_FAIL);
                    }
                    let (width, height) = (shape.coded_width as usize, shape.coded_height as usize);
                    shape.copy(start, width, height, pixels);
                    Ok(())
                });
                buffer.Unlock()?;
                pixels?
            }
        };
        Ok(Picture {
            // SAFETY: no preconditions.
            pts: unsafe { sample.GetSampleTime()? } / TICKS,
            width: shape.width,
            height: shape.height,
            pixels,
            alpha: None,
            color: shape.color,
        })
    }

    unsafe fn read_texture(
        &mut self,
        device: &Device,
        buffer: &IMFDXGIBuffer,
    ) -> Result<GenericSharedMemory> {
        // SAFETY: the texture belongs to this device, and the part of it that is copied to one
        // of the same size exists.
        unsafe {
            let mut texture = None::<ID3D11Texture2D>;
            buffer.GetResource(
                &ID3D11Texture2D::IID,
                &mut texture as *mut Option<ID3D11Texture2D> as Out,
            )?;
            let texture = texture.ok_or(E_FAIL)?;
            let index = buffer.GetSubresourceIndex()?;
            let mut description = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut description);
            let (width, height) = (description.Width, description.Height);
            let shape = self.shape;
            if description.Format != DXGI_FORMAT_NV12
                || shape.left + shape.width > width
                || shape.top + shape.height > height
            {
                return Err(E_FAIL.into());
            }
            if !matches!(&self.staging, Some((_, w, h)) if (*w, *h) == (width, height)) {
                let staging = D3D11_TEXTURE2D_DESC {
                    MipLevels: 1,
                    ArraySize: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                    ..description
                };
                let mut made = None;
                device.device.CreateTexture2D(&staging, None, Some(&mut made))?;
                self.staging = Some((made.ok_or(E_FAIL)?, width, height));
            }
            let (staging, ..) = self.staging.as_ref().unwrap();
            device
                .context
                .CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, index, None);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            device.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pixels = self.memory.filled(shape.size(), |pixels| {
                shape.copy(mapped.pData.cast(), mapped.RowPitch as usize, height as usize, pixels);
                Ok(())
            });
            device.context.Unmap(staging, 0);
            pixels
        }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        if let Some(device) = &self.device {
            // Without the first, the device would keep the decoder's pictures, and without the
            // second, the driver frees them only with the next piece of work, if there is any.
            self.staging = None;
            // SAFETY: no preconditions. The device allows several threads.
            unsafe {
                let _ = self.transform.transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                device.context.ClearState();
                device.context.Flush();
            }
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe {
            self.context.ClearState();
            self.context.Flush();
            if let Ok(device) = self.device.cast::<IDXGIDevice3>() {
                device.Trim();
            }
        }
    }
}

impl VideoDecoder for Video {
    fn decode(&mut self, sample: &Sample, out: &mut Vec<Picture>) -> std::result::Result<(), Failed> {
        Ok(self.send(sample, out)?)
    }

    fn finish(&mut self, out: &mut Vec<Picture>) -> std::result::Result<(), Failed> {
        self.transform.message(MFT_MESSAGE_NOTIFY_END_OF_STREAM)?;
        self.transform.message(MFT_MESSAGE_COMMAND_DRAIN)?;
        self.receive(out)?;
        Ok(self.transform.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM)?)
    }

    fn flush(&mut self) {
        self.first = true;
        self.memory.clear();
        let _ = self.transform.message(MFT_MESSAGE_COMMAND_FLUSH);
    }
}

struct Audio {
    transform: Transform,
    channels: u32,
    rate: u32,
    float: bool,
}

impl Audio {
    fn new(track: &Track) -> Result<Self> {
        let functions = functions().ok_or(E_FAIL)?;
        let transform = functions.decoder(track.codec)?;
        let (major, format) = formats(track.codec).ok_or(E_FAIL)?;
        // SAFETY: the attributes have the types that the documentation gives.
        unsafe {
            let input = functions.media_type()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &major)?;
            input.SetGUID(&MF_MT_SUBTYPE, &format)?;
            input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, track.sample_rate)?;
            input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, track.channels.max(1))?;
            if track.codec == Codec::Aac {
                input.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                // The end of a `HEAACWAVEINFO`: raw AAC of a profile that is not given.
                let mut data = [0, 0, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0].to_vec();
                data.extend_from_slice(&track.config);
                input.SetBlob(&MF_MT_USER_DATA, &data)?;
            } else {
                input.SetBlob(&MF_MT_USER_DATA, &track.config)?;
            }
            transform.SetInputType(0, &input, 0)?;
        }
        let mut audio = Self {
            transform: Transform { functions, transform, provides: false, size: 0 },
            channels: 0,
            rate: 0,
            float: true,
        };
        audio.choose_output()?;
        audio.transform.start()?;
        Ok(audio)
    }

    fn choose_output(&mut self) -> Result<()> {
        let is = |wanted: GUID| {
            // SAFETY: only reads an attribute.
            move |kind: &IMFMediaType| unsafe {
                kind.GetGUID(&MF_MT_SUBTYPE).is_ok_and(|format| format == wanted)
                    && (wanted == MFAudioFormat_Float
                        || kind.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE) == Ok(16))
            }
        };
        let float = self.transform.set_output(is(MFAudioFormat_Float));
        self.float = float.is_ok();
        let kind = match float {
            Ok(kind) => kind,
            Err(_) => self.transform.set_output(is(MFAudioFormat_PCM))?,
        };
        // SAFETY: only reads attributes.
        unsafe {
            self.channels = kind.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?;
            self.rate = kind.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
        }
        self.transform.look_at_output()
    }

    fn receive(&mut self, out: &mut Sound) -> Result<()> {
        loop {
            match self.transform.receive()? {
                Output::Sample(sample) => {
                    // SAFETY: the buffer says how long it is.
                    unsafe {
                        let buffer = sample.ConvertToContiguousBuffer()?;
                        let (mut start, mut length) = (std::ptr::null_mut(), 0);
                        buffer.Lock(&mut start, None, Some(&mut length))?;
                        let data = std::slice::from_raw_parts(start, length as usize);
                        if self.float {
                            out.samples.extend(
                                data.chunks_exact(4)
                                    .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap())),
                            );
                        } else {
                            out.samples.extend(data.chunks_exact(2).map(|bytes| {
                                f32::from(i16::from_le_bytes(bytes.try_into().unwrap())) / 32768.0
                            }));
                        }
                        buffer.Unlock()?;
                    }
                    (out.channels, out.rate) = (self.channels, self.rate);
                },
                Output::NewFormat => self.choose_output()?,
                Output::Nothing => return Ok(()),
            }
        }
    }

    fn send(&mut self, sample: &Sample, out: &mut Sound) -> Result<()> {
        let input = self.transform.functions.input(&sample.data, sample.pts, sample.duration)?;
        for _ in 0..8 {
            let taken = self.transform.send(&input)?;
            self.receive(out)?;
            if taken {
                return Ok(());
            }
        }
        Err(E_FAIL.into())
    }
}

impl AudioDecoder for Audio {
    fn decode(&mut self, sample: &Sample, out: &mut Sound) -> std::result::Result<(), Failed> {
        out.samples.clear();
        Ok(self.send(sample, out)?)
    }

    fn flush(&mut self) {
        let _ = self.transform.message(MFT_MESSAGE_COMMAND_FLUSH);
    }
}

pub fn video(
    track: &Track,
    by_processor: bool,
) -> std::result::Result<Box<dyn VideoDecoder>, Failed> {
    use_com();
    let about = format!("{:?}, {}x{}", track.codec, track.width, track.height);
    let device = functions().filter(|_| !by_processor).and_then(Device::get);
    if device.is_some() {
        match Video::new(track, device) {
            Ok(video) => {
                log::info!("The graphics card decodes {about}");
                return Ok(Box::new(video));
            },
            Err(error) => log::info!("The graphics card cannot decode {about}: {error}"),
        }
    }
    log::info!("The processor decodes {about}");
    Ok(Box::new(Video::new(track, None)?))
}

pub fn audio(track: &Track) -> std::result::Result<Box<dyn AudioDecoder>, Failed> {
    use_com();
    Ok(Box::new(Audio::new(track)?))
}

