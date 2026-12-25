//! Starts the version of Sanderling that is current, with the same arguments. Shortcuts point
//! to it, so it has to stay small and quick.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::{Command, ExitCode};

use sanderling_updater::install::Installation;

fn main() -> ExitCode {
    #[cfg(windows)]
    sanderling_updater::windows::load_from_system_only();
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let error =
                format!("Sanderling could not start: {error}\n\nInstalling it again helps.");
            eprintln!("{error}");
            #[cfg(windows)]
            sanderling_updater::windows::show_error(&error);
            ExitCode::FAILURE
        }
    }
}

fn start() -> Result<(), String> {
    let program = std::env::current_exe().map_err(|error| error.to_string())?;
    let root = program.parent().ok_or("it is not in a folder")?;
    let installation = Installation::new(root.to_owned());
    // The second is the version before, if the first is broken.
    let mut result = Err("there is no version of it here".to_owned());
    for _ in 0..2 {
        let Some(program) = installation.choose() else {
            break;
        };
        let mut command = Command::new(&program);
        command.args(std::env::args_os().skip(1));
        match run(command) {
            Ok(()) => return Ok(()),
            Err(error) => result = Err(error.to_string()),
        }
        if !installation.give_up() {
            break;
        }
    }
    result
}

#[cfg(unix)]
fn run(mut command: Command) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    // Takes the place of this process.
    Err(command.exec())
}

#[cfg(not(unix))]
fn run(mut command: Command) -> std::io::Result<()> {
    let child = command.spawn()?;
    #[cfg(windows)]
    sanderling_updater::windows::let_come_to_front(child.id());
    drop(child);
    Ok(())
}
