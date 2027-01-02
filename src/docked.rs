//! Keeps the app window of Edge or Chrome, which plays protected films, over the page's area of our
//! own window, so that it looks like a part of it. That window stays the other browser's: nothing
//! in it is read or changed, and its bar with the title and the name of a foreign site stays.

use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, PROPERTYKEY, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows_sys::Win32::UI::Shell::PropertiesSystem::SHGetPropertyStoreForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_STYLE, GWLP_HWNDPARENT, GetClassNameW, GetPropW, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    PostMessageW, RemovePropW, SHOW_WINDOW_CMD, SW_HIDE, SW_SHOW, SW_SHOWMINNOACTIVE, SW_SHOWNA,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SetPropW, SetWindowLongPtrW, SetWindowPos,
    ShowWindowAsync, WM_CLOSE, WS_CAPTION,
};
use windows_sys::core::{GUID, w};

/// How long the other browser may take to open its window.
const LONGEST_START: Duration = Duration::from_secs(20);
/// How often to look for it, and whether the user has moved or closed it.
const SEARCH: Duration = Duration::from_millis(30);
const WATCH: Duration = Duration::from_millis(200);
/// The other browser answers to a move in its own time.
const SETTLES: Duration = Duration::from_millis(700);

/// On the screen, in its pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

enum State {
    Awaited {
        since: Instant,
        /// The windows that were there before.
        others: Vec<HWND>,
    },
    Docked {
        window: HWND,
        place: Option<Place>,
        placed_at: Instant,
        /// Where it has come to rest, as the other browser may need more room than there is.
        rests_at: Option<Place>,
        is_hidden: bool,
    },
    Gone,
}

pub struct Docked {
    owner: HWND,
    program: PathBuf,
    host: String,
    state: State,
}

impl Docked {
    /// Call this before the other browser is asked to open `host` in an app window.
    pub fn expect(owner: HWND, program: PathBuf, host: &str) -> Self {
        Self {
            owner,
            program,
            host: host.to_owned(),
            state: State::Awaited {
                since: Instant::now(),
                others: all_windows(),
            },
        }
    }

    /// Puts the window where it belongs, or hides it if that is None. Returns when to come again,
    /// or None once it is closed or the user has taken it away from here.
    pub fn tick(&mut self, place: Option<Place>) -> Option<Instant> {
        let now = Instant::now();
        if let State::Awaited { since, others } = &self.state {
            let is_late = *since + LONGEST_START < now;
            let is_it = |window: &HWND| {
                !others.contains(window)
                    && app_id(*window).is_some_and(|id| is_app_of(&id, &self.host))
                    && program_of(*window).is_some_and(|program| is_same(&program, &self.program))
            };
            let Some(window) = all_windows().into_iter().find(is_it) else {
                return (!is_late).then(|| now + SEARCH);
            };
            self.take(window);
        }
        let owner = self.owner;
        let State::Docked {
            window,
            place: placed,
            placed_at,
            rests_at,
            is_hidden,
        } = &mut self.state
        else {
            return None;
        };
        let window = *window;
        // SAFETY: these calls take any number for a window, also of one that is gone.
        unsafe {
            if IsWindow(window) == 0 {
                self.state = State::Gone;
                return None;
            }
            // The system hides it together with ours, and brings it back.
            if IsIconic(owner) != 0 {
                return Some(now + WATCH);
            }
            // The film fills the whole screen, until the user ends that.
            if !*is_hidden && GetWindowLongPtrW(window, GWL_STYLE) as u32 & WS_CAPTION != WS_CAPTION
            {
                *placed_at = now;
                return Some(now + WATCH);
            }
            let Some(place) = place else {
                if !*is_hidden {
                    *is_hidden = true;
                    ShowWindowAsync(window, SW_HIDE);
                }
                return Some(now + WATCH);
            };
            if *is_hidden {
                *is_hidden = false;
                *placed_at = now;
                ShowWindowAsync(window, SW_SHOWNA);
            }
            let is_settled = *placed_at + SETTLES < now;
            if is_settled && (IsIconic(window) != 0 || IsZoomed(window) != 0) {
                self.let_go();
                return None;
            }
            if *placed != Some(place) {
                *placed = Some(place);
                *placed_at = now;
                *rests_at = None;
                put(window, place);
            } else if is_settled {
                let is_at = seen(window);
                match rests_at {
                    None => *rests_at = is_at,
                    // The user has dragged it away, and has it as a window of its own from now on.
                    Some(_) if is_at != *rests_at => {
                        // Not while it is being dragged, which would end that.
                        if GetAsyncKeyState(VK_LBUTTON.into()) < 0 {
                            return Some(now + WATCH);
                        }
                        self.let_go();
                        return None;
                    }
                    Some(_) => {}
                }
            }
        }
        Some(now + WATCH)
    }

