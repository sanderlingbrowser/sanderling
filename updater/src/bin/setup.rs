//! Installs the version of Sanderling that it was built with. `/S` asks nothing and shows
//! nothing, and does not start the browser.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::io;
use std::process::ExitCode;

use sanderling_updater::install::Installation;
use semver::Version;

#[cfg(has_package)]
const PACKAGE: Option<(&str, &[u8])> = Some((
    env!("SANDERLING_PACKAGE_VERSION"),
    include_bytes!(env!("SANDERLING_PACKAGE")),
));
#[cfg(not(has_package))]
const PACKAGE: Option<(&str, &[u8])> = None;

fn main() -> ExitCode {
    #[cfg(windows)]
    sanderling_updater::windows::load_from_system_only();
    let is_silent = std::env::args().skip(1).any(|argument| argument == "/S");
    match run(is_silent) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            #[cfg(windows)]
            if !is_silent {
                sanderling_updater::windows::show_error(&error);
            }
            ExitCode::FAILURE
        }
    }
}

fn run(is_silent: bool) -> Result<(), String> {
    let (version, package) = PACKAGE.ok_or("This setup program was built without a browser.")?;
    let version = Version::parse(version).map_err(|error| error.to_string())?;
    let installation = Installation::usual().ok_or("There is no folder to install in.")?;
    let work = {
        let (installation, version) = (installation.clone(), version.clone());
        move |on_desktop| install(&installation, &version, package, on_desktop)
    };
    #[cfg(windows)]
    if !is_silent {
        if sanderling_updater::announcement::is_translated() {
            return Err(
                "This Sanderling is for Intel and AMD processors, and would show no pages on \
                 this computer. See sanderlingbrowser.com for one for Windows on ARM."
                    .into(),
            );
        }
        use sanderling_updater::windows::{Question, ask, wait_for};
        let answer = ask(&Question {
            heading: "Install Sanderling?",
            text: &format!(
                "This is {version}, an early preview. Do not use it for banking, passwords or \
                 anything private yet.\n\nIt is installed for you only, in\n{}\nand keeps itself \
                 up to date.",
                installation.root().display()
            ),
            button: "Install",
            check_box: Some("Put an icon on the desktop"),
            is_checked: true,
        });
        let Some(on_desktop) = answer else {
            return Ok(());
        };
        wait_for("Installing Sanderling", move || work(on_desktop))?;
        // Not in the folder of the setup program, where others may have put files.
        std::process::Command::new(installation.launcher())
            .current_dir(installation.root())
            .spawn()
            .map_err(|error| format!("Sanderling is installed but did not start: {error}"))?;
        return Ok(());
    }
    let _ = is_silent;
    work(false)
}

fn install(
    installation: &Installation,
    version: &Version,
    package: &[u8],
    on_desktop: bool,
) -> Result<(), String> {
    let explain = |error: io::Error| match error.kind() {
        io::ErrorKind::WouldBlock => {
            "Sanderling is running. Close all its windows and try again.".to_owned()
        }
        _ => format!("Sanderling could not be installed: {error}"),
    };
    std::fs::create_dir_all(installation.root()).map_err(explain)?;
    let _lock = installation
        .begin_update()
        .ok_or("Sanderling is being updated right now. Try again in a minute.")?;
    // A newer one that is already there stays.
    let current = installation.state().current;
    let version = match current {
        Some(current) if current > *version => current,
        _ => {
            installation.install(version, package).map_err(explain)?;
            version.clone()
        }
    };
    installation.place_programs(&version).map_err(explain)?;
    #[cfg(windows)]
    sanderling_updater::windows::register(installation, &version)
        .and_then(|()| sanderling_updater::windows::add_shortcuts(installation, on_desktop))
        .map_err(|error| format!("Sanderling could not be added to the Start menu: {error}"))?;
    let _ = on_desktop;
    Ok(())
}
