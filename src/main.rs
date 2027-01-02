// A program that opens windows, so that Windows does not give it a console.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// The page of settings gets them all in one `json!`.
#![recursion_limit = "256"]

mod address;
mod agent;
mod ahead;
mod appearance;
mod avatars;
mod awake;
mod bookmarks;
mod browser;
mod canvas;
mod capture;
mod capture_dialog;
mod capture_sign;
mod color_picker;
mod companion;
#[cfg(windows)]
mod console;
mod default_browser;
#[cfg(windows)]
mod docked;
mod download_list;
mod drawing;
mod driver;
mod editor;
mod files;
mod film_places;
mod find_bar;
mod focus_ring;
mod frame;
#[cfg(windows)]
mod frames;
mod full_screen_note;
mod history;
mod import;
mod import_dialog;
mod inspect;
mod keys;
#[cfg(target_os = "macos")]
mod mac;
mod memory_page;
mod menu;
mod moving;
mod next_page;
mod no_sandbox;
mod notice;
mod notices;
mod on_screen;
mod overlay;
mod page_control;
mod page_note;
mod parts;
mod permissions;
mod passkey_window;
mod picture;
mod popup;
mod print_window;
mod printing;
mod private;
mod profiles;
mod push;
mod question;
mod model_files;
mod model_page;
mod report_page;
mod focus;
mod focus_page;
mod running;
mod saving;
mod screen_chooser;
mod sealing;
mod session;
mod settings;
mod reader;
mod settings_page;
mod side;
mod side_panel;
mod small_window;
mod sign_in;
#[cfg(unix)]
mod signals;
mod start_page;
mod strip;
mod suggestions;
mod system_name;
mod tab_color;
mod tabs;
mod text;
mod text_field;
mod text_size;
mod updates;
mod usage;
mod welcome;
mod whats_new;
mod web_notifications;
mod window;

// Asks laptops with two GPUs for the fast one. Without it surfman prints a warning to
// standard output, which breaks the JSON from `--measure`.
#[cfg(windows)]
surfman::declare_surfman!();

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

const USAGE: &str = "usage: sanderling [--profile=ID] [--private] [--left-monitor] [--allow-ads] [--extension FOLDER]... [--reopen FILE] [URL]
       sanderling --measure [--allow-ads] [--extension FOLDER]... URL
       sanderling --pdf FILE [--allow-ads] URL
       sanderling --version
For AI agents, each with a profile of its own:
       sanderling --mcp [--show] [--left-monitor] [--allow-ads]
       sanderling --read [--allow-ads] URL
       sanderling --mcp-setup
For programs that test web sites, over WebDriver (such as Selenium):
       sanderling --webdriver[=PORT] [--show] [--left-monitor] [--allow-files]
For programs that speak Chrome's DevTools protocol (such as Playwright and Puppeteer):
       sanderling --remote-debugging-port[=PORT] [--show] [--left-monitor] [--allow-files]
                  [--ignore-certificate-errors]";

