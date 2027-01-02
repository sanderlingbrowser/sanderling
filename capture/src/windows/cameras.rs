//! Cameras through Media Foundation.

use std::ptr::null_mut;
use std::sync::mpsc::{Receiver, Sender};

use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::Properties::*;
use windows::Win32::Foundation::DEVPROPKEY;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, PCWSTR, PWSTR, Ref, Result, implement};

use super::{Ready, Worker, problem, problem_of};
use crate::mode::{LARGEST, Mode, nearest};
use crate::picture::nv12;
use crate::unpack::{Order, jpeg, yuv422};
use crate::{Device, Kind, Layout, OnEnd, OnPicture, Picture, Problem, Running, Wish, failed, now};

struct Found {
    activate: IMFActivate,
    device: Device,
}

/// This makes no contact with any of them.
fn find() -> Result<Vec<Found>> {
    // SAFETY: the list is freed, and what is in it belongs to the caller.
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let mut only = None;
        MFCreateAttributes(&mut only, 1)?;
        let source_type = &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE;
        let cameras = &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID;
        only.as_ref().unwrap().SetGUID(source_type, cameras)?;
        let (mut list, mut count) = (null_mut(), 0);
        MFEnumDeviceSources(only.as_ref(), &mut list, &mut count)?;
        let mut found: Vec<Found> = Vec::new();
        for at in 0..count as usize {
            let Some(activate) = list.add(at).read() else {
                continue;
            };
            let link = &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK;
            let Some(id) = text(&activate, link) else {
                continue;
            };
            let device = Device {
                group: group(&id).unwrap_or_default(),
                id,
                kind: Kind::Camera,
                label: text(&activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
                    .unwrap_or_else(|| "Camera".into()),
                is_default: found.is_empty(),
            };
            found.push(Found { activate, device });
        }
        CoTaskMemFree(Some(list.cast()));
        Ok(found)
    }
}

fn text(from: &IMFActivate, name: &GUID) -> Option<String> {
    let (mut text, mut length) = (PWSTR::null(), 0);
    // SAFETY: the text is copied and freed.
    unsafe {
        from.GetAllocatedString(name, &mut text, &mut length).ok()?;
        let copy = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

/// The thing that a camera is in, which has the same number as its microphone.
fn group(link: &str) -> Option<String> {
    let mut room = [0u16; 512];
    let mut size = size_of_val(&room) as u32;
    let mut kind = DEVPROPTYPE::default();
    let (mut node, mut container) = (0, GUID::zeroed());
    let done = |result: CONFIGRET| (result == CR_SUCCESS).then_some(());
    let (instance, group): (&DEVPROPKEY, &DEVPROPKEY) =
        (&DEVPKEY_Device_InstanceId, &DEVPKEY_Device_ContainerId);
    // SAFETY: there is room for as many bytes as is said. The name of the device ends with a zero.
    unsafe {
        let link = HSTRING::from(link);
        let bytes = Some(room.as_mut_ptr().cast());
        done(CM_Get_Device_Interface_PropertyW(
            &link, instance, &mut kind, bytes, &mut size, 0,
        ))?;
        let name = PCWSTR(room.as_ptr());
        done(CM_Locate_DevNodeW(
            &mut node,
            name,
            CM_LOCATE_DEVNODE_NORMAL,
        ))?;
        size = size_of::<GUID>() as u32;
        let bytes = Some((&raw mut container).cast());
        done(CM_Get_DevNode_PropertyW(
            node, group, &mut kind, bytes, &mut size, 0,
        ))?;
    }
    (kind == DEVPROP_TYPE_GUID).then(|| format!("{container:?}"))
}

pub fn devices() -> Vec<Device> {
    let found = find().unwrap_or_default();
    found.into_iter().map(|found| found.device).collect()
}

/// How pixels come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Packing {
    Nv12,
    Yuy2,
    Uyvy,
    Jpeg,
    /// Anything else, which Windows turns into Nv12.
    Other,
}

impl Packing {
    #[allow(non_upper_case_globals)]
    fn new(kind: GUID) -> Self {
        match kind {
            MFVideoFormat_NV12 => Self::Nv12,
            MFVideoFormat_YUY2 => Self::Yuy2,
            MFVideoFormat_UYVY => Self::Uyvy,
            MFVideoFormat_MJPG => Self::Jpeg,
            _ => Self::Other,
        }
    }
}

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Two numbers that Windows keeps in one.
fn two(from: &IMFMediaType, name: &GUID) -> (u32, u32) {
    // SAFETY: no preconditions.
    let both = unsafe { from.GetUINT64(name) }.unwrap_or(0);
    ((both >> 32) as u32, both as u32)
}

fn mode(from: &IMFMediaType, packing: Packing) -> Mode {
    let (width, height) = two(from, &MF_MT_FRAME_SIZE);
    let (pictures, seconds) = two(from, &MF_MT_FRAME_RATE);
    Mode {
        width,
        height,
        frame_rate: f64::from(pictures) / f64::from(seconds.max(1)),
        is_packed: matches!(packing, Packing::Jpeg | Packing::Other),
    }
}

/// What comes from Windows' threads. Samples may be used from any.
struct Given(HRESULT, u32, Option<IMFSample>);

// SAFETY: see above.
unsafe impl Send for Given {}

#[implement(IMFSourceReaderCallback)]
struct Callback(Sender<Option<Given>>);

impl IMFSourceReaderCallback_Impl for Callback_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _: u32,
        flags: u32,
        _: i64,
        sample: Ref<IMFSample>,
    ) -> Result<()> {
        let given = Given(status, flags, sample.cloned());
        // Nobody listens any more when it stops.
        let _ = self.0.send(Some(given));
        Ok(())
    }

    fn OnFlush(&self, _: u32) -> Result<()> {
        Ok(())
    }

    fn OnEvent(&self, _: u32, _: Ref<IMFMediaEvent>) -> Result<()> {
        Ok(())
    }
}

