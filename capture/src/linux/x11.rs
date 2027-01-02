//! Screens and windows through X11.

use std::os::fd::{AsRawFd, OwnedFd};
use std::ptr::null_mut;

use x11rb::connection::Connection;
use x11rb::errors::{ConnectionError, ReplyError};
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, ImageFormat, ImageOrder, MapState, Window,
};
use x11rb::rust_connection::RustConnection;

use crate::picture::bgra;
use crate::repeat::Repeat;
use crate::unpack::shrink;
use crate::{
    Layout, OnEnd, OnPicture, Picture, Problem, Running, Source, SourceKind, Wish, failed, now,
};

x11rb::atom_manager! {
    Names: NamesCookie {
        _NET_CLIENT_LIST,
        _NET_WM_NAME,
        UTF8_STRING,
    }
}

struct Server {
    connection: RustConnection,
    root: Window,
    names: Names,
    /// Whether windows can be had when others cover them.
    has_composite: bool,
}

const SCREEN: &str = "x11-screen:";
const WINDOW: &str = "x11-window:";

impl Server {
    fn new() -> Result<Self, Problem> {
        // Without a server there is nothing to share.
        let (connection, screen) = x11rb::connect(None).map_err(|_| Problem::NotFound)?;
        let setup = connection.setup();
        if setup.image_byte_order != ImageOrder::LSB_FIRST {
            return Err(failed("pixels in another order"));
        }
        let root = setup.roots[screen].root;
        let new = || -> Result<(Names, bool), ReplyError> {
            let names = Names::new(&connection)?.reply()?;
            connection.xfixes_query_version(5, 0)?.reply().ok();
            let version = connection.composite_query_version(0, 4)?.reply();
            let version = version.map(|version| (version.major_version, version.minor_version));
            Ok((names, version.is_ok_and(|version| version >= (0, 2))))
        };
        let (names, has_composite) = new().map_err(failed)?;
        Ok(Self {
            connection,
            root,
            names,
            has_composite,
        })
    }

    /// The name, left and top edge and size of each screen.
    fn screens(&self) -> Result<Vec<(String, [i16; 2], [u16; 2])>, ReplyError> {
        let monitors = self.connection.randr_get_monitors(self.root, true)?;
        let mut screens = Vec::new();
        for monitor in monitors.reply()?.monitors {
            let name = self.connection.get_atom_name(monitor.name)?.reply()?.name;
            let name = String::from_utf8_lossy(&name).into_owned();
            let size = [monitor.width, monitor.height];
            screens.push((name, [monitor.x, monitor.y], size));
        }
        Ok(screens)
    }

    /// Those that have a title and can be seen.
    fn windows(&self) -> Result<Vec<(Window, String)>, ReplyError> {
        let list = self.names._NET_CLIENT_LIST;
        let list =
            self.connection
                .get_property(false, self.root, list, AtomEnum::WINDOW, 0, 4096)?;
        let mut windows: Vec<Window> = match list.reply()?.value32() {
            Some(windows) => windows.collect(),
            None => Vec::new(),
        };
        if windows.is_empty() {
            // Without a window manager.
            windows = self.connection.query_tree(self.root)?.reply()?.children;
        }
        let mut found = Vec::new();
        for window in windows {
            // It may be closed by now.
            let state = self.connection.get_window_attributes(window)?.reply();
            if !state.is_ok_and(|state| state.map_state == MapState::VIEWABLE) {
                continue;
            }
            let title = self.title(window)?;
            if !title.is_empty() {
                found.push((window, title));
            }
        }
        Ok(found)
    }

    fn title(&self, window: Window) -> Result<String, ConnectionError> {
        let names = &self.names;
        for (name, kind) in [
            (names._NET_WM_NAME, names.UTF8_STRING),
            (AtomEnum::WM_NAME.into(), AtomEnum::ANY.into()),
        ] {
            let title = self
                .connection
                .get_property(false, window, name, kind, 0, 256)?;
            if let Ok(title) = title.reply()
                && !title.value.is_empty()
            {
                return Ok(String::from_utf8_lossy(&title.value).into_owned());
            }
        }
        Ok(String::new())
    }

