//! Screens and windows through Windows.Graphics.Capture. It draws a yellow border around what is
//! captured, which is Windows' own way to tell the user, so it stays.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Interface, Result, factory};

use super::{Ready, Worker, apart, drawn, problem};
use crate::picture::bgra;
use crate::repeat::Repeat;
use crate::unpack::shrink;
use crate::{
    Layout, OnEnd, OnPicture, Picture, Problem, Running, Source, SourceKind, Wish, failed, now,
};

const SCREEN: &str = "windows-screen:";
const WINDOW: &str = "windows-window:";

struct Monitor {
    handle: isize,
    /// Such as `\\.\DISPLAY1`.
    name: String,
    place: RECT,
    is_main: bool,
}

fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn add(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        let mut about = MONITORINFOEXW::default();
        about.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: the list is the one below, and the structure says how large it is.
        unsafe {
            if GetMonitorInfoW(monitor, (&raw mut about).cast()).as_bool() {
                (*(list.0 as *mut Vec<Monitor>)).push(Monitor {
                    handle: monitor.0 as isize,
                    name: text(&about.szDevice),
                    place: about.monitorInfo.rcMonitor,
                    is_main: about.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                });
            }
        }
        true.into()
    }
    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY: this calls back only until it returns.
    unsafe {
        let data = LPARAM(&raw mut list as isize);
        let _ = EnumDisplayMonitors(None, None, Some(add), data);
    }
    list.sort_by(|a, b| (!a.is_main, &a.name).cmp(&(!b.is_main, &b.name)));
    list
}

fn text(letters: &[u16]) -> String {
    let end = letters.iter().position(|letter| *letter == 0);
    String::from_utf16_lossy(&letters[..end.unwrap_or(letters.len())])
}

/// Those that a person would call windows, with their titles.
fn windows() -> Vec<(isize, String)> {
    unsafe extern "system" fn add(window: HWND, list: LPARAM) -> BOOL {
        // SAFETY: the list is the one below.
        unsafe {
            if let Some(title) = title(window) {
                (*(list.0 as *mut Vec<(isize, String)>)).push((window.0 as isize, title));
            }
        }
        true.into()
    }
    let mut list: Vec<(isize, String)> = Vec::new();
    // SAFETY: this calls back only until it returns.
    unsafe {
        let data = LPARAM(&raw mut list as isize);
        let _ = EnumWindows(Some(add), data);
    }
    list
}

fn title(window: HWND) -> Option<String> {
    // SAFETY: Windows checks whether there is such a window.
    unsafe {
        if !IsWindowVisible(window).as_bool()
            || IsIconic(window).as_bool()
            || window == GetShellWindow()
        {
            return None;
        }
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        let has_owner = GetWindow(window, GW_OWNER).is_ok_and(|owner| !owner.is_invalid());
        if style & WS_EX_TOOLWINDOW.0 != 0 || (has_owner && style & WS_EX_APPWINDOW.0 == 0) {
            return None;
        }
        // On another desktop, or an app that sleeps.
        let mut cloaked = 0u32;
        let size = size_of::<u32>() as u32;
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size);
        if cloaked != 0 {
            return None;
        }
        // Unlike the usual function, this does not wait for the window, which may be our own.
        let mut letters = [0; 512];
        InternalGetWindowText(window, &mut letters);
        Some(text(&letters)).filter(|title| !title.is_empty())
    }
}

/// What an id stands for.
#[derive(Clone, Copy)]
enum Target {
    Screen(isize, RECT),
    Window(isize),
}

impl Target {
    fn find(id: &str) -> Option<Self> {
        if let Some(name) = id.strip_prefix(SCREEN) {
            let monitor = monitors()
                .into_iter()
                .find(|monitor| monitor.name == name)?;
            return Some(Self::Screen(monitor.handle, monitor.place));
        }
        let window = id.strip_prefix(WINDOW)?.parse().ok()?;
        // Only what was in the list.
        let is_listed = windows().iter().any(|(other, _)| *other == window);
        is_listed.then_some(Self::Window(window))
    }

    fn kind(self) -> SourceKind {
        match self {
            Self::Screen(..) => SourceKind::Screen,
            Self::Window(_) => SourceKind::Window,
        }
    }

    fn is_there(self) -> bool {
        match self {
            Self::Screen(handle, _) => monitors().iter().any(|monitor| monitor.handle == handle),
            // SAFETY: Windows checks it.
            Self::Window(window) => unsafe { IsWindow(Some(HWND(window as _))) }.as_bool(),
        }
    }

    fn draw(self, wish: Wish) -> Option<Picture> {
        let time = now();
        let (data, width, height) = match self {
            Self::Screen(_, place) => drawn::screen(&place, wish),
            Self::Window(window) => drawn::window(HWND(window as _), wish),
        }?;
        Some(Picture {
            width,
            height,
            layout: Layout::Bgra,
            data,
            time,
        })
    }

