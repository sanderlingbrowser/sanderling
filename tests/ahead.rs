//! Checks the page that is loaded before the user opens it: that it is only loaded if the user
//! wants that and is signed in, that nobody hears of it before, and that it is then the one that
//! shows. Starts the browser with a window, so it needs a screen.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(40);
/// Longer than the browser waits before it loads the page.
const LONG_ENOUGH: Duration = Duration::from_secs(14);

/// Says when it is seen, and with which number it was made.
const MAIL: &str = "<!DOCTYPE html><title>Mail</title><p>Inbox<script>
const made = Math.random();
const tell = () => fetch(`/state/${document.visibilityState}/${made}`);
document.onvisibilitychange = tell;
onload = tell;
window.open('/window');
if (document.hidden) alert('nobody sees this');
</script>";

type Asked = Arc<Mutex<Vec<String>>>;

fn serve() -> (String, Asked) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let asked = Asked::default();
    let all = asked.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let asked = all.clone();
            // Fails when the browser closes the connection early.
            thread::spawn(move || stream.and_then(|stream| answer(stream, &asked)));
        }
    });
    (address, asked)
}

fn answer(mut stream: TcpStream, asked: &Asked) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    for line in lines {
        if line?.is_empty() {
            break;
        }
    }
    let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
    let cookie = match &*path {
        "/sign-in" => "Set-Cookie: SID=somebody; Path=/; Max-Age=9999\r\n",
        "/sign-out" => "Set-Cookie: SID=; Path=/; Max-Age=0\r\n",
        _ => "",
    };
    let page = if path.starts_with("/mail/") {
        MAIL
    } else {
        "<title>Other</title>"
    };
    asked.lock().unwrap().push(path);
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n{cookie}Content-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

struct Browser {
    folder: PathBuf,
    /// Has the mail, and what that asks for.
    mail: String,
    asked: Asked,
    /// Another site for the browser, with the same cookies: these do not look at ports.
    other: String,
    asked_other: Asked,
    child: Option<Child>,
}

impl Browser {
    /// Starts at a page of the other site.
    fn start(name: &str, settings: &str, first: &str) -> Self {
        let folder = format!("sanderling-ahead-{name}-{}", std::process::id());
        let folder = std::env::temp_dir().join(folder);
        let _ = fs::remove_dir_all(&folder);
        let data = folder.join("sanderling");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("settings.json"), settings).unwrap();
        let ((mail, asked), (other, asked_other)) = (serve(), serve());
        let mut browser = Self {
            folder,
            mail,
            asked,
            other,
            asked_other,
            child: None,
        };
        browser.child = Some(browser.command(&browser.other, first).spawn().unwrap());
        browser.wait_for(&browser.asked_other, first);
        browser
    }

    fn command(&self, site: &str, path: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sanderling"));
        command
            .arg(format!("{site}{path}"))
            .env("XDG_DATA_HOME", &self.folder)
            .env("SANDERLING_TEST_AHEAD", format!("{}/mail/", self.mail))
            .env("SANDERLING_USAGE", "0");
        command
    }

    /// Ends it as the system does, and starts it again.
    fn restart(&mut self, first: &str) {
        if let Some(mut child) = self.child.take() {
            let id = child.id().to_string();
            assert!(Command::new("kill").arg(id).status().unwrap().success());
            child.wait().unwrap();
        }
        self.child = Some(self.command(&self.other, first).spawn().unwrap());
    }

    /// As another program does. The browser that runs opens a tab.
    fn open(&self, site: &str, path: &str) {
        assert!(self.command(site, path).status().unwrap().success());
    }

    fn asked(&self, start: &str) -> Vec<String> {
        paths(&self.asked, start)
    }

    fn wait_for(&self, asked: &Asked, start: &str) -> String {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(path) = paths(asked, start).pop() {
                return path;
            }
            let all = paths(asked, "/");
            assert!(Instant::now() < deadline, "no {start} in {all:?}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until the page is there although nobody has opened it. Returns its number.
    fn wait_until_ready(&self) -> String {
        let state = self.wait_for(&self.asked, "/state/hidden/");
        state["/state/hidden/".len()..].to_owned()
    }
}

fn paths(asked: &Asked, start: &str) -> Vec<String> {
    let asked = asked.lock().unwrap();
    asked
        .iter()
        .filter(|path| path.starts_with(start))
        .cloned()
        .collect()
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.folder);
    }
}

const ON: &str = r#"{ "gmail_ahead": true, "usage_report": false }"#;
const OFF: &str = r#"{ "usage_report": false }"#;
const NONE: [&str; 0] = [];

#[test]
fn shows_the_page_that_is_ready() {
    let browser = Browser::start("ready", ON, "/sign-in");
    let made = browser.wait_until_ready();
    thread::sleep(Duration::from_secs(2));
    assert_eq!(browser.asked("/state/visible/"), NONE);

    browser.open(&browser.mail, "/mail/u/0/");
    // The same page, which was not loaded again.
    let shown = browser.wait_for(&browser.asked, "/state/visible/");
    assert_eq!(shown, format!("/state/visible/{made}"));
    assert_eq!(browser.asked("/window"), NONE);
    // There is no other one after that.
    thread::sleep(LONG_ENOUGH);
    assert_eq!(browser.asked("/mail/"), ["/mail/"]);
}

#[test]
fn loads_nothing_unless_it_is_wanted() {
    let browser = Browser::start("off", OFF, "/sign-in");
    thread::sleep(LONG_ENOUGH);
    assert_eq!(browser.asked("/"), NONE);
    browser.open(&browser.mail, "/mail/");
    browser.wait_for(&browser.asked, "/state/visible/");
}

#[test]
fn is_only_for_who_is_signed_in() {
    let browser = Browser::start("signed-in", ON, "/other");
    thread::sleep(LONG_ENOUGH);
    assert_eq!(browser.asked("/"), NONE);
    browser.open(&browser.other, "/sign-in");
    let made = browser.wait_until_ready();

    // Right after signing out, nobody gets to see it.
    browser.open(&browser.other, "/sign-out");
    browser.wait_for(&browser.asked_other, "/sign-out");
    thread::sleep(Duration::from_millis(500));
    browser.open(&browser.mail, "/mail/");
    let shown = browser.wait_for(&browser.asked, "/state/visible/");
    assert_ne!(shown, format!("/state/visible/{made}"));
    assert_eq!(browser.asked("/mail/").len(), 2);
}

#[test]
fn is_ready_for_a_tab_that_comes_back() {
    let settings = r#"{ "gmail_ahead": true, "reopen_tabs": true, "usage_report": false }"#;
    let mut browser = Browser::start("again", settings, "/sign-in");
    browser.open(&browser.mail, "/mail/");
    browser.wait_for(&browser.asked, "/state/visible/");
    browser.open(&browser.other, "/other");
    browser.wait_for(&browser.asked, "/state/hidden/");
    browser.asked.lock().unwrap().clear();
    // The tab with the mail is there again, but loads only once it is chosen.
    browser.restart("/again");
    browser.wait_until_ready();
}
