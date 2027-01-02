//! Cameras through Video4Linux.

use std::ffi::{CString, c_ulong, c_void};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Component, Path, PathBuf};
use std::ptr::null_mut;

use super::wake::{Sleeper, Thread, Woken};
use crate::mode::{LARGEST, Mode, nearest};
use crate::picture::{nv12, rows};
use crate::unpack::{Order, jpeg, yuv422};
use crate::{Device, Kind, Layout, OnEnd, OnPicture, Picture, Problem, Running, Wish, failed, now};

/// Under this folder, udev keeps names that stay the same.
const NAMES: &str = "/dev/v4l";

struct Found {
    node: PathBuf,
    device: Device,
}

/// This opens none of them, as some wake up from it.
fn find() -> Vec<Found> {
    let mut names = Vec::new();
    // Those by id come first. Two of the same kind without a serial number have the same.
    for folder in ["by-id", "by-path"] {
        let Ok(files) = fs::read_dir(Path::new(NAMES).join(folder)) else {
            continue;
        };
        for file in files.flatten() {
            if let Ok(node) = file.path().canonicalize() {
                names.push((format!("{folder}/{}", file.file_name().display()), node));
            }
        }
    }
    let Ok(files) = fs::read_dir("/sys/class/video4linux") else {
        return Vec::new();
    };
    let mut found: Vec<(u32, Found)> = files
        .flatten()
        .filter_map(|file| {
            let name = file.file_name().into_string().ok()?;
            let number = name.strip_prefix("video")?.parse().ok()?;
            let about = file.path();
            if !is_camera(&about) {
                return None;
            }
            let node = Path::new("/dev").join(&name);
            let id = names.iter().find(|(_, other)| *other == node);
            let id = id.map_or_else(|| name.clone(), |(id, _)| id.clone());
            let label = fs::read_to_string(about.join("name")).unwrap_or_default();
            // Drivers write the same name twice, with a colon.
            let label = label.trim();
            let label = match label.split_once(": ") {
                Some((first, second)) if first.starts_with(second) => first,
                _ => label,
            };
            let label = if label.is_empty() { "Camera" } else { label };
            let group = about.join("device").canonicalize();
            let device = Device {
                id,
                kind: Kind::Camera,
                label: label.into(),
                group: group.map(|path| thing(&path)).unwrap_or_default(),
                is_default: false,
            };
            Some((number, Found { node, device }))
        })
        .collect();
    found.sort_by_key(|(number, _)| *number);
    let mut found: Vec<Found> = found.into_iter().map(|(_, found)| found).collect();
    if let Some(first) = found.first_mut() {
        first.device.is_default = true;
    }
    found
}

/// Many cameras have a second file that gives no pictures, and there are other video devices.
fn is_camera(about: &Path) -> bool {
    let number = fs::read_to_string(about.join("dev")).unwrap_or_default();
    // What udev found out when the device came.
    if let Ok(notes) = fs::read_to_string(format!("/run/udev/data/c{}", number.trim()))
        && let Some(can) = notes
            .lines()
            .find_map(|line| line.strip_prefix("E:ID_V4L_CAPABILITIES="))
    {
        return can.split(':').any(|can| can == "capture");
    }
    fs::read_to_string(about.join("index")).is_ok_and(|index| index.trim() == "0")
}

/// The folder of the thing that a part belongs to. A USB device has a folder such as `1-2`, and
/// its camera and its microphone have `1-2:1.0` and `1-2:1.2` in there.
pub fn thing(path: &Path) -> String {
    let mut thing = PathBuf::new();
    for part in path.components() {
        if let Component::Normal(part) = part
            && let Some((device, _)) = part.to_str().and_then(|part| part.split_once(':'))
            && thing.file_name().is_some_and(|last| last == device)
        {
            break;
        }
        thing.push(part);
    }
    thing.display().to_string()
}

pub fn devices() -> Vec<Device> {
    find().into_iter().map(|found| found.device).collect()
}

/// The structures of `linux/videodev2.h`, as far as they are used here.
mod raw {
    pub const CAPTURE: u32 = 1;
    pub const MMAP: u32 = 1;
    pub const DISCRETE: u32 = 1;
    pub const BROKEN: u32 = 0x40;

    #[repr(C)]
    pub struct Description {
        pub index: u32,
        pub kind: u32,
        pub flags: u32,
        pub text: [u8; 32],
        pub format: u32,
        pub code: u32,
        pub reserved: [u32; 3],
    }

