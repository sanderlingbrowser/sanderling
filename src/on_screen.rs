//! Where the window is on the screen, for pages that ask.

use euclid::{Box2D, Point2D, Size2D};
use servo::{DevicePoint, ScreenGeometry, ScreenPoint};

use crate::window::Window;

/// Returns None if the system does not say which screen it is.
pub fn geometry(window: &Window) -> Option<ScreenGeometry> {
    let monitor = window
        .current_monitor()
        .or_else(|| window.primary_monitor())?;
    let size = monitor.size();
    let size = Size2D::new(size.width as i32, size.height as i32);
    // Wayland does not tell where windows are.
    let position = window.outer_position().unwrap_or_default();
    let outer = window.outer_size();
    Some(ScreenGeometry {
        size,
        available_size: available(window).unwrap_or(size),
        window_rect: Box2D::from_origin_and_size(
            Point2D::new(position.x, position.y),
            Size2D::new(outer.width as i32, outer.height as i32),
        ),
    })
}

/// The point on the screen for one on the window, in the pixels that pages count in.
pub fn point(window: &Window, on_window: DevicePoint) -> Option<ScreenPoint> {
    let corner = window.inner_position().ok()?;
    let scale = window.scale_factor() as f32;
    Some(ScreenPoint::new(
        (corner.x as f32 + on_window.x) / scale,
        (corner.y as f32 + on_window.y) / scale,
    ))
}

/// The size of the screen without the taskbar.
#[cfg(windows)]
fn available(window: &Window) -> Option<Size2D<i32, servo::DevicePixel>> {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    // SAFETY: MONITORINFO is plain numbers, for which zero is fine.
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<MONITORINFO>() as u32;
    // SAFETY: the window exists as long as `window`, and `info` has the size it says.
    let is_known = unsafe {
        let monitor = MonitorFromWindow(handle.hwnd.get() as _, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut info)
    };
    let area = info.rcWork;
    (is_known != 0).then(|| Size2D::new(area.right - area.left, area.bottom - area.top))
}

/// The size of the screen without the menu bar and the Dock.
#[cfg(target_os = "macos")]
fn available(window: &Window) -> Option<Size2D<i32, servo::DevicePixel>> {
    use objc2_app_kit::NSView;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    // SAFETY: the view exists as long as `window`, which only gives its handle to the main thread.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    let screen = view.window()?.screen()?;
    let (size, scale) = (screen.visibleFrame().size, screen.backingScaleFactor());
    Some(Size2D::new(
        (size.width * scale) as i32,
        (size.height * scale) as i32,
    ))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn available(_: &Window) -> Option<Size2D<i32, servo::DevicePixel>> {
    None
}
