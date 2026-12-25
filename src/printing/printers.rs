//! The printers of this computer, and giving them sheets. Everything here can take long, and
//! belongs on a thread of its own.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::mpsc::Receiver;

use super::pdf::Pdf;
use super::{Form, Sheet};

#[cfg(unix)]
pub use cups::{list, print};
#[cfg(windows)]
pub use windows::{list, print};

pub struct Printer {
    pub name: String,
    pub is_default: bool,
}

/// What is to be printed.
pub struct Order {
    pub title: String,
    pub form: Form,
    pub copies: u16,
}

/// What comes over the channel. If it closes before the end, the user has changed their mind.
pub enum Step {
    Sheet(Box<Sheet>),
    End,
}

/// Why nothing was printed.
#[derive(Debug)]
pub enum Trouble {
    Cancelled,
    Error(String),
}

impl From<io::Error> for Trouble {
    fn from(error: io::Error) -> Self {
        Self::Error(error.to_string())
    }
}

/// Writes all sheets as a PDF. Calls `done` after each.
fn write<W: Write>(
    file: W,
    order: &Order,
    steps: &Receiver<Step>,
    done: &dyn Fn(),
) -> Result<W, Trouble> {
    let mut pdf = Pdf::new(file, order.form.size(), &order.title)?;
    loop {
        match steps.recv() {
            Ok(Step::Sheet(sheet)) => {
                pdf.add(&sheet)?;
                done();
            }
            Ok(Step::End) => return Ok(pdf.finish()?),
            Err(_) => return Err(Trouble::Cancelled),
        }
    }
}

/// Saves a PDF. A file with the same name stays until the new one is complete.
pub fn save(
    path: &Path,
    order: &Order,
    steps: &Receiver<Step>,
    done: &dyn Fn(),
) -> Result<(), Trouble> {
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let result = File::create(&part)
        .map_err(Trouble::from)
        .and_then(|file| write(BufWriter::new(file), order, steps, done))
        .and_then(|_| Ok(fs::rename(&part, path)?));
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

/// CUPS, which prints on Linux and macOS, through its own programs.
#[cfg(unix)]
mod cups {
    use std::process::{Command, Stdio};

    use super::*;

    fn ask(option: &str) -> String {
        let output = Command::new("lpstat")
            .arg(option)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        // Without CUPS there are no printers.
        output.map_or_else(
            |_| String::new(),
            |output| String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    }

    pub fn list() -> Vec<Printer> {
        let default = ask("-d");
        let default = default.rsplit_once(": ").map(|(_, name)| name.trim());
        ask("-e")
            .lines()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| Printer {
                is_default: default == Some(name),
                name: name.to_owned(),
            })
            .collect()
    }

    pub fn print(
        printer: &str,
        order: &Order,
        steps: &Receiver<Step>,
        done: &dyn Fn(),
    ) -> Result<(), Trouble> {
        // In memory, so that nothing of a page stays behind.
        let file = write(Vec::new(), order, steps, done)?;
        let title: String = order.title.chars().filter(|c| !c.is_control()).collect();
        let mut program = Command::new("lp")
            .args(["-d", printer, "-n", &order.copies.to_string()])
            .args(["-t", &title])
            .args(["-o", &format!("media={}", order.form.paper.name())])
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let sent = match program.stdin.take() {
            Some(mut input) => input.write_all(&file),
            None => Ok(()),
        };
        let output = program.wait_with_output()?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            return Err(Trouble::Error(message.trim().to_owned()));
        }
        Ok(sent?)
    }
}