    #[repr(C)]
    pub struct Size {
        pub index: u32,
        pub format: u32,
        pub kind: u32,
        /// Width and height, or for each: least, most, step.
        pub values: [u32; 6],
        pub reserved: [u32; 2],
    }

    #[repr(C)]
    pub struct Interval {
        pub index: u32,
        pub format: u32,
        pub width: u32,
        pub height: u32,
        pub kind: u32,
        /// Seconds as a fraction, or: shortest, longest, step.
        pub values: [u32; 6],
        pub reserved: [u32; 2],
    }

    #[repr(C, align(8))]
    pub struct Format {
        pub kind: u32,
        pub gap: u32,
        pub width: u32,
        pub height: u32,
        pub format: u32,
        pub field: u32,
        pub stride: u32,
        pub size: u32,
        pub rest: [u32; 44],
    }

    #[repr(C)]
    pub struct Pace {
        pub kind: u32,
        pub capability: u32,
        pub mode: u32,
        pub interval: [u32; 2],
        pub rest: [u32; 46],
    }

    #[repr(C)]
    pub struct Request {
        pub count: u32,
        pub kind: u32,
        pub memory: u32,
        pub rest: [u32; 2],
    }

    #[repr(C)]
    pub struct Buffer {
        pub index: u32,
        pub kind: u32,
        pub used: u32,
        pub flags: u32,
        pub field: u32,
        pub time: libc::timeval,
        pub code: [u32; 4],
        pub sequence: u32,
        pub memory: u32,
        /// An address in other kinds of memory.
        pub offset: libc::c_ulong,
        pub length: u32,
        pub rest: [u32; 2],
    }

    // Their sizes are part of the numbers of the calls.
    const _: () = {
        assert!(size_of::<Description>() == 64);
        assert!(size_of::<Size>() == 44);
        assert!(size_of::<Interval>() == 52);
        assert!(size_of::<Pace>() == 204);
        assert!(size_of::<Request>() == 20);
        #[cfg(target_pointer_width = "64")]
        assert!(size_of::<Format>() == 208 && size_of::<Buffer>() == 88);
    };
}

/// Calls of the camera's driver, by their numbers.
#[derive(Clone, Copy)]
struct Call(u32);

impl Call {
    const fn new<T>(directions: u32, number: u32) -> Self {
        Self(directions << 30 | (size_of::<T>() as u32) << 16 | (b'V' as u32) << 8 | number)
    }
}

const FORMATS: Call = Call::new::<raw::Description>(3, 2);
const SET_FORMAT: Call = Call::new::<raw::Format>(3, 5);
const REQUEST: Call = Call::new::<raw::Request>(3, 8);
const QUERY: Call = Call::new::<raw::Buffer>(3, 9);
const GIVE: Call = Call::new::<raw::Buffer>(3, 15);
const TAKE: Call = Call::new::<raw::Buffer>(3, 17);
const START: Call = Call::new::<i32>(1, 18);
const STOP: Call = Call::new::<i32>(1, 19);
const SET_PACE: Call = Call::new::<raw::Pace>(3, 22);
const SIZES: Call = Call::new::<raw::Size>(3, 74);
const INTERVALS: Call = Call::new::<raw::Interval>(3, 75);

