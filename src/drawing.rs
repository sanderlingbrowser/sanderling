//! What happens when the system's graphics driver does not start: on Linux the browser starts
//! again, without the driver. Mesa draws on the processor then, which is slower but works.

use std::error::Error;
use std::fmt;

/// Why nothing can be drawn to the window.
#[derive(Debug)]
pub struct Failed(pub String);

impl fmt::Display for Failed {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        if cfg!(target_os = "linux") {
            // The error is that of the last of several ways to draw, which says nothing here.
            formatter.write_str(
                "could not set up drawing for the window, because the graphics driver does not \
                 start. If the system was updated, restarting the computer may help",
            )
        } else {
            write!(
                formatter,
                "could not set up drawing for the window: {}",
                self.0
            )
        }
    }
}

impl Error for Failed {}

/// Starts the browser again without the graphics driver, in this same process, if that is what
/// failed and was not tried yet. Returns only if it does not start.
#[cfg(target_os = "linux")]
pub fn start_without_driver(error: &(dyn Error + 'static)) {
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    /// Set in the second try.
    const TRIED: &str = "SANDERLING_WITHOUT_DRIVER";
    /// Where the system says that Mesa is there. A driver that does not start would be asked first
    /// otherwise.
    const MESA: [&str; 2] = [
        "/usr/share/glvnd/egl_vendor.d/50_mesa.json",
        "/etc/glvnd/egl_vendor.d/50_mesa.json",
    ];

    // The browser that opened this private one has said what to open, and does not say it twice.
    if !error.is::<Failed>()
        || std::env::var_os(TRIED).is_some()
        || crate::private::is_from_browser()
    {
        return;
    }
    let Ok(program) = std::env::current_exe() else {
        return;
    };
    eprintln!("sanderling: {error}. Trying without the driver, which is slower.");
    let mut command = Command::new(program);
    crate::profiles::on_current(&mut command)
        .args(std::env::args_os().skip(1))
        .env(TRIED, "1")
        .env("LIBGL_ALWAYS_SOFTWARE", "1");
    if let Some(mesa) = MESA.into_iter().find(|file| Path::new(file).exists()) {
        command.env("__EGL_VENDOR_LIBRARY_FILENAMES", mesa);
    }
    let error = command.exec();
    eprintln!("sanderling: could not start again: {error}");
}
