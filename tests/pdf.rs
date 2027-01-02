//! Opens PDF files in the real browser, as an agent does: in a tab, in a page, one with a password,
//! one with a form, and one that is broken.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Three pages with a line of text each, the first with a link to the web, one to the last page and
/// one that no browser may follow.
fn file() -> Vec<u8> {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R /Outlines 12 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".to_owned(),
    ];
    for page in 0..3 {
        let links = if page == 0 {
            "/Annots [9 0 R 10 0 R 11 0 R]"
        } else {
            ""
        };
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R {links} \
             /Resources << /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>",
            6 + page
        ));
    }
    for page in 1..=3 {
        let text = format!(
            "0.2 0.4 1 rg 72 72 200 100 re f 0 g BT /F 24 Tf 72 700 Td (Sandpiper {page} runs) Tj 0 -30 Td (along the shore) Tj ET"
        );
        objects.push(format!(
            "<< /Length {} >>\nstream\n{text}\nendstream",
            text.len()
        ));
    }
    let link =
        |action: &str| format!("<< /Type /Annot /Subtype /Link /Rect [72 600 200 620] {action} >>");
    objects.push(link("/A << /S /URI /URI (https://example.com/bird) >>"));
    objects.push(link("/Dest [5 0 R /XYZ 0 700 0]"));
    objects.push(link("/A << /S /URI /URI (javascript:alert\\(1\\)) >>"));
    objects.push("<< /First 13 0 R /Last 13 0 R /Count 1 >>".to_owned());
    objects.push("<< /Title (The end) /Parent 12 0 R /Dest [5 0 R /Fit] >>".to_owned());

    written(&objects)
}

/// A page with a text field, a choice, a box to tick and a field that only a script may fill in.
fn form() -> Vec<u8> {
    written(&[
        "<< /Type /Catalog /Pages 2 0 R /OpenAction << /S /JavaScript /JS (this.getField\\(\"name\"\\).value = \"script\") >> \
         /AcroForm << /Fields [4 0 R 5 0 R 6 0 R] >> >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R 6 0 R] >>".to_owned(),
        "<< /Subtype /Widget /FT /Tx /T (name) /TU (Your name) /V (<b>Dunlin</b>) /Rect [72 600 300 620] >>".to_owned(),
        "<< /Subtype /Widget /FT /Ch /Ff 131072 /T (bird) /V (a) /Opt [[(a) (Dunlin)] [(b) (Knot)]] /Rect [72 570 300 590] >>".to_owned(),
        "<< /Subtype /Widget /FT /Btn /T (agreed) /AP << /N << /Yes 7 0 R >> >> /Rect [72 540 90 558] >>".to_owned(),
        "<< /Type /XObject /Subtype /Form /BBox [0 0 9 9] /Length 11 >>\nstream\n0 0 9 9 re f\nendstream".to_owned(),
    ])
}

fn written(objects: &[String]) -> Vec<u8> {
    let mut file = b"%PDF-1.7\n".to_vec();
    let mut places = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        places.push(file.len());
        file.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let start = file.len();
    file.extend(format!("xref\n0 {}\n0000000000 65535 f \n", places.len() + 1).bytes());
    for place in &places {
        file.extend(format!("{place:010} 00000 n \n").bytes());
    }
    let count = places.len() + 1;
    file.extend(
        format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n").bytes(),
    );
    file
}

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                let mut rest = String::new();
                while reader.read_line(&mut rest).is_ok_and(|length| length > 2) {
                    rest.clear();
                }
                let pdf = "application/pdf";
                let (kind, more, body) = match path.as_str() {
                    "/birds.pdf" => (pdf, "", file()),
                    // A site's rules for its own pages say nothing about our viewer.
                    "/strict.pdf" => (
                        pdf,
                        "Content-Security-Policy: default-src 'none'\r\nContent-Disposition: inline; filename=\"named.pdf\"\r\n",
                        file(),
                    ),
                    "/form.pdf" => (pdf, "", form()),
                    "/broken.pdf" => (pdf, "", b"%PDF-1.4 and nothing else".to_vec()),
                    "/page.html" => (
                        "text/html",
                        "",
                        b"<!DOCTYPE html><title>Page</title><iframe src=birds.pdf></iframe>\
                          <embed src=birds.pdf type=application/pdf width=400 height=300>\
                          <object data=birds.pdf type=application/pdf>No PDF</object>"
                            .to_vec(),
                    ),
                    _ => ("text/plain", "", Vec::new()),
                };
                let stream = reader.get_mut();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{more}Connection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });
    address
}

struct Agent {
    browser: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    last: u64,
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.browser.kill();
        let _ = self.browser.wait();
    }
}

