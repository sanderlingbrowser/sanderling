//! Removes Sanderling. Windows starts it from its list of apps. `/S` asks nothing.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    sanderling_updater::windows::load_from_system_only();
    let is_silent = std::env::args().skip(1).any(|argument| argument == "/S");
    match windows::run(is_silent) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            if !is_silent {
                sanderling_updater::windows::show_error(&error);
            }
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This is only for Windows.");
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::path::PathBuf;
    use std::process::Command;

    use sanderling_updater::install::Installation;
    use sanderling_updater::windows::{Question, ask, unregister};
    use sanderling_updater::{NAME, UNINSTALLER};

    /// Comes before the folder of the installation, in the copy that does the work.
    const FROM: &str = "/from";

    pub fn run(is_silent: bool) -> Result<(), String> {
        let mut arguments = std::env::args_os().skip(1);
        let from = arguments
            .by_ref()
            .find(|argument| argument == FROM)
            .and_then(|_| arguments.next());
        match from {
            Some(root) => remove(&Installation::new(PathBuf::from(root)), is_silent),
            None => go_elsewhere(is_silent),
        }
        .map_err(|error| format!("Sanderling could not be removed: {error}"))
    }

    /// Windows does not delete a program that runs, so a copy in the folder for temporary files
    /// does the work.
    fn go_elsewhere(is_silent: bool) -> io::Result<()> {
        let program = std::env::current_exe()?;
        let root = program.parent().ok_or(io::ErrorKind::NotFound)?;
        let folder = std::env::temp_dir().join(format!("sanderling-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        let copy = folder.join(UNINSTALLER);
        std::fs::copy(&program, &copy)?;
        let mut command = Command::new(copy);
        command.arg(FROM).arg(root).current_dir(folder);
        if is_silent {
            command.arg("/S");
        }
        command.spawn()?;
        Ok(())
    }

    fn remove(installation: &Installation, is_silent: bool) -> io::Result<()> {
        let with_data = !is_silent && {
            let answer = ask(&Question {
                heading: "Remove Sanderling?",
                text: "This removes the browser from this computer.",
                button: "Remove",
                check_box: Some("Also delete my bookmarks, history, sign-ins and settings"),
                is_checked: false,
            });
            match answer {
                Some(with_data) => with_data,
                None => return Ok(()),
            }
        };
        while let Err(error) = installation.remove() {
            if is_silent || error.kind() != io::ErrorKind::WouldBlock {
                return Err(error);
            }
            let answer = ask(&Question {
                heading: "Sanderling is still running",
                text: "Close all its windows first.",
                button: "Try again",
                check_box: None,
                is_checked: false,
            });
            if answer.is_none() {
                return Ok(());
            }
        }
        unregister();
        if with_data && let Some(folder) = std::env::var_os("LOCALAPPDATA") {
            // The same folder as `data_folder` in the browser.
            std::fs::remove_dir_all(PathBuf::from(folder).join(NAME))?;
        }
        Ok(())
    }
}