    fn target(&self, id: &str) -> Result<Target, Problem> {
        if let Some(name) = id.strip_prefix(SCREEN) {
            let screens = self.screens().map_err(failed)?;
            let mut screens = screens.into_iter();
            let (_, place, size) = screens
                .find(|(other, ..)| other == name)
                .ok_or(Problem::NotFound)?;
            return Ok(Target::Screen {
                name: name.into(),
                place,
                size,
            });
        }
        let window = id.strip_prefix(WINDOW).and_then(|id| id.parse().ok());
        let window = window.ok_or(Problem::NotFound)?;
        // Only what was in the list.
        let windows = self.windows().map_err(failed)?;
        if !windows.iter().any(|(other, _)| *other == window) {
            return Err(Problem::NotFound);
        }
        if self.has_composite {
            // Gives it memory of its own, unless it has some already. It ends with the connection.
            let redirect = self
                .connection
                .composite_redirect_window(window, Redirect::AUTOMATIC);
            let _ = redirect.map_err(failed)?.check();
        }
        Ok(Target::Window {
            window,
            pixmap: None,
        })
    }
}

enum Target {
    Screen {
        name: String,
        place: [i16; 2],
        size: [u16; 2],
    },
    Window {
        window: Window,
        /// What it draws on, for a size.
        pixmap: Option<(u32, [u16; 2])>,
    },
}

/// Memory that the server writes pictures into.
struct Shared {
    segment: u32,
    address: *mut u8,
    length: usize,
    _file: OwnedFd,
}

// SAFETY: it stays where it is, whichever thread looks at it.
unsafe impl Send for Shared {}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: it was mapped with this length, and nobody has a reference any more.
        unsafe { libc::munmap(self.address.cast(), self.length) };
    }
}

struct Grabber {
    server: Server,
    target: Target,
    show_cursor: bool,
    shared: Option<Shared>,
    /// For a server on another computer, or an old one.
    is_shared: bool,
    turns: u32,
}

/// Why there is no picture.
enum Gap {
    /// For now, for example because the window is minimized.
    Later,
    Gone,
    Failed(String),
}

impl From<ConnectionError> for Gap {
    fn from(error: ConnectionError) -> Self {
        Self::Failed(error.to_string())
    }
}

impl From<ReplyError> for Gap {
    fn from(error: ReplyError) -> Self {
        match error {
            ReplyError::ConnectionError(error) => error.into(),
            // Something has just changed its size or gone. The next turn finds out which.
            ReplyError::X11Error(_) => Self::Later,
        }
    }
}

impl Grabber {
    fn new(server: Server, target: Target, show_cursor: bool) -> Self {
        let version = server.connection.shm_query_version();
        let version = version.ok().and_then(|version| version.reply().ok());
        let is_shared =
            version.is_some_and(|version| (version.major_version, version.minor_version) >= (1, 2));
        Self {
            server,
            target,
            show_cursor,
            shared: None,
            is_shared,
            turns: 0,
        }
    }

    fn grab(&mut self) -> Result<(Vec<u8>, u32, u32), Gap> {
        let is_checked = self.turns.is_multiple_of(30);
        self.turns = self.turns.wrapping_add(1);
        let result = self.try_grab(is_checked);
        if matches!(result, Err(Gap::Later)) {
            // Looks again where the screen is.
            self.turns = 0;
        }
        result
    }

    fn try_grab(&mut self, is_checked: bool) -> Result<(Vec<u8>, u32, u32), Gap> {
        let connection = &self.server.connection;
        let (drawable, [x, y], [width, height]) = match &mut self.target {
            Target::Screen { name, place, size } => {
                if is_checked {
                    let screens = self.server.screens()?;
                    let mut screens = screens.into_iter();
                    let now = screens.find(|(other, ..)| other == name);
                    (_, *place, *size) = now.ok_or(Gap::Gone)?;
                }
                (self.server.root, *place, *size)
            }
            Target::Window { window, pixmap } => {
                let about = match connection.get_geometry(*window)?.reply() {
                    Err(ReplyError::X11Error(_)) => return Err(Gap::Gone),
                    about => about?,
                };
                let size = [about.width, about.height];
                if !self.server.has_composite {
                    (*window, [0, 0], size)
                } else {
                    if let Some((old, _)) = pixmap.take_if(|(_, other)| *other != size) {
                        connection.free_pixmap(old)?;
                    }
                    let drawable = match pixmap {
                        Some((pixmap, _)) => *pixmap,
                        None => {
                            let new = connection.generate_id().map_err(|_| Gap::Later)?;
                            let made = connection.composite_name_window_pixmap(*window, new)?;
                            // Not while it is minimized.
                            made.check()?;
                            *pixmap = Some((new, size));
                            new
                        }
                    };
                    // It has the border of the window around it.
                    let border = about.border_width as i16;
                    (drawable, [border; 2], size)
                }
            }
        };
        let (width, height) = (u32::from(width), u32::from(height));
        let mut data = self.read(drawable, x, y, width, height)?;
        if self.show_cursor {
            self.draw_cursor(&mut data, width, height)?;
        }
        Ok((data, width, height))
    }