struct Stream {
    source: IMFMediaSource,
    reader: IMFSourceReader,
    packing: Packing,
    width: u32,
    height: u32,
    stride: usize,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: no preconditions. The second turns the camera off, whoever still knows it.
        unsafe {
            let _ = self.reader.Flush(STREAM);
            let _ = self.source.Shutdown();
        }
    }
}

/// Turns a source off again if it could not be used.
struct Shutdown(Option<IMFMediaSource>);

impl Drop for Shutdown {
    fn drop(&mut self) {
        if let Some(source) = self.0.take() {
            // SAFETY: no preconditions.
            let _ = unsafe { source.Shutdown() };
        }
    }
}

pub fn open(
    id: Option<&str>,
    wish: Wish,
    on_picture: OnPicture,
    on_end: OnEnd,
) -> std::result::Result<(Mode, Running), Problem> {
    let id = id.map(str::to_owned);
    let (mode, worker) =
        Worker::start(
            "Camera",
            move |ready: Ready<Mode>, sender, receiver| match Stream::open(
                id.as_deref(),
                wish,
                sender,
            ) {
                Ok((mode, stream)) => {
                    let _ = ready.send(Ok(mode));
                    stream.run(receiver, on_picture, on_end);
                }
                Err(problem) => drop(ready.send(Err(problem))),
            },
        )?;
    Ok((mode, Box::new(worker)))
}

impl Stream {
    fn open(
        id: Option<&str>,
        wish: Wish,
        sender: Sender<Option<Given>>,
    ) -> std::result::Result<(Mode, Self), Problem> {
        let mut cameras = find().map_err(problem)?.into_iter();
        // Only what was listed is opened, whatever the id says.
        let found = cameras.find(|found| id.is_none_or(|id| found.device.id == id));
        let found = found.ok_or(Problem::NotFound)?;
        Self::start(&found.activate, wish, sender)
            .map_err(problem)?
            .ok_or_else(|| failed("no mode that we know"))
    }

