//! Loads test pages in fresh copies of the browser and collects what they cost.
//!
//! The pages are served from this computer, so that the network does not affect the numbers.

use std::error::Error;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::measure::Measurement;

/// A page that has not loaded by now is reported as a failure.
const TIMEOUT: Duration = Duration::from_secs(60);

pub struct TestPage {
    pub name: &'static str,
    /// The title the page ends up with only if all of it worked.
    pub title: &'static str,
    html: &'static str,
}

pub const PAGES: &[TestPage] = &[
    // What the browser costs before a page adds anything.
    TestPage {
        name: "blank",
        title: "blank ready",
        html: include_str!("../pages/blank.html"),
    },
    // Mostly text: measures layout and fonts.
    TestPage {
        name: "article",
        title: "article ready",
        html: include_str!("../pages/article.html"),
    },
    // Thousands of elements built and restyled by script.
    TestPage {
        name: "app",
        title: "app ready",
        html: include_str!("../pages/app.html"),
    },
];

/// Tells the server that the page and everything in it has loaded, and what it is called now.
const REPORT: &str = r#"<script>
addEventListener("load", () => fetch("loaded/" + document.title.replaceAll(" ", "-")));
</script>
"#;

/// Serves `PAGES` for as long as the process runs.
///
/// Below `reporting/` it serves them with `REPORT` added. That way any browser can be timed,
/// always by the same clock.
pub struct Server {
    address: SocketAddr,
    events: Receiver<(Instant, Event)>,
}

/// Something that happened to a page below `reporting/`.
enum Event {
    Requested(&'static str),
    Loaded { title: String },
}

/// When a page was requested and when it had loaded.
pub struct Load {
    pub requested: Instant,
    pub loaded: Instant,
}

impl Server {
    pub fn start() -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let address = listener.local_addr()?;
        let (sender, events) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let sender = sender.clone();
                thread::spawn(move || {
                    // A browser that hangs up early is not the server's problem.
                    let _ = respond(stream, &sender);
                });
            }
        });
        Ok(Self { address, events })
    }

    pub fn url(&self, page: &TestPage) -> String {
        format!("http://{}/{}", self.address, page.name)
    }

    /// Like [`url`](Self::url), for a page whose load can be waited for.
    pub fn reporting_url(&self, page: &TestPage) -> String {
        format!("http://{}/reporting/{}", self.address, page.name)
    }

    /// Drops what earlier page loads reported. Call this before starting a new one.
    pub fn forget_loads(&self) {
        self.events.try_iter().for_each(drop);
    }

    /// Waits until a page opened at its [`reporting_url`](Self::reporting_url) has loaded, and
    /// checks that it worked.
    pub fn wait_for_load(&self, page: &TestPage) -> Result<Load, Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        let mut requested = None;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let (at, event) = self
                .events
                .recv_timeout(left)
                .map_err(|_| format!("it did not load within {TIMEOUT:?}"))?;
            match (event, requested) {
                (Event::Requested(name), None) if name == page.name => requested = Some(at),
                (Event::Loaded { title }, Some(requested))
                    if title == page.title.replace(' ', "-") =>
                {
                    return Ok(Load {
                        requested,
                        loaded: at,
                    });
                }
                (Event::Requested(name), _) => {
                    return Err(format!("it asked for {name} unexpectedly").into());
                }
                (Event::Loaded { title }, _) => {
                    return Err(format!("it did not finish: its title is {title:?}").into());
                }
            }
        }
    }
}

fn respond(mut stream: TcpStream, events: &Sender<(Instant, Event)>) -> io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let request = lines.next().transpose()?.unwrap_or_default();
    for line in lines {
        if line?.is_empty() {
            break;
        }
    }
    let now = Instant::now();
    let path = request.split(' ').nth(1).unwrap_or_default();
    let path = path.strip_prefix('/').unwrap_or_default();
    let reported = path.strip_prefix("reporting/");
    let page = PAGES
        .iter()
        .find(|page| page.name == reported.unwrap_or(path));
    let title = reported.and_then(|path| path.strip_prefix("loaded/"));
    let event = match (page, title) {
        (Some(page), _) if reported.is_some() => Some(Event::Requested(page.name)),
        (None, Some(title)) => Some(Event::Loaded {
            title: title.to_owned(),
        }),
        _ => None,
    };
    let known = page.is_some() || event.is_some();
    if let Some(event) = event {
        // This fails only when the server is no longer wanted.
        let _ = events.send((now, event));
    }
    let status = if known { "200 OK" } else { "404 Not Found" };
    let html = page.map_or("", |page| page.html);
    let script = if page.is_some() && reported.is_some() {
        REPORT
    } else {
        ""
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{html}{script}",
        html.len() + script.len()
    )
}

/// Opens `url` in a new copy of the browser, measures it and closes it.
pub fn measure(browser: &Path, url: &str) -> Result<Measurement, Box<dyn Error>> {
    let mut child = Command::new(browser)
        .args(["--measure", url])
        .stdout(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + TIMEOUT;
    while child.try_wait()?.is_none() {
        if Instant::now() > deadline {
            child.kill()?;
            child.wait()?;
            return Err(format!("{url} did not load within {TIMEOUT:?}").into());
        }
        thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(format!("the browser failed on {url}: {}", output.status).into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// Like [`measure`], and also checks that the page worked.
pub fn measure_page(
    browser: &Path,
    server: &Server,
    page: &TestPage,
) -> Result<Measurement, Box<dyn Error>> {
    let measurement = measure(browser, &server.url(page))?;
    if measurement.title.as_deref() != Some(page.title) {
        return Err(format!(
            "{} did not finish: its title is {:?}, not {:?}",
            page.name, measurement.title, page.title
        )
        .into());
    }
    Ok(measurement)
}

/// The middle value, which one slow run cannot move far.
pub fn median(mut values: Vec<f64>) -> f64 {
    assert!(!values.is_empty(), "no values to take the median of");
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len() % 2 == 1 {
        values[middle]
    } else {
        (values[middle - 1] + values[middle]) / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn medians() {
        assert_eq!(median(vec![3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(vec![4.0, 1.0, 3.0, 2.0]), 2.5);
    }
}
