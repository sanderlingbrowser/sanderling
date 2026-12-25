//! Loads the test pages in Sanderling and in another browser, and prints what each one costs.
//!
//! `compare [--runs N] PATH-TO-OTHER-BROWSER`
//!
//! Both browsers are timed by the server the pages come from, and their memory is added up over
//! all of their processes. The other browser has to be based on Chromium, like Brave.
//!
//! It opens many windows, so it only runs on a desktop that nobody is looking at.

use std::error::Error;
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("compare: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn run() -> Result<(), Box<dyn Error>> {
    windows::run()
}

#[cfg(not(windows))]
fn run() -> Result<(), Box<dyn Error>> {
    Err("this only works on Windows".into())
}

#[cfg(windows)]
mod windows {
    use std::error::Error;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use sanderling::bench::{self, PAGES, Server, TestPage};
    use sanderling::memory;
    use sanderling::processes::Descendants;
    use windows_sys::Win32::System::StationsAndDesktops::{
        GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;

    const USAGE: &str = "usage: compare [--runs N] PATH-TO-OTHER-BROWSER";
    const MIB: f64 = 1024.0 * 1024.0;

    /// How long a loaded page is left alone before its memory is measured.
    const SETTLE: Duration = Duration::from_secs(2);

    /// How long files of a browser that has ended may stay locked.
    const UNLOCK_TIMEOUT: Duration = Duration::from_secs(10);

    struct Browser {
        name: String,
        path: PathBuf,
        arguments: Vec<String>,
    }

    struct Cost {
        /// From starting the browser to the page having loaded.
        open_ms: f64,
        /// From the page being requested to the page having loaded.
        load_ms: f64,
        private_bytes: u64,
        processes: usize,
    }

    pub fn run() -> Result<(), Box<dyn Error>> {
        if desktop_name()?.eq_ignore_ascii_case("Default") {
            return Err("this opens many windows, so start it on a separate desktop".into());
        }

        let mut runs = 5;
        let mut other = None;
        let mut arguments = std::env::args().skip(1);
        while let Some(argument) = arguments.next() {
            if argument == "--runs" {
                runs = arguments.next().ok_or(USAGE)?.parse()?;
            } else if other.is_none() && !argument.starts_with('-') {
                other = Some(PathBuf::from(argument));
            } else {
                return Err(USAGE.into());
            }
        }
        let other = other.ok_or(USAGE)?;
        if runs == 0 {
            return Err("--runs needs to be at least 1".into());
        }
        let sanderling = std::env::current_exe()?.with_file_name("sanderling.exe");
        for path in [&sanderling, &other] {
            if !path.is_file() {
                return Err(format!("there is no browser at {}", path.display()).into());
            }
        }

        let descendants = Descendants::track()?;
        // Fails if the folder exists, so that no real profile can ever be used or deleted.
        let profile =
            std::env::temp_dir().join(format!("sanderling-compare-{}", std::process::id()));
        std::fs::create_dir(&profile)?;
        let name = other.file_stem().unwrap_or_default().to_string_lossy();
        let browsers = [
            Browser {
                name: "sanderling".into(),
                path: sanderling,
                arguments: Vec::new(),
            },
            Browser {
                name: name.into_owned(),
                arguments: chromium_arguments(&profile),
                path: other,
            },
        ];

        let compared = compare(&browsers, runs, &descendants);
        let ended = descendants.end();
        let removed = remove(&profile);
        compared?;
        ended?;
        removed.map_err(|error| format!("could not delete {}: {error}", profile.display()))?;
        Ok(())
    }

    fn chromium_arguments(profile: &Path) -> Vec<String> {
        let mut arguments = vec![format!("--user-data-dir={}", profile.display())];
        arguments.extend(
            [
                "--no-first-run",
                "--no-default-browser-check",
                "--hide-crash-restore-bubble",
                // Nobody can see this desktop, but the page has to be drawn all the same.
                "--disable-features=CalculateNativeWinOcclusion",
                "--window-size=1280,800",
            ]
            .map(String::from),
        );
        arguments
    }

    fn compare(
        browsers: &[Browser],
        runs: usize,
        descendants: &Descendants,
    ) -> Result<(), Box<dyn Error>> {
        let server = Server::start()?;
        // The first start sets up a profile and reads the program from disk.
        for browser in browsers {
            measure(browser, &server, &PAGES[0], descendants)?;
        }

        println!("Median of {runs} runs, each in a new copy of the browser.\n");
        println!(
            "{:<12} {:<12} {:>10} {:>10} {:>12} {:>10}",
            "page", "browser", "open ms", "load ms", "private MiB", "processes"
        );
        for page in PAGES {
            let mut costs: Vec<Vec<Cost>> = browsers.iter().map(|_| Vec::new()).collect();
            // Taking turns spreads whatever else the computer is doing over both browsers.
            for _ in 0..runs {
                for (browser, costs) in browsers.iter().zip(&mut costs) {
                    costs.push(measure(browser, &server, page, descendants)?);
                }
            }
            for (browser, costs) in browsers.iter().zip(&costs) {
                let median =
                    |value: fn(&Cost) -> f64| bench::median(costs.iter().map(value).collect());
                println!(
                    "{:<12} {:<12} {:>10.0} {:>10.0} {:>12.1} {:>10.0}",
                    page.name,
                    browser.name,
                    median(|cost| cost.open_ms),
                    median(|cost| cost.load_ms),
                    median(|cost| cost.private_bytes as f64 / MIB),
                    median(|cost| cost.processes as f64),
                );
            }
        }
        Ok(())
    }

    /// Opens a page in a new copy of a browser, measures it and closes the browser.
    fn measure(
        browser: &Browser,
        server: &Server,
        page: &TestPage,
        descendants: &Descendants,
    ) -> Result<Cost, Box<dyn Error>> {
        server.forget_loads();
        let started = Instant::now();
        let mut child = Command::new(&browser.path)
            .args(&browser.arguments)
            .arg(server.reporting_url(page))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let cost = cost(started, server, page, descendants);
        descendants.end()?;
        child.wait()?;
        cost.map_err(|error| format!("{} on {}: {error}", browser.name, page.name).into())
    }

    fn cost(
        started: Instant,
        server: &Server,
        page: &TestPage,
        descendants: &Descendants,
    ) -> Result<Cost, Box<dyn Error>> {
        let load = server.wait_for_load(page)?;
        thread::sleep(SETTLE);
        let (private_bytes, processes) = private_bytes(descendants)?;
        Ok(Cost {
            open_ms: millis(load.loaded - started),
            load_ms: millis(load.loaded - load.requested),
            private_bytes,
            processes,
        })
    }

    /// The private memory of all processes together, and how many there are.
    fn private_bytes(descendants: &Descendants) -> io::Result<(u64, usize)> {
        let mut total = 0;
        let mut count = 0;
        for id in descendants.ids()? {
            match memory::of_process(id) {
                Ok(memory) => {
                    total += memory.private_bytes;
                    count += 1;
                }
                // Leaving out a process that is still running would make the browser look lighter.
                Err(error) if descendants.ids()?.contains(&id) => return Err(error),
                Err(_) => {}
            }
        }
        if count == 0 {
            return Err(io::Error::other("the browser is no longer running"));
        }
        Ok((total, count))
    }

    fn remove(folder: &Path) -> io::Result<()> {
        let deadline = Instant::now() + UNLOCK_TIMEOUT;
        loop {
            match std::fs::remove_dir_all(folder) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(200)),
                result => return result,
            }
        }
    }

    /// The desktop that windows of this program, and of programs it starts, appear on.
    fn desktop_name() -> io::Result<String> {
        let mut name = [0u16; 256];
        let mut bytes = 0;
        // SAFETY: `name` is writable and its size in bytes is given. The desktop handle belongs
        // to the thread and must not be closed.
        let ok = unsafe {
            GetUserObjectInformationW(
                GetThreadDesktop(GetCurrentThreadId()),
                UOI_NAME,
                name.as_mut_ptr().cast(),
                size_of_val(&name) as u32,
                &mut bytes,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let length = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        Ok(String::from_utf16_lossy(&name[..length]))
    }

    fn millis(duration: Duration) -> f64 {
        duration.as_secs_f64() * 1000.0
    }
}
