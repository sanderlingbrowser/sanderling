//! Checks that nothing leads a frame of a secure page to one that is not encrypted: no link, no
//! form, no script and no redirect. A whole tab may go there.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use sanderling::bench;

/// A page of this computer counts as secure. `OTHER` is another name for the same server, which does
/// not. Each frame is led there once its first page is ready.
const PAGE: &str = r#"<!DOCTYPE html><title>loading</title>
<a id="link" target="by-link" href="OTHER/link">link</a>
<form id="form" target="by-form" action="OTHER/form"></form>
<form id="post" target="by-post" action="OTHER/post" method="post"></form>
<iframe name="by-link" onload="once(this, () => link.click())" src="/first"></iframe>
<iframe name="by-form" onload="once(this, () => form.submit())" src="/first"></iframe>
<iframe name="by-post" onload="once(this, () => post.submit())" src="/first"></iframe>
<iframe name="by-script" onload="once(this, () => this.contentWindow.location = 'OTHER/script')" src="/first"></iframe>
<iframe name="by-itself" src="/itself"></iframe>
<iframe name="by-refresh" src="/refresh"></iframe>
<iframe name="by-redirect" onload="once(this, () => this.contentWindow.location = '/away')" src="/first"></iframe>
<iframe name="allowed" onload="once(this, () => this.contentWindow.location = '/allowed')" src="/first"></iframe>
<iframe name="by-source" src="OTHER/source"></iframe>
<script>
function once(frame, lead) {
    frame.onload = null;
    lead();
}
</script>
<script src="/report"></script>"#;

#[test]
fn frames_of_secure_pages_stay_secure() {
    let hosts = std::env::temp_dir().join(format!("insecure-hosts-{}", std::process::id()));
    std::fs::write(&hosts, "127.0.0.1 insecure.test\n").unwrap();
    // SAFETY: Nothing else runs yet.
    #[expect(unsafe_code)]
    unsafe {
        std::env::set_var("HOST_FILE", &hosts);
    }
    assert_eq!(title("/").as_deref(), Some("asked for: /allowed"));
    assert_eq!(title("/tab").as_deref(), Some("not encrypted"));
    std::fs::remove_file(&hosts).unwrap();
}

/// The title of a page of a new server.
fn title(path: &str) -> Option<String> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let other = format!("http://insecure.test:{port}");
    let asked = Arc::new(Mutex::new(Vec::new()));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (asked, other) = (asked.clone(), other.clone());
            thread::spawn(move || {
                let mut request = [0; 4096];
                let length = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..length]).into_owned();
                let path = request.split(' ').nth(1).unwrap_or_default();
                let path = path.trim_end_matches('?');
                if path == "/allowed" || request.to_lowercase().contains("host: insecure.test") {
                    asked.lock().unwrap().push(path.to_owned());
                }
                let mut head = "200 OK\r\nContent-Type: text/html".to_owned();
                let body = match path {
                    "/" => PAGE.replace("OTHER", &other),
                    "/itself" => format!("<script>location = '{other}/itself'</script>"),
                    "/refresh" => {
                        format!("<meta http-equiv=refresh content='0; url={other}/refresh'>")
                    },
                    "/away" => {
                        head = format!("302 Found\r\nLocation: {other}/away");
                        String::new()
                    },
                    "/tab" if !request.contains("insecure.test") => format!(
                        "<title>loading</title><script>location = '{other}/tab'</script>\
                         <script src=/report></script>"
                    ),
                    "/tab" => "<title>not encrypted</title>".to_owned(),
                    "/report" => {
                        // Time for all of them.
                        thread::sleep(Duration::from_secs(2));
                        head = "200 OK\r\nContent-Type: text/javascript".to_owned();
                        let mut asked = asked.lock().unwrap().clone();
                        asked.sort();
                        format!("document.title = 'asked for: {}'", asked.join(" "))
                    },
                    _ => "a page".to_owned(),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });

    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    bench::measure(browser, &format!("http://127.0.0.1:{port}{path}"))
        .unwrap()
        .title
}
