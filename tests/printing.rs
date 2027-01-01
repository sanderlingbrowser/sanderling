//! Saves a long page as a PDF with the real browser, and looks for its text and its pictures in the
//! file. `--pdf` never looks for printers, and nothing here may do so either: a test must not print.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::thread;
use std::time::{Duration, Instant};

use flate2::read::ZlibDecoder;

/// GitHub's Macs with Intel processors need more than twice as long as the others, which take 50 s.
const LONGEST: Duration =
    Duration::from_secs(if cfg!(all(target_os = "macos", target_arch = "x86_64")) { 300 } else { 90 });
const SECTIONS: usize = 24;
const COLOR: [u8; 3] = [0, 128, 255];

/// Has text from the server and from a script, a box with a colour, and a script that prints. The
/// styles come late from another file, as those of most sites do.
fn page() -> String {
    let mut page = format!(
        r#"<!DOCTYPE html><title>A long page</title>
<link rel="stylesheet" href="page.css">
<nav>Navigation</nav><h1>Sanderling</h1>
<svg width="200" height="100"><rect width="200" height="100" fill="rgb({}, {}, {})"/></svg>
<p id="script"></p><script>script.textContent = "Scripted"; print();</script>"#,
        COLOR[0], COLOR[1], COLOR[2]
    );
    for section in 0..SECTIONS {
        page.push_str(&format!("<h2>Part{section}</h2>"));
        for _ in 0..5 {
            let words = "small birds run along the shore and back again ".repeat(12);
            page.push_str(&format!("<p>{words}</p>"));
        }
    }
    page + "<p>Finished</p>"
}

const STYLES: &str = "body { font: 16px sans-serif }
svg { display: block }
@media print { nav { display: none } }";