    fn take(&mut self, window: HWND) {
        // SAFETY: as above. The mark is only a number. A window that belongs to ours stays in front
        // of it, is minimized with it and has no button in the taskbar.
        unsafe {
            SetPropW(window, MARK, self.owner);
            SetWindowLongPtrW(window, GWLP_HWNDPARENT, self.owner as isize);
        }
        self.state = State::Docked {
            window,
            place: None,
            placed_at: Instant::now(),
            rests_at: None,
            is_hidden: false,
        };
    }

    /// From now on it is an ordinary window of the other browser.
    fn let_go(&mut self) {
        if let State::Docked { window, .. } = std::mem::replace(&mut self.state, State::Gone) {
            // SAFETY: as above.
            unsafe { free(window, SW_SHOW) };
        }
    }
}

/// Closes the film's window with the tab or the window that it is in.
impl Drop for Docked {
    fn drop(&mut self) {
        if let State::Docked { window, .. } = self.state {
            // SAFETY: as above. The window must not go down with ours before it has closed itself.
            unsafe {
                SetWindowLongPtrW(window, GWLP_HWNDPARENT, 0);
                PostMessageW(window, WM_CLOSE, 0, 0);
            }
        }
    }
}

/// Our name for a window that we hold. Its value is ours.
const MARK: *const u16 = w!("Sanderling.Docked");

/// Brings back the windows that a browser of ours has left hidden because it ended too early.
pub fn bring_back() {
    for window in every_window() {
        // SAFETY: as above.
        unsafe {
            let owner = GetPropW(window, MARK);
            if !owner.is_null() && IsWindow(owner) == 0 {
                free(window, SW_SHOWNA);
            }
        }
    }
}

/// # Safety
/// None that matters: any number will do. It only calls the system.
unsafe fn free(window: HWND, shows: SHOW_WINDOW_CMD) {
    unsafe {
        RemovePropW(window, MARK);
        SetWindowLongPtrW(window, GWLP_HWNDPARENT, 0);
        // The taskbar only looks at windows that come up.
        let again = match IsIconic(window) {
            0 => shows,
            _ => SW_SHOWMINNOACTIVE,
        };
        ShowWindowAsync(window, SW_HIDE);
        ShowWindowAsync(window, again);
    }
}

/// Without the invisible border that Windows puts around a window.
fn seen(window: HWND) -> Option<Place> {
    let mut rect = RECT::default();
    // SAFETY: the size is that of `rect`.
    let result = unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    };
    (result >= 0).then(|| place_of(&rect))
}

fn place_of(rect: &RECT) -> Place {
    Place {
        left: rect.left,
        top: rect.top,
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
    }
}