impl Agent {
    fn start() -> Self {
        let mut browser = Command::new(env!("CARGO_BIN_EXE_sanderling"))
            .arg("--mcp")
            .env("SANDERLING_USAGE", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = browser.stdin.take().unwrap();
        let output = BufReader::new(browser.stdout.take().unwrap());
        let mut agent = Self {
            browser,
            input,
            output,
            last: 0,
        };
        agent.ask(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }),
        );
        agent
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.last += 1;
        let question =
            json!({ "jsonrpc": "2.0", "id": self.last, "method": method, "params": params });
        writeln!(self.input, "{question}").unwrap();
        self.input.flush().unwrap();
        loop {
            let mut line = String::new();
            assert!(
                self.output.read_line(&mut line).unwrap() > 0,
                "the browser has ended"
            );
            let answer: Value = serde_json::from_str(&line).unwrap();
            if answer["id"] == self.last {
                return answer;
            }
        }
    }

    fn call(&mut self, tool: &str, arguments: Value) -> String {
        let answer = self.ask(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        let parts = answer["result"]["content"].as_array().unwrap().iter();
        parts.filter_map(|part| part["text"].as_str()).collect()
    }

    fn run(&mut self, script: &str) -> String {
        self.call("evaluate", json!({ "script": script }))
    }

    /// Runs the script until its value has `wanted` in it.
    fn wait(&mut self, script: &str, wanted: &str) {
        let started = Instant::now();
        loop {
            let answer = self.run(script);
            if answer.contains(wanted) {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "{script}\nhas {answer}\nnot {wanted}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

const TEXT: &str =
    "[...document.querySelectorAll('.over span')].map((span) => span.textContent).join('|')";

#[test]
fn files_open_in_the_browser() {
    let site = serve();
    let mut agent = Agent::start();
    for path in ["birds.pdf", "strict.pdf"] {
        agent.call("open", json!({ "url": format!("{site}/{path}") }));
        agent.wait(TEXT, "Sandpiper 1 runs|along the shore|Sandpiper 2 runs");
        agent.wait(
            "document.querySelectorAll('.page').length + ' pages'",
            "3 pages",
        );
        agent.wait(
            "document.querySelectorAll('canvas.whole').length > 0 ? 'drawn' : ''",
            "drawn",
        );
        // Where the links go: never into a script.
        let links = agent.run("[...document.querySelectorAll('.over a')].map((link) => link.getAttribute('href')).join('|')");
        assert!(
            links.contains("https://example.com/bird|#page=3"),
            "{links}"
        );
        assert!(!links.contains("javascript"), "{links}");
        // The site that the file is from cannot reach into the page, nor the page into the site.
        agent.wait("self.origin", "null");
    }
    agent.wait("document.title", "named.pdf");

    agent.run("document.querySelector('.over a[href=\"#page=3\"]').click()");
    agent.wait("document.getElementById('page').value + ' now'", "3 now");
    agent.wait("document.getElementById('outline').textContent", "The end");

    fill_in_a_form(&mut agent, &site);

    agent.call("open", json!({ "url": format!("{site}/broken.pdf") }));
    agent.wait("document.body.textContent", "This file cannot be shown");

    // The pages in the page are of another origin, so this only sees that they are there.
    agent.call("open", json!({ "url": format!("{site}/page.html") }));
    agent.wait(
        "frames.length + ' frames, ' + document.querySelector('embed').offsetWidth + ' wide'",
        "400 wide",
    );
    // Nor can the page reach into one of them.
    let reach = agent.run(
        "[document.querySelector('iframe').contentDocument, document.querySelector('object').contentDocument, document.querySelector('embed').shadowRoot, (() => { try { return frames[0].document.title; } catch (error) { return error.name; } })()].join()",
    );
    assert!(reach.contains(",,,SecurityError"), "{reach}");
    agent.wait("navigator.pdfViewerEnabled + ' ' + navigator.plugins.length + ' ' + navigator.mimeTypes['application/pdf'].enabledPlugin.name", "true 5 PDF Viewer");
}

fn fill_in_a_form(agent: &mut Agent, site: &str) {
    agent.call("open", json!({ "url": format!("{site}/form.pdf") }));
    // What is in the file is text, never HTML, and its scripts do nothing.
    agent.wait(
        "[...document.querySelectorAll('.form > *')].map((field) => `${field.ariaLabel}=${field.value}`).join('|')",
        "Your name=<b>Dunlin</b>|bird=a|agreed=on",
    );
    agent.run(
        "(() => {
          const [name, bird, agreed] = document.querySelectorAll('.form > *');
          name.value = 'Ruff';
          name.dispatchEvent(new Event('input'));
          bird.value = 'b';
          bird.dispatchEvent(new Event('change'));
          agreed.click();
          // Nothing is written to this computer.
          HTMLAnchorElement.prototype.click = () => {};
          URL.createObjectURL = (file) => void file.text().then((text) => (window.saved = text));
          window[Symbol.for('sanderling.pdf')].save();
        })()",
    );
    // Texts are written as numbers: Ruff, b.
    agent.wait(
        "['/V <52756666>', '/V <62>', '/AS /Yes', '/V /Yes'].filter((part) => window.saved?.includes(part)).length + ' found'",
        "4 found",
    );
    // The paper has the picture of the filled file, and no fields.
    agent.wait(
        "(() => { const paper = window[Symbol.for('sanderling.pdf')].paper(); return typeof paper === 'string' ? `${paper.includes('data:image/jpeg')} ${paper.includes('<input')}` : ''; })()",
        "true false",
    );
}