    fn item(self) -> Result<GraphicsCaptureItem> {
        let items = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        // SAFETY: Windows checks whether there are such.
        unsafe {
            match self {
                Self::Screen(monitor, _) => items.CreateForMonitor(HMONITOR(monitor as _)),
                Self::Window(window) => items.CreateForWindow(HWND(window as _)),
            }
        }
    }
}

pub fn sources(previews: bool) -> std::result::Result<Vec<Source>, Problem> {
    let small = Wish {
        width: 320,
        height: 320,
        frame_rate: 1.0,
    };
    let source = |id, target: Target, title| Source {
        id,
        kind: target.kind(),
        title,
        preview: previews.then(|| target.draw(small)).flatten(),
        system_asks: false,
    };
    let monitors = monitors();
    let count = monitors.len();
    let screens = monitors.into_iter().enumerate().map(|(at, monitor)| {
        let title = match count {
            1 => "Screen".into(),
            _ => format!("Screen {}", at + 1),
        };
        let target = Target::Screen(monitor.handle, monitor.place);
        source(format!("{SCREEN}{}", monitor.name), target, title)
    });
    let mut sources: Vec<Source> = screens.collect();
    sources.extend(
        windows().into_iter().map(|(window, title)| {
            source(format!("{WINDOW}{window}"), Target::Window(window), title)
        }),
    );
    Ok(sources)
}

pub fn open(
    id: &str,
    wish: Wish,
    show_cursor: bool,
    on_picture: OnPicture,
    on_end: OnEnd,
) -> std::result::Result<(Option<SourceKind>, Running), Problem> {
    let target = Target::find(id).ok_or(Problem::NotFound)?;
    let is_supported = apart(|| GraphicsCaptureSession::IsSupported().unwrap_or(false));
    let running: Running = if is_supported == Some(true) {
        let run = move |ready: Ready<()>, sender, receiver| match Stream::open(
            target,
            show_cursor,
            sender,
        ) {
            Ok(stream) => {
                let _ = ready.send(Ok(()));
                stream.run(receiver, wish, on_picture, on_end);
            }
            Err(error) => drop(ready.send(Err(problem(error)))),
        };
        Box::new(Worker::start("Screen", run)?.1)
    } else {
        Box::new(draw_again(target, wish, on_picture, on_end)?)
    };
    Ok((Some(target.kind()), running))
}

/// Before Windows 10 1903. This way there is no cursor.
fn draw_again(
    target: Target,
    wish: Wish,
    mut on_picture: OnPicture,
    on_end: OnEnd,
) -> std::result::Result<Repeat, Problem> {
    let mut on_end = Some(on_end);
    let mut last: Option<Picture> = None;
    Repeat::new("Screen", wish.frame_rate.min(30.0), move |_| {
        if !target.is_there() {
            if let Some(on_end) = on_end.take() {
                on_end(Problem::NotFound);
            }
            return false;
        }
        let Some(picture) = target.draw(wish) else {
            return true;
        };
        // One that is the same comes once a second.
        let is_old = last.as_ref().is_some_and(|last| {
            (picture.time - last.time).as_secs() == 0 && last.data == picture.data
        });
        if !is_old {
            on_picture(picture.clone());
            last = Some(picture);
        }
        true
    })
}

enum Event {
    Picture,
    Closed,
}

struct Stream {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// The same device as the other interface knows it.
    outer: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    size: SizeInt32,
    session: GraphicsCaptureSession,
    item: GraphicsCaptureItem,
    closed: i64,
    /// Memory that the processor can read, and its size.
    readable: Option<(ID3D11Texture2D, u32, u32)>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // The border goes with the session.
        let _ = self.session.Close();
        let _ = self.pool.Close();
        let _ = self.item.RemoveClosed(self.closed);
    }
}

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

fn graphics() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut result = Ok(());
    // The second works without a graphics card.
    for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let (mut device, mut context) = (None, None);
        // SAFETY: there is room for both.
        result = unsafe {
            D3D11CreateDevice(
                None,
                kind,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if let (Some(device), Some(context)) = (device, context) {
            return Ok((device, context));
        }
    }
    result?;
    Err(windows::Win32::Foundation::E_FAIL.into())
}