fn main() -> ExitCode {
    let started = Instant::now();
    servo_allocator::save_memory();
    if let Some((run, token)) = process_of_browser() {
        // Pages have timers.
        #[cfg(windows)]
        sanderling_sandbox::wait_exactly();
        sanderling::crashes::remember();
        run(token, sanderling::crashes::last);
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

/// What to do when the browser has started this program again, to run pages, to decode films or to draw.
fn process_of_browser() -> Option<(fn(String, fn() -> Option<String>), String)> {
    let mut arguments = std::env::args().skip(1);
    let run: fn(_, _) = match arguments.next()?.as_str() {
        "--content-process" => servo::run_content_process,
        servo::DECODER_PROCESS => servo::run_decoder_process,
        servo::DRAWING_PROCESS => servo::run_drawing_process,
        servo::GRAPHICS_PROCESS => servo::run_graphics_process,
        servo::NETWORK_PROCESS => servo::run_network_process,
        sanderling_voice::PROCESS => sanderling_voice::run,
        _ => return None,
    };
    Some((run, arguments.next()?))
}

fn start(started: Instant) -> Result<(), Box<dyn Error>> {
    let mut measure = false;
    let mut pdf = None;
    let mut left_monitor = false;
    let mut allow_ads = false;
    let (mut is_private, mut is_from_browser) = (false, false);
    let (mut mcp, mut read, mut show) = (false, false, false);
    let (mut driver_port, mut is_driven, mut allow_files) = (None, false, false);
    let (mut protocol_port, mut has_driven_tabs, mut ignore_certificates) = (None, false, false);
    let (mut address, mut opened) = (None, None);
    let (mut reopen, mut profile) = (None, None);
    let mut extensions = Vec::new();
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            "--compile-filter-lists" => {
                let folder = PathBuf::from(arguments.next().ok_or(USAGE)?);
                if arguments.next().is_some() {
                    return Err(USAGE.into());
                }
                sanderling::ad_block::lists::compile_bundled(&folder)?;
                return Ok(());
            }
            "--measure" => measure = true,
            "--pdf" => pdf = Some(PathBuf::from(arguments.next().ok_or(USAGE)?)),
            "--left-monitor" => left_monitor = true,
            "--allow-ads" => allow_ads = true,
            private::OPTION => is_private = true,
            private::TALK_OPTION => is_from_browser = true,
            "--mcp" => mcp = true,
            "--read" => read = true,
            "--show" => show = true,
            "--webdriver" => driver_port = Some(driver::PORT),
            // Passed by the driver to the browser that it starts for each session.
            driver::SESSION_OPTION => is_driven = true,
            "--remote-debugging-port" => protocol_port = Some(driver::PROTOCOL_PORT),
            driver::TABS_OPTION => has_driven_tabs = true,
            "--allow-files" => allow_files = true,
            "--ignore-certificate-errors" => ignore_certificates = true,
            // A new version has to answer this before it takes the place of an old one.
            sanderling_updater::whole::VERSION_OPTION => {
                println!("{} {}", sanderling::NAME, updates::name_of_this_version());
                return Ok(());
            }
            "--mcp-setup" => {
                print!("{}", agent::setup());
                return Ok(());
            }
            // Everything after it is the address, also what looks like an option: links in other
            // programs must not be able to use those.
            sanderling_updater::OPEN => {
                let rest: Vec<_> = arguments.by_ref().collect();
                opened = address::from_outside(&rest.join(" "));
            }
            "--extension" => extensions.push(PathBuf::from(arguments.next().ok_or(USAGE)?)),
            // Passed by the browser itself when it restarts for an update.
            "--reopen" => reopen = Some(PathBuf::from(arguments.next().ok_or(USAGE)?)),
            _ if argument.starts_with(profiles::OPTION) => {
                profile = Some(argument[profiles::OPTION.len()..].to_owned());
            }
            _ if argument.starts_with("--webdriver=") => {
                let port = argument.trim_start_matches("--webdriver=");
                driver_port = Some(port.parse().map_err(|_| USAGE)?);
            }
            _ if argument.starts_with("--remote-debugging-port=") => {
                let port = argument.trim_start_matches("--remote-debugging-port=");
                protocol_port = Some(port.parse().map_err(|_| USAGE)?);
            }
            _ if argument.starts_with('-') || address.is_some() => return Err(USAGE.into()),
            _ => address = Some(argument),
        }
    }
    let is_by_hand = !measure && pdf.is_none() && !mcp && !read
        && driver_port.is_none() && !is_driven && protocol_port.is_none() && !has_driven_tabs;
    if profile.is_some() && !is_by_hand {
        return Err(USAGE.into());
    }
    let is_switch = profiles::begin(profile.as_deref(), is_by_hand)?;
    let is_for_protocol = protocol_port.is_some() || has_driven_tabs;
    if ignore_certificates && !is_for_protocol {
        return Err(USAGE.into());
    }
    if driver_port.is_some() || is_driven || is_for_protocol {
        let is_alone = !measure && pdf.is_none() && !is_private && !mcp && !read && !allow_ads;
        if !is_alone || address.is_some() || reopen.is_some() || !extensions.is_empty() {
            return Err(USAGE.into());
        }
        let options = driver::Options { show, left_monitor, allow_files, ignore_certificates };
        if let Some(port) = driver_port {
            return driver::serve(port, options);
        }
        if let Some(port) = protocol_port {
            return driver::serve_protocol(port, options);
        }
        sanderling_crypto::provider()
            .install_default()
            .map_err(|_| "could not set up secure connections")?;
        return match has_driven_tabs {
            true => driver::run_tabs(options),
            false => driver::run_session(options),
        };
    }
    if allow_files {
        return Err(USAGE.into());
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
    let mut url = address.as_deref().and_then(address::parse).or(opened);
    let is_hidden = measure || pdf.is_some();
    if is_hidden && (url.is_none() || is_private || measure && pdf.is_some()) || is_from_browser && !is_private {
        return Err(USAGE.into());
    }
    if is_private {
        url = private::begin(is_from_browser).or(url);
    }

    sanderling_crypto::provider()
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
        is_switch,
        reopen,
        started,
    })
}
