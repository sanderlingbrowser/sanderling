// A program that opens windows, so that Windows does not give it a console.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod address;
mod agent;
mod bookmarks;
mod browser;
mod canvas;
mod color_picker;
#[cfg(windows)]
mod console;
mod download_list;
mod editor;
mod files;
mod find_bar;
#[cfg(windows)]
mod frames;
mod full_screen_note;
mod history;
mod import;
mod import_dialog;
mod keys;
#[cfg(target_os = "macos")]
mod mac;
mod menu;
mod notice;
mod notices;
mod on_screen;
mod overlay;
mod picture;
mod popup;
mod print_window;
mod printing;
mod private;
mod private_note;
mod running;
mod session;
mod settings;
mod side;
mod sign_in;
#[cfg(unix)]
mod signals;
mod start_page;
mod strip;
mod suggestions;
mod tabs;
mod text;
mod text_field;
mod text_size;
mod updates;
mod window;

// Asks laptops with two GPUs for the fast one. Without it surfman prints a warning to
// standard output, which breaks the JSON from `--measure`.
#[cfg(windows)]
surfman::declare_surfman!();

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

const USAGE: &str = "usage: sanderling [--private] [--left-monitor] [--allow-ads] [--extension FOLDER]... [--reopen FILE] [URL]
       sanderling --measure [--allow-ads] [--extension FOLDER]... URL
       sanderling --pdf FILE [--allow-ads] URL
For AI agents, each with a profile of its own:
       sanderling --mcp [--show] [--left-monitor] [--allow-ads]
       sanderling --read [--allow-ads] URL
       sanderling --mcp-setup";

fn main() -> ExitCode {
    let started = Instant::now();
    servo_allocator::save_memory();
    if let Some(token) = content_process_token() {
        // Pages have timers.
        #[cfg(windows)]
        sanderling_sandbox::wait_exactly();
        servo::run_content_process(token);
        return ExitCode::SUCCESS;
    }
    #[cfg(windows)]
    {
        // The program loads its libraries late, see build.rs. This one has to be there before
        // anything draws, or Windows picks its own and passes over one that lies beside the program,
        // such as Mesa on computers without a graphics card.
        // SAFETY: this runs nothing but the library's start.
        unsafe {
            windows_sys::Win32::System::LibraryLoader::LoadLibraryA(c"opengl32.dll".as_ptr().cast())
        };
        console::attach();
        // Otherwise Windows rounds waiting up to 15.6 ms, also for the timers of pages. It ends
        // with the process, and other programs do not notice.
        // SAFETY: this only changes how exact timers are.
        unsafe { windows_sys::Win32::Media::timeBeginPeriod(1) };
    }
    match start(started) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sanderling: {error}");
            #[cfg(windows)]
            console::show_error(&error.to_string());
            ExitCode::FAILURE
        }
    }
}

/// Set when the browser has started this program again, to run pages.
fn content_process_token() -> Option<String> {
    let mut arguments = std::env::args().skip(1);
    (arguments.next()? == "--content-process").then(|| arguments.next())?
}

fn start(started: Instant) -> Result<(), Box<dyn Error>> {
    let mut measure = false;
    let mut pdf = None;
    let mut left_monitor = false;
    let mut allow_ads = false;
    let (mut is_private, mut is_from_browser) = (false, false);
    let (mut mcp, mut read, mut show) = (false, false, false);
    let mut address = None;
    let mut reopen = None;
    let mut extensions = Vec::new();
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--measure" => measure = true,
            "--pdf" => pdf = Some(PathBuf::from(arguments.next().ok_or(USAGE)?)),
            "--left-monitor" => left_monitor = true,
            "--allow-ads" => allow_ads = true,
            private::OPTION => is_private = true,
            private::TALK_OPTION => is_from_browser = true,
            "--mcp" => mcp = true,
            "--read" => read = true,
            "--show" => show = true,
            "--mcp-setup" => {
                print!("{}", agent::setup());
                return Ok(());
            }
            "--extension" => extensions.push(PathBuf::from(arguments.next().ok_or(USAGE)?)),
            // Passed by the browser itself when it restarts for an update.
            "--reopen" => reopen = Some(PathBuf::from(arguments.next().ok_or(USAGE)?)),
            _ if argument.starts_with('-') || address.is_some() => return Err(USAGE.into()),
            _ => address = Some(argument),
        }
    }
    let job = match (mcp, read, &address) {
        (true, false, None) => Some(agent::Job::Serve),
        (false, true, Some(address)) => Some(agent::Job::Read(address.clone())),
        (false, false, _) => None,
        _ => return Err(USAGE.into()),
    };
    if job.is_some() && (measure || pdf.is_some() || is_private || !extensions.is_empty()) || job.is_none() && show {
        return Err(USAGE.into());
    }
    let mut url = address.as_deref().and_then(address::parse);
    let is_hidden = measure || pdf.is_some();
    if is_hidden && (url.is_none() || is_private || measure && pdf.is_some()) || is_from_browser && !is_private {
        return Err(USAGE.into());
    }
    if is_private {
        url = private::begin(is_from_browser).or(url);
    }

    // The library would send keys for the first group and P-384. Most servers take X25519, and would
    // have to ask for it, which takes a round trip on the first visit.
    use rustls::crypto::aws_lc_rs::{self, kx_group};
    rustls::crypto::CryptoProvider {
        kx_groups: vec![
            kx_group::X25519MLKEM768,
            kx_group::X25519,
            kx_group::SECP256R1,
            kx_group::SECP384R1,
        ],
        ..aws_lc_rs::default_provider()
    }
    .install_default()
    .map_err(|_| "could not set up secure connections")?;
    if let Some(job) = job {
        return agent::run(agent::Options {
            job,
            show,
            left_monitor,
            allow_ads,
        });
    }
    browser::run(browser::Options {
        url,
        measure,
        pdf,
        left_monitor,
        allow_ads,
        extensions,
        reopen,
        started,
    })
}