    fn read(&mut self, from: u32, x: i16, y: i16, width: u32, height: u32) -> Result<Vec<u8>, Gap> {
        let connection = &self.server.connection;
        let (row, all) = (width as usize * 4, !0);
        let length = row * height as usize;
        let (across, down) = (width as u16, height as u16);
        let check = |depth: u8| match depth {
            24 | 32 => Ok(()),
            _ => Err(Gap::Failed(format!(
                "a screen with {depth} bits for each pixel"
            ))),
        };
        if self.is_shared && self.shared.as_ref().is_none_or(|old| old.length < length) {
            if let Some(old) = self.shared.take() {
                connection.shm_detach(old.segment)?;
            }
            match share(connection, length) {
                Some(shared) => self.shared = Some(shared),
                None => self.is_shared = false,
            }
        }
        let data = if let Some(shared) = &self.shared {
            let format = ImageFormat::Z_PIXMAP.into();
            let segment = shared.segment;
            let image = connection
                .shm_get_image(from, x, y, across, down, all, format, segment, 0)?
                .reply()?;
            check(image.depth)?;
            // SAFETY: the server has answered, so it does not write there any more.
            let data = unsafe { std::slice::from_raw_parts(shared.address, shared.length) };
            bgra(data, row, width, height, false)
        } else {
            let format = ImageFormat::Z_PIXMAP;
            let image = connection
                .get_image(format, from, x, y, across, down, all)?
                .reply()?;
            check(image.depth)?;
            bgra(&image.data, row, width, height, false)
        };
        data.ok_or_else(|| Gap::Failed("too few pixels".into()))
    }

    fn draw_cursor(&self, data: &mut [u8], width: u32, height: u32) -> Result<(), Gap> {
        let connection = &self.server.connection;
        let Ok(cursor) = connection.xfixes_get_cursor_image()?.reply() else {
            return Ok(());
        };
        let (mut x, mut y) = (i32::from(cursor.x), i32::from(cursor.y));
        match &self.target {
            Target::Screen { place, .. } => {
                x -= i32::from(place[0]);
                y -= i32::from(place[1]);
            }
            Target::Window { window, .. } => {
                let root = self.server.root;
                let place = connection
                    .translate_coordinates(root, *window, cursor.x, cursor.y)?
                    .reply()?;
                (x, y) = (place.dst_x.into(), place.dst_y.into());
                // Not that of what covers it.
                let pointer = connection.query_pointer(root)?.reply()?;
                let mut parent = *window;
                while parent != root && parent != 0 && parent != pointer.child {
                    parent = connection.query_tree(parent)?.reply()?.parent;
                }
                if parent != pointer.child {
                    return Ok(());
                }
            }
        }
        let place = (x - i32::from(cursor.xhot), y - i32::from(cursor.yhot));
        blend(
            data,
            (width, height),
            &cursor.cursor_image,
            cursor.width,
            place,
        );
        Ok(())
    }
}