fn call<T>(camera: &OwnedFd, call: Call, value: &mut T) -> io::Result<()> {
    debug_assert_eq!(call.0 >> 16 & 0x3fff, size_of::<T>() as u32);
    loop {
        // SAFETY: the number says how large the structure is, and those that hold addresses are
        // only used for the driver's own memory.
        let result = unsafe {
            let number = call.0 as c_ulong;
            libc::ioctl(camera.as_raw_fd(), number as _, std::ptr::from_mut(value))
        };
        if result >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn zeroed<T>() -> T {
    // SAFETY: only for the structures above, which are numbers throughout.
    unsafe { std::mem::zeroed() }
}

fn problem(error: io::Error) -> Problem {
    match error.raw_os_error() {
        Some(libc::EACCES | libc::EPERM) => Problem::Denied,
        Some(libc::ENOENT | libc::ENODEV | libc::ENXIO) => Problem::NotFound,
        Some(libc::EBUSY) => Problem::Busy,
        _ => failed(error),
    }
}

/// How pixels come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Packing {
    Nv12,
    I420,
    Yuyv,
    Uyvy,
    Jpeg,
}

impl Packing {
    fn new(format: u32) -> Option<Self> {
        Some(match &format.to_le_bytes() {
            b"NV12" => Self::Nv12,
            b"YU12" => Self::I420,
            b"YUYV" => Self::Yuyv,
            b"UYVY" => Self::Uyvy,
            b"MJPG" | b"JPEG" => Self::Jpeg,
            _ => return None,
        })
    }

    fn unpack(self, data: &[u8], width: u32, height: u32, stride: usize) -> Option<Vec<u8>> {
        let bright = stride * height as usize;
        match self {
            Self::Nv12 => nv12((data, stride), (data.get(bright..)?, stride), width, height),
            Self::I420 => {
                let (half, count) = (width.div_ceil(2) as usize, height.div_ceil(2) as usize);
                let mut whole = Vec::with_capacity(Layout::I420.size(width, height));
                rows(data, stride, width as usize, height as usize, &mut whole)?;
                let gap = stride.div_ceil(2);
                for plane in 0..2 {
                    let data = data.get(bright + plane * gap * count..)?;
                    rows(data, gap, half, count, &mut whole)?;
                }
                Some(whole)
            }
            Self::Yuyv => yuv422(data, stride, width, height, Order::Yuyv),
            Self::Uyvy => yuv422(data, stride, width, height, Order::Uyvy),
            Self::Jpeg => jpeg(data, width, height),
        }
    }
}

/// All modes, and the format of each. Drivers that never stop answering are cut off.
fn modes(camera: &OwnedFd, wish: Wish) -> Vec<(Mode, u32)> {
    let mut modes = Vec::new();
    for index in 0..64 {
        let mut about: raw::Description = zeroed();
        (about.index, about.kind) = (index, raw::CAPTURE);
        if call(camera, FORMATS, &mut about).is_err() {
            break;
        }
        let Some(packing) = Packing::new(about.format) else {
            continue;
        };
        for index in 0..256 {
            let mut size: raw::Size = zeroed();
            (size.index, size.format) = (index, about.format);
            if call(camera, SIZES, &mut size).is_err() {
                break;
            }
            let [a, b, ..] = size.values;
            let (width, height) = if size.kind == raw::DISCRETE {
                (a, b)
            } else {
                let [least, most, step, least_down, most_down, step_down] = size.values;
                (
                    step_to(wish.width, least, most, step),
                    step_to(wish.height, least_down, most_down, step_down),
                )
            };
            for frame_rate in rates(camera, about.format, width, height, wish) {
                let is_packed = packing == Packing::Jpeg;
                let mode = Mode {
                    width,
                    height,
                    frame_rate,
                    is_packed,
                };
                modes.push((mode, about.format));
            }
            if size.kind != raw::DISCRETE {
                break;
            }
        }
    }
    modes
}

fn step_to(wanted: u32, least: u32, most: u32, step: u32) -> u32 {
    let wanted = wanted.clamp(least, most.max(least));
    wanted - (wanted - least) % step.max(1)
}

fn rates(camera: &OwnedFd, format: u32, width: u32, height: u32, wish: Wish) -> Vec<f64> {
    let rate = |seconds: [u32; 2]| f64::from(seconds[1]) / f64::from(seconds[0].max(1));
    let mut rates = Vec::new();
    for index in 0..64 {
        let mut interval: raw::Interval = zeroed();
        (interval.index, interval.format) = (index, format);
        (interval.width, interval.height) = (width, height);
        if call(camera, INTERVALS, &mut interval).is_err() {
            break;
        }
        let [a, b, c, d, ..] = interval.values;
        if interval.kind == raw::DISCRETE {
            rates.push(rate([a, b]));
        } else {
            let (fastest, slowest) = (rate([a, b]), rate([c, d]));
            rates.push(wish.frame_rate.clamp(slowest.min(fastest), fastest));
            break;
        }
    }
    if rates.is_empty() {
        // It does not say.
        rates.push(30.0);
    }
    rates
}

/// Memory of the driver that pictures come in.
struct Shared {
    address: *mut c_void,
    length: usize,
}

// SAFETY: it stays where it is, whichever thread looks at it.
unsafe impl Send for Shared {}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: it was mapped with this length, and nobody has a reference any more.
        unsafe { libc::munmap(self.address, self.length) };
    }
}

struct Stream {
    buffers: Vec<Shared>,
    camera: OwnedFd,
    packing: Packing,
    width: u32,
    height: u32,
    stride: usize,
}