/// So that what is seen of it fills the place.
fn put(window: HWND, place: Place) {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a place of the right type.
    let whole = (unsafe { GetWindowRect(window, &mut rect) } != 0).then(|| place_of(&rect));
    let (Some(whole), Some(seen)) = (whole, seen(window)) else {
        return;
    };
    // SAFETY: any number will do for a window. It does not wait for the other program.
    unsafe {
        SetWindowPos(
            window,
            null_mut(),
            place.left - (seen.left - whole.left),
            place.top - (seen.top - whole.top),
            place.width + whole.width - seen.width,
            place.height + whole.height - seen.height,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
    }
}

fn every_window() -> Vec<HWND> {
    unsafe extern "system" fn add(window: HWND, list: LPARAM) -> i32 {
        // SAFETY: `list` is the one below, and nothing else uses it meanwhile.
        unsafe { (*(list as *mut Vec<HWND>)).push(window) };
        1
    }
    let mut list: Vec<HWND> = Vec::new();
    // SAFETY: `add` is only called before this returns.
    unsafe { EnumWindows(Some(add), (&raw mut list) as LPARAM) };
    list
}

/// Those of browsers built on Chromium that show.
fn all_windows() -> Vec<HWND> {
    let mut windows = every_window();
    windows.retain(|window| {
        let mut name = [0; 32];
        // SAFETY: the length is that of `name`.
        let length = unsafe { GetClassNameW(*window, name.as_mut_ptr(), name.len() as i32) };
        String::from_utf16_lossy(&name[..length.max(0) as usize]) == "Chrome_WidgetWin_1"
            // SAFETY: as above.
            && unsafe { IsWindowVisible(*window) } != 0
    });
    windows
}

/// Such as `MSEdge.www.netflix.com_/title/123`, with a profile in between if there are more.
fn is_app_of(id: &str, host: &str) -> bool {
    (id.split_once(&format!("{host}_")))
        .is_some_and(|(before, after)| before.ends_with(['.', '_']) && after.starts_with('/'))
}

fn is_same(one: &Path, other: &Path) -> bool {
    let plain = |path: &Path| path.to_string_lossy().replace('/', "\\").to_lowercase();
    plain(one) == plain(other)
}

fn program_of(window: HWND) -> Option<PathBuf> {
    let mut id = 0;
    let mut path = [0; 1024];
    let mut length = path.len() as u32;
    // SAFETY: the process is closed again, and the length is that of `path`.
    let is_known = unsafe {
        GetWindowThreadProcessId(window, &mut id);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() {
            return None;
        }
        let is_known = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length);
        CloseHandle(process);
        is_known != 0
    };
    is_known.then(|| String::from_utf16_lossy(&path[..length as usize]).into())
}

/// What the taskbar groups the window by. Chromium puts the address of an app window in it.
fn app_id(window: HWND) -> Option<String> {
    /// IPropertyStore, as far as it is needed.
    #[repr(C)]
    struct Methods {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut Store) -> u32,
        get_count: usize,
        get_at: usize,
        get_value: unsafe extern "system" fn(*mut Store, *const PROPERTYKEY, *mut Value) -> i32,
    }
    #[repr(C)]
    struct Store {
        methods: *const Methods,
    }
    /// PROPVARIANT, as far as it is needed.
    #[repr(C)]
    struct Value {
        kind: u16,
        unused: [u16; 3],
        text: *mut u16,
        more: usize,
    }
    const STORE: GUID = GUID::from_u128(0x886d8eeb_8cf2_4446_8d02_cdba1dbdcf99);
    const ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
        pid: 5,
    };
    const TEXT: u16 = 31;

    let mut store: *mut Store = null_mut();
    let mut value = Value {
        kind: 0,
        unused: [0; 3],
        text: null_mut(),
        more: 0,
    };
    // SAFETY: the types are as the system has them, the store is released once, and so is the text,
    // which ends with a zero.
    unsafe {
        if SHGetPropertyStoreForWindow(window, &STORE, (&raw mut store).cast()) < 0
            || store.is_null()
        {
            return None;
        }
        let methods = &*(*store).methods;
        let result = (methods.get_value)(store, &ID, &mut value);
        (methods.release)(store);
        if result < 0 || value.kind != TEXT || value.text.is_null() {
            return None;
        }
        let length = (0..).take_while(|at| *value.text.add(*at) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(value.text, length));
        CoTaskMemFree(value.text.cast_const().cast());
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_its_window() {
        let host = "www.netflix.com";
        for (id, expected) in [
            ("MSEdge.www.netflix.com_/title/123", true),
            ("MSEdge.Profile1.www.netflix.com_/", true),
            ("Chrome._crx_www.netflix.com_/", true),
            ("MSEdge", false),
            ("MSEdge.www.netflix.com.example.org_/", false),
            ("MSEdge.notwww.netflix.com_/", false),
        ] {
            assert_eq!(is_app_of(id, host), expected, "{id}");
        }
    }
}