/// Returns the address of the page, and how often it was asked for.
fn serve(page: String) -> (String, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let asked = count.clone();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/long.html", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (page, asked) = (page.clone(), asked.clone());
            thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let (kind, body) = if line.starts_with("GET /page.css ") {
                    thread::sleep(Duration::from_millis(300));
                    ("text/css", STYLES)
                } else {
                    asked.fetch_add(usize::from(line.contains("/long.html ")), Relaxed);
                    ("text/html", page.as_str())
                };
                while reader.read_line(&mut line).is_ok_and(|length| length > 2) {
                    line.clear();
                }
                let _ = write!(
                    reader.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nConnection: close\r\n\
                     Cache-Control: no-store\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    (address, count)
}

fn save(address: &str, path: &Path, has_processes: bool) -> Vec<u8> {
    let mut browser = Command::new(env!("CARGO_BIN_EXE_sanderling"))
        .arg("--pdf")
        .arg(path)
        .arg(address)
        .env(
            "SANDERLING_PROCESSES",
            if has_processes { "1" } else { "0" },
        )
        .spawn()
        .unwrap();
    let started = Instant::now();
    let status = loop {
        if let Some(status) = browser.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > LONGEST {
            let _ = browser.kill();
            let _ = browser.wait();
            panic!("saving {address} took too long");
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{status}");
    std::fs::read(path).unwrap()
}

/// The dictionary and the content of each stream in the file.
fn streams(file: &[u8]) -> Vec<(String, Vec<u8>)> {
    const START: &[u8] = b">>\nstream\n";
    let mut streams = Vec::new();
    let mut rest = file;
    while let Some(start) = rest.windows(START.len()).position(|part| part == START) {
        let from = rest[..start].windows(5).rposition(|part| part == b"obj\n<");
        let about = String::from_utf8_lossy(&rest[from.unwrap()..start]).into_owned();
        let length: usize = about.rsplit("/Length ").next().unwrap().parse().unwrap();
        rest = &rest[start + START.len()..];
        streams.push((about, rest[..length].to_vec()));
        rest = &rest[length..];
    }
    streams
}

fn unpack(bytes: &[u8]) -> Vec<u8> {
    let mut unpacked = Vec::new();
    ZlibDecoder::new(bytes).read_to_end(&mut unpacked).unwrap();
    unpacked
}

fn number(about: &str, name: &str) -> usize {
    let rest = about.split(&format!("/{name} ")).nth(1).unwrap();
    let end = rest.find(|letter: char| !letter.is_ascii_digit());
    rest[..end.unwrap_or(rest.len())].parse().unwrap()
}

/// The colours of a sheet's picture, as red, green and blue.
fn pixels(about: &str, bytes: &[u8]) -> Vec<[u8; 3]> {
    if about.contains("/DCTDecode") {
        let picture = image::load_from_memory(bytes).unwrap().into_rgb8();
        return picture.pixels().map(|pixel| pixel.0).collect();
    }
    let channels = if about.contains("/DeviceGray") { 1 } else { 3 };
    let row = number(about, "Width") * channels;
    let mut above = vec![0_u8; row];
    let mut pixels = Vec::new();
    for line in unpack(bytes).chunks_exact(row + 1) {
        for (value, difference) in above.iter_mut().zip(&line[1..]) {
            *value = value.wrapping_add(*difference);
        }
        pixels.extend(above.chunks_exact(channels).map(|pixel| match pixel {
            [red, green, blue] => [*red, *green, *blue],
            _ => [pixel[0]; 3],
        }));
    }
    pixels
}

fn check(file: &[u8], what: &str) {
    let streams = streams(file);
    let text: String = streams
        .iter()
        .filter(|(about, _)| !about.contains("/Image") && !about.contains("/Filter/DCT"))
        .map(|(_, bytes)| String::from_utf8_lossy(&unpack(bytes)).into_owned())
        .collect();
    let has = |word: &str| {
        let word = format!("{word} ");
        let letters: String = word
            .encode_utf16()
            .map(|unit| format!("{unit:04X}"))
            .collect();
        text.contains(&format!("<{letters}>"))
    };
    for word in [
        "Sanderling",
        "Scripted",
        "Part0",
        "Part12",
        "Part23",
        "Finished",
    ] {
        assert!(has(word), "{what}: {word} is missing");
    }
    // The styles for paper hide it.
    assert!(!has("Navigation"), "{what}: not laid out for paper");

    let pictures: Vec<_> = (streams.iter())
        .filter(|(about, _)| about.contains("/Image"))
        .collect();
    assert!(pictures.len() > 5, "{what}: {} sheets", pictures.len());
    for (index, (about, bytes)) in pictures.iter().enumerate() {
        let pixels = pixels(about, bytes);
        let dark = pixels
            .iter()
            .filter(|pixel| pixel.iter().all(|part| *part < 100));
        let dark = dark.count();
        // The last sheet may have only one line.
        let least = if index + 1 < pictures.len() {
            50_000
        } else {
            200
        };
        assert!(dark > least, "{what}: sheet {index} has {dark} dark pixels");
        if index == 0 {
            let near = |pixel: &&[u8; 3]| {
                pixel
                    .iter()
                    .zip(COLOR)
                    .all(|(part, wanted)| part.abs_diff(wanted) < 12)
            };
            let count = pixels.iter().filter(near).count();
            // 200 by 100 pixels of CSS, with 300 dots per inch.
            assert!(
                (180_000..210_000).contains(&count),
                "{what}: {count} pixels of the box"
            );
        }
    }
}

#[test]
fn saving_a_long_page() {
    let folder = std::env::temp_dir().join(format!("sanderling-printing-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let source: PathBuf = folder.join("long.html");
    std::fs::write(&source, page()).unwrap();
    let file = url::Url::from_file_path(&source).unwrap();
    std::fs::write(folder.join("page.css"), STYLES).unwrap();
    let (site, asked) = serve(page());
    for has_processes in [true, false] {
        for address in [site.as_str(), file.as_str()] {
            let what = format!("{address}, processes {has_processes}");
            let started = Instant::now();
            check(
                &save(address, &folder.join("page.pdf"), has_processes),
                &what,
            );
            // A second time could show something else, or do something, such as send an order again.
            assert_eq!(
                asked.swap(0, Relaxed),
                usize::from(address == site),
                "{what}"
            );
            println!("{what}: {:.1} s", started.elapsed().as_secs_f32());
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}