impl Stream {
    fn open(target: Target, show_cursor: bool, sender: Sender<Option<Event>>) -> Result<Self> {
        let item = target.item()?;
        let (device, context) = graphics()?;
        let inner: IDXGIDevice = device.cast()?;
        // SAFETY: the device exists.
        let outer = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&inner)? };
        let outer: IDirect3DDevice = outer.cast()?;
        let size = item.Size()?;
        // Its events come on threads of Windows, as this one has no window.
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&outer, FORMAT, 2, size)?;
        let other = sender.clone();
        pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            let _ = other.send(Some(Event::Picture));
            Ok(())
        }))?;
        let closed = item.Closed(&TypedEventHandler::new(move |_, _| {
            let _ = sender.send(Some(Event::Closed));
            Ok(())
        }))?;
        let session = pool.CreateCaptureSession(&item)?;
        // Older versions always show it.
        let _ = session.SetIsCursorCaptureEnabled(show_cursor);
        let stream = Self {
            device,
            context,
            outer,
            pool,
            size,
            session,
            item,
            closed,
            readable: None,
        };
        stream.session.StartCapture()?;
        Ok(stream)
    }

    fn run(
        mut self,
        receiver: Receiver<Option<Event>>,
        wish: Wish,
        mut on_picture: OnPicture,
        on_end: OnEnd,
    ) {
        let pause = Duration::from_secs_f64(1.0 / wish.frame_rate);
        let mut next = Duration::ZERO;
        // One that came too early. If nothing changes after it, it still has to be shown.
        let mut waiting: Option<Direct3D11CaptureFrame> = None;
        let problem = loop {
            let event = if waiting.is_some() {
                receiver.recv_timeout(next.saturating_sub(now()))
            } else {
                receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match event {
                Ok(Some(Event::Picture)) => {
                    // There can be fewer than there were events.
                    while let Ok(frame) = self.pool.TryGetNextFrame() {
                        waiting = Some(frame);
                    }
                }
                Ok(Some(Event::Closed)) => break Problem::NotFound,
                Err(RecvTimeoutError::Timeout) => {}
                Ok(None) | Err(RecvTimeoutError::Disconnected) => return,
            }
            let time = now();
            // A little early is in time.
            if time + pause / 4 < next {
                continue;
            }
            let Some(frame) = waiting.take() else {
                continue;
            };
            next = if time > next + pause { time } else { next } + pause;
            match self.read(&frame, wish) {
                Ok(Some((data, width, height))) => on_picture(Picture {
                    width,
                    height,
                    layout: Layout::Bgra,
                    data,
                    time,
                }),
                Ok(None) => {}
                // For example, the driver of the graphics card was replaced.
                Err(error) => break failed(error),
            }
            drop(frame);
        };
        drop(waiting);
        drop(self);
        on_end(problem);
    }

    fn read(
        &mut self,
        frame: &Direct3D11CaptureFrame,
        wish: Wish,
    ) -> Result<Option<(Vec<u8>, u32, u32)>> {
        let now = frame.ContentSize()?;
        let inner: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        // SAFETY: the memory is read only while it is mapped, and rows are checked.
        let picture = unsafe {
            let texture: ID3D11Texture2D = inner.GetInterface()?;
            let mut about = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut about);
            let to = self.readable(&about)?;
            self.context.CopyResource(&to, &texture);
            let mut memory = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&to, 0, D3D11_MAP_READ, 0, Some(&mut memory))?;
            // The window may have become smaller or larger than the picture.
            let width = (now.Width.max(0) as u32).min(about.Width);
            let height = (now.Height.max(0) as u32).min(about.Height);
            let stride = memory.RowPitch as usize;
            // The last row may have no gap after it.
            let length =
                stride * about.Height.saturating_sub(1) as usize + about.Width as usize * 4;
            let bytes = std::slice::from_raw_parts(memory.pData.cast::<u8>(), length);
            let is_empty = width == 0 || height == 0;
            let data = (!is_empty)
                .then(|| bgra(bytes, stride, width, height, false))
                .flatten();
            self.context.Unmap(&to, 0);
            data.map(|data| {
                let to = wish.fit(width, height);
                (shrink(data, (width, height), to), to.0, to.1)
            })
        };
        if now != self.size && now.Width > 0 && now.Height > 0 {
            self.size = now;
            self.pool.Recreate(&self.outer, FORMAT, 2, now)?;
        }
        Ok(picture)
    }

    fn readable(&mut self, about: &D3D11_TEXTURE2D_DESC) -> Result<ID3D11Texture2D> {
        if let Some((texture, width, height)) = &self.readable
            && (*width, *height) == (about.Width, about.Height)
        {
            return Ok(texture.clone());
        }
        let wanted = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..*about
        };
        let mut texture = None;
        // SAFETY: there is room for it.
        unsafe {
            self.device
                .CreateTexture2D(&wanted, None, Some(&mut texture))?
        };
        let texture = texture.ok_or(windows::Win32::Foundation::E_FAIL)?;
        self.readable = Some((texture.clone(), about.Width, about.Height));
        Ok(texture)
    }
}
