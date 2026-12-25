//! Prints how long pages take to load and how much memory they use.
//!
//! `cargo run --release --bin bench -- [--runs N] [URL...]`
//!
//! Without addresses it loads the test pages in `pages/`.

use std::error::Error;
use std::process::ExitCode;

use sanderling::bench::{self, PAGES, Server};
use sanderling::measure::Measurement;

const MIB: f64 = 1024.0 * 1024.0;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("bench: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut runs = 5;
    let mut urls = Vec::new();
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        if argument == "--runs" {
            runs = arguments.next().ok_or("--runs needs a number")?.parse()?;
        } else {
            urls.push(argument);
        }
    }
    if runs == 0 {
        return Err("--runs needs to be at least 1".into());
    }

    let browser = std::env::current_exe()?
        .with_file_name(format!("sanderling{}", std::env::consts::EXE_SUFFIX));
    if !browser.exists() {
        return Err("build the browser first: cargo build --release".into());
    }

    println!("Median of {runs} runs, each in a new copy of the browser.\n");
    println!(
        "{:<32} {:>10} {:>10} {:>12} {:>12} {:>12}",
        "page", "start ms", "load ms", "private MiB", "in RAM MiB", "peak MiB"
    );
    if urls.is_empty() {
        let server = Server::start()?;
        for page in PAGES {
            let results = repeat(runs, || bench::measure_page(&browser, &server, page))?;
            print_row(page.name, &results);
        }
    } else {
        for url in &urls {
            print_row(url, &repeat(runs, || bench::measure(&browser, url))?);
        }
    }
    Ok(())
}

fn repeat(
    runs: usize,
    mut measure: impl FnMut() -> Result<Measurement, Box<dyn Error>>,
) -> Result<Vec<Measurement>, Box<dyn Error>> {
    (0..runs).map(|_| measure()).collect()
}

fn print_row(name: &str, results: &[Measurement]) {
    let median =
        |value: fn(&Measurement) -> f64| bench::median(results.iter().map(value).collect());
    println!(
        "{:<32} {:>10.0} {:>10.0} {:>12.1} {:>12.1} {:>12.1}",
        name,
        median(|m| m.startup_ms),
        median(|m| m.load_ms),
        median(|m| m.memory.private_bytes as f64 / MIB),
        median(|m| m.memory.resident_bytes as f64 / MIB),
        median(|m| m.memory.peak_resident_bytes as f64 / MIB),
    );
}