    fn start(
        activate: &IMFActivate,
        wish: Wish,
        sender: Sender<Option<Given>>,
    ) -> Result<Option<(Mode, Self)>> {
        // SAFETY: only calls of objects that are there.
        unsafe {
            let source: IMFMediaSource = activate.ActivateObject()?;
            let mut off = Shutdown(Some(source.clone()));
            let mut wishes = None;
            MFCreateAttributes(&mut wishes, 2)?;
            let wishes = wishes.unwrap();
            let callback: IMFSourceReaderCallback = Callback(sender).into();
            let callback: IUnknown = callback.into();
            wishes.SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &callback)?;
            wishes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            let reader = MFCreateSourceReaderFromMediaSource(&source, &wishes)?;

            let mut kinds = Vec::new();
            // Drivers that never stop answering are cut off.
            for at in 0..2000 {
                let Ok(kind) = reader.GetNativeMediaType(STREAM, at) else {
                    break;
                };
                let packing = Packing::new(kind.GetGUID(&MF_MT_SUBTYPE)?);
                kinds.push((mode(&kind, packing), packing, kind));
            }
            let modes: Vec<Mode> = kinds.iter().map(|(mode, ..)| *mode).collect();
            let Some(place) = nearest(&modes, wish) else {
                return Ok(None);
            };
            let (_, packing, kind) = kinds.swap_remove(place);
            if packing == Packing::Other {
                let other = MFCreateMediaType()?;
                other.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                other.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
                for name in [&MF_MT_FRAME_SIZE, &MF_MT_FRAME_RATE] {
                    other.SetUINT64(name, kind.GetUINT64(name)?)?;
                }
                reader.SetCurrentMediaType(STREAM, None, &other)?;
            } else {
                reader.SetCurrentMediaType(STREAM, None, &kind)?;
            }
            let real = reader.GetCurrentMediaType(STREAM)?;
            let mode = mode(&real, packing);
            let (width, height) = (mode.width, mode.height);
            if !(2..=LARGEST).contains(&width) || !(2..=LARGEST).contains(&height) {
                return Ok(None);
            }
            let least = match packing {
                Packing::Yuy2 | Packing::Uyvy => width.next_multiple_of(2) * 2,
                _ => width.next_multiple_of(2),
            };
            let stride = real.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(0);
            // It is negative for pictures that are upside down, which none of ours are.
            let stride = if (least..LARGEST * 8).contains(&stride) {
                stride
            } else {
                least
            };
            reader.ReadSample(STREAM, 0, None, None, None, None)?;
            off.0 = None;
            let stream = Self {
                source,
                reader,
                packing,
                width,
                height,
                stride: stride as usize,
            };
            Ok(Some((mode, stream)))
        }
    }

    fn run(self, receiver: Receiver<Option<Given>>, mut on_picture: OnPicture, on_end: OnEnd) {
        let is_over = MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0;
        while let Ok(Some(Given(status, flags, sample))) = receiver.recv() {
            let time = now();
            let result = if status.is_err() {
                Err(problem_of(status))
            } else if flags & is_over as u32 != 0 {
                Err(Problem::NotFound)
            } else {
                // A broken picture is left out. Asking for the next fails if the camera is gone.
                if let Some(data) = sample.and_then(|sample| self.read(&sample)) {
                    on_picture(Picture {
                        width: self.width,
                        height: self.height,
                        layout: Layout::Nv12,
                        data,
                        time,
                    });
                }
                // SAFETY: no preconditions.
                unsafe { self.reader.ReadSample(STREAM, 0, None, None, None, None) }
                    .map_err(problem)
            };
            if let Err(problem) = result {
                // The camera is let go before anybody hears of it.
                drop(self);
                return on_end(problem);
            }
        }
    }

    fn read(&self, sample: &IMFSample) -> Option<Vec<u8>> {
        // SAFETY: the bytes are there until `Unlock`.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer().ok()?;
            let (mut data, mut length) = (null_mut(), 0);
            buffer.Lock(&mut data, None, Some(&mut length)).ok()?;
            let picture = if data.is_null() {
                None
            } else {
                self.unpack(std::slice::from_raw_parts(data, length as usize))
            };
            let _ = buffer.Unlock();
            picture
        }
    }

    fn unpack(&self, data: &[u8]) -> Option<Vec<u8>> {
        let (width, height, stride) = (self.width, self.height, self.stride);
        match self.packing {
            Packing::Nv12 | Packing::Other => {
                let colors = data.get(stride * height as usize..)?;
                nv12((data, stride), (colors, stride), width, height)
            }
            Packing::Yuy2 => yuv422(data, stride, width, height, Order::Yuyv),
            Packing::Uyvy => yuv422(data, stride, width, height, Order::Uyvy),
            Packing::Jpeg => jpeg(data, width, height),
        }
    }
}