pub fn open(
    id: Option<&str>,
    wish: Wish,
    on_picture: OnPicture,
    on_end: OnEnd,
) -> Result<(Mode, Running), Problem> {
    let mut cameras = find().into_iter();
    // Only what was listed is opened, whatever the id says.
    let found = cameras.find(|found| id.is_none_or(|id| found.device.id == id));
    let node = found.ok_or(Problem::NotFound)?.node;
    let node = CString::new(node.into_os_string().into_encoded_bytes()).map_err(failed)?;
    let flags = libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: the name ends with a zero, and the file belongs to nobody else.
    let camera = unsafe {
        let file = libc::open(node.as_ptr(), flags);
        if file < 0 {
            return Err(problem(io::Error::last_os_error()));
        }
        OwnedFd::from_raw_fd(file)
    };
    let (mode, stream) = Stream::start(camera, wish)?;
    let thread = Thread::new("Camera", move |sleeper| {
        stream.run(&sleeper, on_picture, on_end)
    })?;
    Ok((mode, Box::new(thread)))
}

impl Stream {
    fn start(camera: OwnedFd, wish: Wish) -> Result<(Mode, Self), Problem> {
        let modes = modes(&camera, wish);
        let only: Vec<Mode> = modes.iter().map(|(mode, _)| *mode).collect();
        let place = nearest(&only, wish).ok_or_else(|| failed("no mode that we know"))?;
        let (mut mode, format) = modes[place];

        let mut set: raw::Format = zeroed();
        (set.kind, set.format, set.field) = (raw::CAPTURE, format, 1);
        (set.width, set.height) = (mode.width, mode.height);
        call(&camera, SET_FORMAT, &mut set).map_err(problem)?;
        // The driver may have changed anything.
        let packing = Packing::new(set.format).ok_or_else(|| failed("another format"))?;
        if !(2..=LARGEST).contains(&set.width) || !(2..=LARGEST).contains(&set.height) {
            return Err(failed("a strange size"));
        }
        (mode.width, mode.height) = (set.width, set.height);
        let least = match packing {
            Packing::Nv12 | Packing::I420 | Packing::Jpeg => set.width,
            Packing::Yuyv | Packing::Uyvy => set.width.next_multiple_of(2) * 2,
        };
        let stride = set.stride.clamp(least, LARGEST * 8) as usize;

        let mut pace: raw::Pace = zeroed();
        pace.kind = raw::CAPTURE;
        pace.interval = [1000, (mode.frame_rate * 1000.0).round() as u32];
        // Not all can do this, and those that can say what it has become.
        if call(&camera, SET_PACE, &mut pace).is_ok() && pace.interval.iter().all(|part| *part > 0)
        {
            mode.frame_rate = f64::from(pace.interval[1]) / f64::from(pace.interval[0]);
        }

        let mut request: raw::Request = zeroed();
        (request.count, request.kind, request.memory) = (4, raw::CAPTURE, raw::MMAP);
        call(&camera, REQUEST, &mut request).map_err(problem)?;
        let mut stream = Self {
            buffers: Vec::new(),
            camera,
            packing,
            width: mode.width,
            height: mode.height,
            stride,
        };
        for index in 0..request.count.min(32) {
            stream.map(index).map_err(problem)?;
        }
        if stream.buffers.is_empty() {
            return Err(failed("no memory for pictures"));
        }
        let mut kind = raw::CAPTURE as i32;
        call(&stream.camera, START, &mut kind).map_err(problem)?;
        Ok((mode, stream))
    }

    fn buffer(index: u32) -> raw::Buffer {
        let mut buffer: raw::Buffer = zeroed();
        (buffer.index, buffer.kind, buffer.memory) = (index, raw::CAPTURE, raw::MMAP);
        buffer
    }