/// The printing part of Windows' own drawing.
#[cfg(windows)]
mod windows {
    use std::mem::size_of;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDCW, DEVMODEW, DIB_RGB_COLORS, DM_COPIES,
        DM_IN_BUFFER, DM_ORIENTATION, DM_OUT_BUFFER, DM_PAPERSIZE, DMORIENT_LANDSCAPE,
        DMORIENT_PORTRAIT, DMPAPER_A3, DMPAPER_A4, DMPAPER_A5, DMPAPER_LEGAL, DMPAPER_LETTER,
        DeleteDC, GetDeviceCaps, HALFTONE, HDC, LOGPIXELSX, LOGPIXELSY, PHYSICALOFFSETX,
        PHYSICALOFFSETY, SRCCOPY, SetStretchBltMode, StretchDIBits,
    };
    use windows_sys::Win32::Graphics::Printing::{
        ClosePrinter, DocumentPropertiesW, EnumPrintersW, GetDefaultPrinterW, OpenPrinterW,
        PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_INFO_4W,
    };
    use windows_sys::Win32::Storage::Xps::{
        AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage,
    };

    use super::super::{MARGIN, Paper, RESOLUTION};
    use super::*;

    /// Printers take pictures in pieces, since some cannot hold a whole sheet.
    const ROWS: u32 = 256;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16()
            .filter(|unit| *unit != 0)
            .chain([0])
            .collect()
    }

    fn narrow(text: &[u16]) -> String {
        let end = text.iter().position(|unit| *unit == 0);
        String::from_utf16_lossy(&text[..end.unwrap_or(text.len())])
    }

    /// The text that a pointer from Windows leads to.
    ///
    /// # Safety
    ///
    /// It must be null, or lead to text that ends with a 0.
    unsafe fn text_at(start: *const u16) -> String {
        if start.is_null() {
            return String::new();
        }
        let mut length = 0;
        // SAFETY: the caller says that there is a 0, and this goes no further.
        unsafe {
            while *start.add(length) != 0 {
                length += 1;
            }
            narrow(std::slice::from_raw_parts(start, length))
        }
    }

    fn default() -> String {
        let mut length = 0;
        // SAFETY: with no room for the name, this only says how long it is.
        unsafe { GetDefaultPrinterW(null_mut(), &mut length) };
        let mut name = vec![0; length as usize];
        // SAFETY: `name` has room for as many letters as `length` says.
        let has_name = unsafe { GetDefaultPrinterW(name.as_mut_ptr(), &mut length) } != 0;
        if has_name {
            narrow(&name)
        } else {
            String::new()
        }
    }

    pub fn list() -> Vec<Printer> {
        const LEVEL: u32 = 4;
        let kinds = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
        let (mut size, mut count) = (0, 0);
        // SAFETY: with no room for them, this only says how much it takes.
        unsafe { EnumPrintersW(kinds, null(), LEVEL, null_mut(), 0, &mut size, &mut count) };
        // In pieces of 8 bytes, for the pointers in it.
        let mut room = vec![0u64; (size as usize).div_ceil(8)];
        // SAFETY: `room` has at least `size` bytes.
        let is_listed = unsafe {
            let start = room.as_mut_ptr().cast();
            EnumPrintersW(kinds, null(), LEVEL, start, size, &mut size, &mut count)
        } != 0;
        if !is_listed || room.is_empty() {
            return Vec::new();
        }
        let default = default();
        // SAFETY: Windows has written this many of them to the start of `room`, whose texts are
        // further back in it.
        let names = unsafe {
            std::slice::from_raw_parts(room.as_ptr().cast::<PRINTER_INFO_4W>(), count as usize)
                .iter()
                .map(|printer| text_at(printer.pPrinterName))
                .collect::<Vec<_>>()
        };
        names
            .into_iter()
            .map(|name| Printer {
                is_default: name == default,
                name,
            })
            .collect()
    }

    /// What the printer's driver needs to know about the paper, or None for its usual way.
    fn settings(name: &[u16], order: &Order) -> Option<Vec<u64>> {
        let mut printer = Default::default();
        // SAFETY: the name ends with a 0.
        if unsafe { OpenPrinterW(name.as_ptr(), &mut printer, null()) } == 0 {
            return None;
        }
        // SAFETY: the printer is open until `ClosePrinter`. The driver says how much room it needs,
        // `mode` has that and starts with a `DEVMODEW`, which the driver has filled in before it
        // is changed.
        unsafe {
            let ask = |output, input, what| {
                DocumentPropertiesW(null_mut(), printer, name.as_ptr(), output, input, what)
            };
            let size = ask(null_mut(), null(), 0);
            let size = usize::try_from(size)
                .unwrap_or(0)
                .max(size_of::<DEVMODEW>());
            let mut room = vec![0u64; size.div_ceil(8)];
            let mode = room.as_mut_ptr().cast::<DEVMODEW>();
            let mut is_right = ask(mode, null(), DM_OUT_BUFFER) >= 0;
            if is_right {
                let sheet = &mut (*mode).Anonymous1.Anonymous1;
                sheet.dmOrientation = if order.form.is_landscape {
                    DMORIENT_LANDSCAPE as i16
                } else {
                    DMORIENT_PORTRAIT as i16
                };
                sheet.dmPaperSize = match order.form.paper {
                    Paper::A3 => DMPAPER_A3,
                    Paper::A4 => DMPAPER_A4,
                    Paper::A5 => DMPAPER_A5,
                    Paper::Letter => DMPAPER_LETTER,
                    Paper::Legal => DMPAPER_LEGAL,
                } as i16;
                sheet.dmCopies = order.copies as i16;
                (*mode).dmFields |= DM_ORIENTATION | DM_PAPERSIZE | DM_COPIES;
                is_right = ask(mode, mode, DM_IN_BUFFER | DM_OUT_BUFFER) >= 0;
            }
            ClosePrinter(printer);
            is_right.then_some(room)
        }
    }

    /// A printer that is ready to be drawn on. Ends what has begun when it is dropped.
    struct Device {
        context: HDC,
        is_printing: bool,
    }

    impl Drop for Device {
        fn drop(&mut self) {
            // SAFETY: the context is from `CreateDCW`, and nobody has it after this.
            unsafe {
                if self.is_printing {
                    AbortDoc(self.context);
                }
                DeleteDC(self.context);
            }
        }
    }

    fn check(what: &str, is_right: bool) -> Result<(), Trouble> {
        if is_right {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // The user has closed a window of the printer's own, such as for the name of a file.
        const ERROR_CANCELLED: i32 = 1223;
        Err(match error.raw_os_error() {
            Some(ERROR_CANCELLED) => Trouble::Cancelled,
            _ => Trouble::Error(format!("{what}: {error}")),
        })
    }

    pub fn print(
        printer: &str,
        order: &Order,
        steps: &Receiver<Step>,
        done: &dyn Fn(),
    ) -> Result<(), Trouble> {
        let name = wide(printer);
        let mode = settings(&name, order);
        let mode = mode.as_ref().map_or(null(), |mode| mode.as_ptr().cast());
        // SAFETY: the name ends with a 0, and `mode` is null or comes from the printer's driver.
        let context = unsafe { CreateDCW(null(), name.as_ptr(), null(), mode) };
        check("The printer does not answer", !context.is_null())?;
        let mut device = Device {
            context,
            is_printing: false,
        };
        let title = wide(&order.title);
        let document = DOCINFOW {
            cbSize: size_of::<DOCINFOW>() as i32,
            lpszDocName: title.as_ptr(),
            ..Default::default()
        };
        // SAFETY: the context is from above, and the title lives until the end.
        let is_started = unsafe { StartDocW(context, &document) } > 0;
        check("The printer does not start", is_started)?;
        device.is_printing = true;
        loop {
            match steps.recv() {
                Ok(Step::Sheet(sheet)) => {
                    // SAFETY: the document has started.
                    check("The printer has stopped", unsafe { StartPage(context) } > 0)?;
                    draw(context, &sheet)?;
                    // SAFETY: the page has started.
                    check("The printer has stopped", unsafe { EndPage(context) } > 0)?;
                    done();
                }
                Ok(Step::End) => break,
                Err(_) => return Err(Trouble::Cancelled),
            }
        }
        device.is_printing = false;
        // SAFETY: the document has started, and no page is open.
        check("The printer has stopped", unsafe { EndDoc(context) } > 0)
    }

    fn draw(context: HDC, sheet: &Sheet) -> Result<(), Trouble> {
        // SAFETY: the context is a printer's, which knows all of these.
        let ask = |what: u32| f64::from(unsafe { GetDeviceCaps(context, what as i32) });
        let (across, down) = (ask(LOGPIXELSX), ask(LOGPIXELSY));
        // Its own places count from where it can start to print.
        let left = MARGIN * across - ask(PHYSICALOFFSETX);
        let top = MARGIN * down - ask(PHYSICALOFFSETY);
        let (width, height) = sheet.picture.dimensions();
        let right = left + f64::from(width) / RESOLUTION * across;
        let y = |row: u32| (top + f64::from(row) / RESOLUTION * down).round() as i32;
        let row_bytes = (width as usize * 3).next_multiple_of(4);
        // SAFETY: as above.
        unsafe { SetStretchBltMode(context, HALFTONE) };
        for first in (0..height).step_by(ROWS as usize) {
            let rows = ROWS.min(height - first);
            let mut bytes = vec![255u8; row_bytes * rows as usize];
            for row in 0..rows {
                let line = &mut bytes[row as usize * row_bytes..][..width as usize * 3];
                for (x, pixel) in line.chunks_exact_mut(3).enumerate() {
                    let [red, green, blue, _] = sheet.picture.get_pixel(x as u32, first + row).0;
                    pixel.copy_from_slice(&[blue, green, red]);
                }
            }
            if bytes.iter().all(|byte| *byte == 255) {
                continue;
            }
            let about = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    // Less than 0 means from the top.
                    biHeight: -(rows as i32),
                    biPlanes: 1,
                    biBitCount: 24,
                    biCompression: BI_RGB,
                    ..Default::default()
                },
                ..Default::default()
            };
            let (left, right) = (left.round() as i32, right.round() as i32);
            let (start, end) = (y(first), y(first + rows));
            // SAFETY: `bytes` has as many rows as `about` says, each padded to 4 bytes.
            let drawn = unsafe {
                StretchDIBits(
                    context,
                    left,
                    start,
                    right - left,
                    end - start,
                    0,
                    0,
                    width as i32,
                    rows as i32,
                    bytes.as_ptr().cast(),
                    &about,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                )
            };
            // 0 is a mistake as well, and so is less than that.
            check("The printer cannot draw this page", drawn > 0)?;
        }
        Ok(())
    }
}