/// Memory is mapped again for each larger window only.
fn share(connection: &RustConnection, length: usize) -> Option<Shared> {
    let segment = connection.generate_id().ok()?;
    let size = u32::try_from(length).ok()?;
    let reply = connection.shm_create_segment(segment, size, false).ok()?;
    let file = reply.reply().ok()?.shm_fd;
    // SAFETY: a new place, for a file that is as long as asked for, which is checked, as reading
    // past its end would kill the browser.
    let address = unsafe {
        let mut about: libc::stat = std::mem::zeroed();
        if libc::fstat(file.as_raw_fd(), &mut about) < 0 || (about.st_size as usize) < length {
            return None;
        }
        let access = libc::PROT_READ;
        libc::mmap(
            null_mut(),
            length,
            access,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    (address != libc::MAP_FAILED).then_some(Shared {
        segment,
        address: address.cast(),
        length,
        _file: file,
    })
}

/// Lays a picture over another. Its pixels are already multiplied with how much they cover.
fn blend(data: &mut [u8], size: (u32, u32), over: &[u32], width: u16, place: (i32, i32)) {
    for (row, line) in over.chunks_exact(usize::from(width).max(1)).enumerate() {
        for (column, pixel) in line.iter().enumerate() {
            let (x, y) = (place.0 + column as i32, place.1 + row as i32);
            if x < 0 || y < 0 || x as u32 >= size.0 || y as u32 >= size.1 {
                continue;
            }
            let at = (y as usize * size.0 as usize + x as usize) * 4;
            let [blue, green, red, cover] = pixel.to_le_bytes();
            for (below, above) in data[at..at + 3].iter_mut().zip([blue, green, red]) {
                let left = u32::from(*below) * (255 - u32::from(cover)) / 255;
                *below = above.saturating_add(left as u8);
            }
        }
    }
}

pub fn sources(previews: bool) -> Result<Vec<Source>, Problem> {
    let server = Server::new()?;
    let screens = server.screens().map_err(failed)?;
    let windows = server.windows().map_err(failed)?;
    let mut sources = Vec::new();
    for (at, (name, ..)) in screens.iter().enumerate() {
        let title = match screens.len() {
            1 => "Screen".into(),
            _ => format!("Screen {}", at + 1),
        };
        sources.push((format!("{SCREEN}{name}"), SourceKind::Screen, title));
    }
    for (window, title) in windows {
        sources.push((format!("{WINDOW}{window}"), SourceKind::Window, title));
    }
    let small = Wish {
        width: 320,
        height: 320,
        frame_rate: 1.0,
    };
    // One connection for all, as they are many.
    let mut grabber = None;
    let mut result = Vec::new();
    for (id, kind, title) in sources {
        if !previews {
            result.push(Source { id, kind, title, preview: None, system_asks: false });
            continue;
        }
        let server = match grabber.take() {
            Some(Grabber { server, .. }) => server,
            None => Server::new()?,
        };
        let Ok(target) = server.target(&id) else {
            continue;
        };
        let mut new = Grabber::new(server, target, false);
        let preview = new.grab().ok().map(|(data, width, height)| {
            let to = small.fit(width, height);
            Picture {
                width: to.0,
                height: to.1,
                layout: Layout::Bgra,
                data: shrink(data, (width, height), to),
                time: now(),
            }
        });
        grabber = Some(new);
        result.push(Source {
            id,
            kind,
            title,
            preview,
            system_asks: false,
        });
    }
    Ok(result)
}

pub fn open(
    id: &str,
    wish: Wish,
    show_cursor: bool,
    mut on_picture: OnPicture,
    on_end: OnEnd,
) -> Result<(Option<SourceKind>, Running), Problem> {
    let server = Server::new()?;
    let target = server.target(id)?;
    let kind = match target {
        Target::Screen { .. } => SourceKind::Screen,
        Target::Window { .. } => SourceKind::Window,
    };
    let mut grabber = Grabber::new(server, target, show_cursor);
    let mut on_end = Some(on_end);
    let mut last: Option<Picture> = None;
    let rate = wish.frame_rate.min(60.0);
    let running = Repeat::new("Screen", rate, move |_| {
        let time = now();
        let problem = match grabber.grab() {
            Ok((data, width, height)) => {
                let to = wish.fit(width, height);
                let picture = Picture {
                    width: to.0,
                    height: to.1,
                    layout: Layout::Bgra,
                    data: shrink(data, (width, height), to),
                    time,
                };
                // One that is the same comes once a second, for those who missed the last.
                let is_old = last.as_ref().is_some_and(|last| {
                    (time - last.time).as_secs() == 0
                        && (last.width, last.height) == to
                        && last.data == picture.data
                });
                if !is_old {
                    on_picture(picture.clone());
                    last = Some(picture);
                }
                return true;
            }
            Err(Gap::Later) => return true,
            Err(Gap::Gone) => Problem::NotFound,
            Err(Gap::Failed(why)) => Problem::Failed(why),
        };
        if let Some(on_end) = on_end.take() {
            on_end(problem);
        }
        false
    })?;
    Ok((Some(kind), Box::new(running)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors() {
        let mut data = vec![100; 3 * 2 * 4];
        // One solid red pixel, one half of white, and two that are outside.
        let over = [0xffff_0000, 0x8080_8080, 0xffff_ffff, 0xffff_ffff];
        blend(&mut data, (3, 2), &over, 2, (1, 1));
        let row = [100, 100, 100, 100, 0, 0, 255, 100, 177, 177, 177, 100];
        assert_eq!(data[..12], [100; 12]);
        assert_eq!(data[12..], row);
        blend(&mut data, (3, 2), &over, 2, (-5, -5));
        assert_eq!(data[12..], row);
    }
}