    fn map(&mut self, index: u32) -> io::Result<()> {
        let mut buffer = Self::buffer(index);
        call(&self.camera, QUERY, &mut buffer)?;
        let length = buffer.length as usize;
        // SAFETY: a new place for the driver's memory. Other programs cannot write there.
        let address = unsafe {
            let (access, file) = (libc::PROT_READ | libc::PROT_WRITE, self.camera.as_raw_fd());
            libc::mmap(
                null_mut(),
                length,
                access,
                libc::MAP_SHARED,
                file,
                buffer.offset as _,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        self.buffers.push(Shared { address, length });
        call(&self.camera, GIVE, &mut buffer)
    }

    fn run(self, sleeper: &Sleeper, mut on_picture: OnPicture, on_end: OnEnd) {
        loop {
            if sleeper.wait(self.camera.as_raw_fd(), None) == Woken::Stopped {
                return;
            }
            match self.next() {
                Ok(Some(picture)) => on_picture(picture),
                Ok(None) => {}
                Err(error) => {
                    // The camera is let go before anybody hears of it.
                    drop(self);
                    return on_end(problem(error));
                }
            }
        }
    }

    fn next(&self) -> io::Result<Option<Picture>> {
        let mut buffer = Self::buffer(0);
        match call(&self.camera, TAKE, &mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            result => result?,
        }
        let time = now();
        let shared = self
            .buffers
            .get(buffer.index as usize)
            .ok_or(io::ErrorKind::InvalidData)?;
        let used = match buffer.used as usize {
            // Some drivers leave it out.
            0 => shared.length,
            used => used.min(shared.length),
        };
        // Some mark pictures of which a part is missing.
        let is_whole = buffer.flags & raw::BROKEN == 0;
        // SAFETY: the driver does not write there until it gets the buffer back.
        let data = unsafe { std::slice::from_raw_parts(shared.address.cast::<u8>(), used) };
        let unpack = || {
            self.packing
                .unpack(data, self.width, self.height, self.stride)
        };
        let picture = is_whole.then(unpack).flatten().map(|data| Picture {
            width: self.width,
            height: self.height,
            layout: match self.packing {
                Packing::I420 => Layout::I420,
                _ => Layout::Nv12,
            },
            data,
            time,
        });
        call(&self.camera, GIVE, &mut buffer)?;
        Ok(picture)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let mut kind = raw::CAPTURE as i32;
        let _ = call(&self.camera, STOP, &mut kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As `linux/videodev2.h` gives them for processors with 64 bits.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn calls() {
        assert_eq!(FORMATS.0, 0xc040_5602);
        assert_eq!(SET_FORMAT.0, 0xc0d0_5605);
        assert_eq!(REQUEST.0, 0xc014_5608);
        assert_eq!(QUERY.0, 0xc058_5609);
        assert_eq!(GIVE.0, 0xc058_560f);
        assert_eq!(TAKE.0, 0xc058_5611);
        assert_eq!(START.0, 0x4004_5612);
        assert_eq!(STOP.0, 0x4004_5613);
        assert_eq!(SET_PACE.0, 0xc0cc_5616);
        assert_eq!(SIZES.0, 0xc02c_564a);
        assert_eq!(INTERVALS.0, 0xc034_564b);
        assert_eq!(std::mem::offset_of!(raw::Format, width), 8);
        assert_eq!(std::mem::offset_of!(raw::Pace, interval), 12);
        assert_eq!(std::mem::offset_of!(raw::Buffer, time), 24);
        assert_eq!(std::mem::offset_of!(raw::Buffer, memory), 60);
        assert_eq!(std::mem::offset_of!(raw::Buffer, offset), 64);
        assert_eq!(std::mem::offset_of!(raw::Buffer, length), 72);
    }

    #[test]
    fn things() {
        let usb = "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-2";
        assert_eq!(thing(Path::new(&format!("{usb}/1-2:1.0"))), usb);
        assert_eq!(thing(Path::new(&format!("{usb}/1-2:1.2/sound/card1"))), usb);
        let pci = "/sys/devices/pci0000:00/0000:00:1f.3";
        assert_eq!(thing(Path::new(pci)), pci);
    }

    #[test]
    fn steps() {
        assert_eq!(step_to(1000, 48, 4096, 16), 992);
        assert_eq!(step_to(10, 48, 4096, 16), 48);
        assert_eq!(step_to(9999, 48, 4096, 0), 4096);
        assert_eq!(step_to(5, 10, 4, 2), 10);
    }

    #[test]
    fn layouts() {
        // Four by two pixels, in rows of six bytes.
        let bright = [1, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0];
        let nv12 = [&bright[..], &[9, 10, 11, 12, 0, 0]].concat();
        let data = Packing::Nv12.unpack(&nv12, 4, 2, 6).unwrap();
        assert_eq!(data, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(Packing::Nv12.unpack(&nv12[..14], 4, 2, 6), None);
        let i420 = [&bright[..], &[9, 10, 0, 11, 12, 0]].concat();
        let data = Packing::I420.unpack(&i420, 4, 2, 6).unwrap();
        assert_eq!(data, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(Packing::I420.unpack(&i420[..12], 4, 2, 6), None);
    }
}
