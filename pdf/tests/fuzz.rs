//! Changes PDF files at random for `FUZZ_SECONDS`, opens, reads, draws and fills them as the viewer does,
//! and watches that each question gets its answer in time. A panic while reading a file is an answer
//! too, as the reader catches it; what ends the process or never ends is a fault. Files in the folder
//! `FUZZ_FILES` are changed as well. Needs `--release`.

use std::panic;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};
use std::{env, fs};

use sanderling_pdf::{View, Worker};
use serde_json::{Value, json};

/// A little more than the reader gives a page.
const LONGEST: Duration = Duration::from_secs(40);

const WORDS: &[&str] = &[
    "0",
    "-1",
    "1",
    "65536",
    "2147483647",
    "-2147483648",
    "4294967296",
    "99999999999999999999",
    "1e38",
    "0.0000001",
    "null",
    "true",
    "<<",
    ">>",
    "[",
    "]",
    "(",
    ")",
    "<",
    ">",
    "/",
    "1 0 R",
    "2 0 R",
    "3 0 R",
    "4 0 R",
    "7 0 R",
    "9 0 R",
    "99 0 R",
    "obj",
    "endobj",
    "stream",
    "endstream",
    "/Kids",
    "/Parent",
    "/Count",
    "/Length",
    "/Filter /FlateDecode",
    "/Filter /LZWDecode",
    "/Filter /DCTDecode",
    "/Filter /JPXDecode",
    "/Filter /JBIG2Decode",
    "/Filter /CCITTFaxDecode",
    "/Filter [/ASCII85Decode /RunLengthDecode]",
    "/Resources",
    "/XObject",
    "/Font",
    "/Pattern",
    "/Shading",
    "/Subtype /Form",
    "/Subtype /Image",
    "/ShadingType 7",
    "/FunctionType 4",
    "/SMask",
    "/Encrypt 1 0 R",
    "/Next 8 0 R",
    "/First 8 0 R",
    "q",
    "Q",
    "cm",
    "Do",
    "/X Do",
    "/S sh",
    "W n",
    "BT",
    "ET",
    "Tj",
    "Tf",
    "Tm",
    "re",
    "f",
    "S",
    "d",
    "gs",
    "BI",
    "ID",
    "EI",
    "startxref",
    "1 Tr",
    "3 Tr",
    "[0.2] 0 d",
    "trailer",
    "xref",
    "/AcroForm",
    "/Fields",
    "/Subtype /Widget",
    "/Rect",
    "/FT /Tx",
    "/FT /Ch",
    "/FT /Btn",
    "/Ff 4096",
    "/Ff 16777216",
    "/MaxLen",
    "/DA (/F 1e9 Tf)",
    "/MK << /R 90 /BC [1] >>",
    "/Opt",
    "10 0 R",
    "13 0 R",
];

struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % end.max(1)
    }
}

/// Text, a form in a page, a picture, a shading, a dashed line, a link, contents and fields to fill in.
fn file() -> Vec<u8> {
    let content = "q 0.5 0 0 0.5 10 10 cm /X Do /I Do Q /S sh [3 1] 0 d 5 w 0 0 m 100 200 300 0 50 90 c S \
                   BT /F 24 Tf 72 700 Td (Sandpiper) Tj 0 -30 Td [(al) -200 (ong)] TJ ET 72 72 200 100 re W n";
    let form = "1 0 0 rg 0 0 100 100 re f /X Do";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /Outlines 7 0 R /AcroForm << /DA (/F 0 Tf 0 0 1 rg) /Fields [10 0 R 11 0 R 12 0 R 13 0 R] >> >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [9 0 R 10 0 R 11 0 R 12 0 R 14 0 R 15 0 R] /Resources << \
         /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> /XObject << /X 5 0 R /I 6 0 R >> \
         /Shading << /S << /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 600 0] /Extend [true true] \
         /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >> >> >> >>"
            .to_owned(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << /XObject << /X 5 0 R >> >> /Length {} >>\nstream\n{form}\nendstream",
            form.len()
        ),
        "<< /Type /XObject /Subtype /Image /Width 4 /Height 2 /BitsPerComponent 8 /ColorSpace /DeviceGray /Length 8 >>\nstream\nabcdefgh\nendstream".to_owned(),
        "<< /First 8 0 R /Last 8 0 R /Count 1 >>".to_owned(),
        "<< /Title (The end) /Parent 7 0 R /Dest [3 0 R /Fit] >>".to_owned(),
        "<< /Type /Annot /Subtype /Link /Rect [72 600 200 620] /A << /S /URI /URI (https://example.com) >> >>".to_owned(),
        "<< /Subtype /Widget /FT /Tx /T (name) /V (Sanderling) /Rect [72 500 300 520] /MK << /BC [0] /BG [1 1 0.9] >> >>".to_owned(),
        "<< /Subtype /Widget /FT /Tx /Ff 4096 /T (more) /Rect [72 400 300 490] /DA (/F 12 Tf 0 g) >>".to_owned(),
        "<< /Subtype /Widget /FT /Ch /Ff 131072 /T (bird) /V (a) /Opt [[(a) (Dunlin)] [(b) (Knot)] (Ruff)] /Rect [72 370 300 390] >>".to_owned(),
        "<< /FT /Btn /Ff 32768 /T (legs) /V /Two /Kids [14 0 R 15 0 R] >>".to_owned(),
        "<< /Subtype /Widget /Parent 13 0 R /AS /Off /AP << /N << /One 5 0 R /Off 5 0 R >> >> /Rect [72 340 90 358] >>".to_owned(),
        "<< /Subtype /Widget /Parent 13 0 R /AS /Two /AP << /N << /Two 5 0 R /Off 5 0 R >> >> /Rect [102 340 120 358] >>".to_owned(),
    ];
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

fn change(random: &mut Random, file: &mut Vec<u8>) {
    let place = random.below(file.len());
    match random.below(6) {
        _ if file.is_empty() => {}
        0 => file[place] = random.below(256) as u8,
        1 => file[place] ^= 1 << random.below(8),
        2 => {
            let end = (place + 1 + random.below(40)).min(file.len());
            file.drain(place..end);
        }
        3 => {
            let end = (place + random.below(200)).min(file.len());
            let part = file[place..end].to_vec();
            let to = random.below(file.len());
            file.splice(to..to, part);
        }
        // In place of a word, so that the rest mostly stays valid.
        _ => {
            let is_space = |byte: &u8| byte.is_ascii_whitespace();
            let start = file[..place]
                .iter()
                .rposition(is_space)
                .map_or(0, |at| at + 1);
            let end = file[place..]
                .iter()
                .position(is_space)
                .map_or(file.len(), |at| place + at);
            let word = WORDS[random.below(WORDS.len())];
            file.splice(start..end.max(start), word.bytes());
        }
    }
}

/// Something else for each field of a page.
fn filled(content: &str) -> String {
    let content: Value = serde_json::from_str(content).unwrap();
    let answer = |field: &Value| {
        let value = match field["kind"].as_str() {
            Some("text") => json!(
                "Größe of a bird, and of its wings\nthat are longer than one line of this field"
            ),
            Some("choice") => field["choices"]
                .as_array()
                .and_then(|all| Some(all.last()?[0].clone()))
                .unwrap_or_default(),
            _ => field["on"].clone(),
        };
        (
            field["key"].as_str().unwrap_or_default().to_owned(),
            if value.is_null() { json!("漢") } else { value },
        )
    };
    let fields = content["fields"].as_array().into_iter().flatten();
    Value::Object(fields.map(answer).collect()).to_string()
}

/// Asks as the viewer does. Returns what did not get an answer.
fn try_file(file: &[u8]) -> Result<bool, &'static str> {
    let worker = Worker::start();
    worker.add(file.to_vec().into());
    worker.end();
    let (answer, answers) = channel();
    worker.open(String::new(), move |info| {
        let _ = answer.send(info.is_ok());
    });
    if !answers.recv_timeout(LONGEST).map_err(|_| "open")? {
        return Ok(false);
    }
    let (answer, asked) = channel();
    worker.read(0, 1, move |text| drop(answer.send(text)));
    let content = asked.recv_timeout(LONGEST).map_err(|_| "read")?;
    if let Ok(content) = content {
        let (answer, asked) = channel();
        worker.fill(filled(&content), move |done| {
            let _ = answer.send(done.is_ok());
        });
        asked.recv_timeout(LONGEST * 2).map_err(|_| "fill")?;
    }
    let (answer, answers) = channel();
    let view = View {
        scale: 0.5,
        turns: 0,
        area: None,
    };
    worker.draw(0, view, move |picture| {
        let _ = answer.send(picture.is_ok());
    });
    answers.recv_timeout(LONGEST).map_err(|_| "draw")
}

#[test]
fn a_good_file_is_drawn() {
    assert_eq!(try_file(&file()), Ok(true));
}

/// Found by `changed_files`: billions of dashes, nearly all of them outside of the page.
#[test]
fn endless_dashes_are_not_drawn() {
    let file = String::from_utf8(file()).unwrap();
    for (from, to) in [
        (" 300 0 50 90 c S", " 300 2147483647 50 90 c S"),
        ("[3 1] 0 d", "[3 1] 1000000000000 d"),
        // The outlines of letters.
        ("/F 24 Tf", "[0.2] 0 d 1 Tr /F 9000000 Tf"),
    ] {
        let started = Instant::now();
        assert_eq!(try_file(file.replace(from, to).as_bytes()), Ok(false));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}

/// The same inside of a pattern, and a pattern whose parts reach into billions of its tiles.
#[test]
fn endless_patterns_are_not_drawn() {
    let pattern = |more: &str, content: &str| {
        let file = String::from_utf8(file()).unwrap();
        let pattern = format!(
            "16 0 obj\n<< /PatternType 1 /PaintType 1 /TilingType 1 {more} /Resources << >> /Length {} >>\nstream\n{content}\nendstream\nendobj\ntrailer\n",
            content.len()
        );
        // The places in the table are wrong then, and the reader looks for the objects itself.
        file.replacen("trailer\n", &pattern, 1)
            .replace("/Shading <<", "/Pattern << /P 16 0 R >> /Shading <<")
            .replace("/S sh", "/Pattern cs /P scn 0 0 600 700 re f")
            .replace("/Size 16", "/Size 17")
    };
    let small = "/BBox [0 0 9 9] /XStep 9 /YStep 9";
    assert_eq!(
        try_file(pattern(small, "0 0 5 5 re f").as_bytes()),
        Ok(true)
    );
    for (more, content) in [
        (
            "/BBox [0 -2147483648 9 9] /XStep 9 /YStep 3",
            "0 0 5 5 re f",
        ),
        (small, "[3 1] 0 d 0 0 m 2147483647 9 l S"),
    ] {
        let started = Instant::now();
        assert_eq!(try_file(pattern(more, content).as_bytes()), Ok(false));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}

#[test]
#[ignore = "runs for FUZZ_SECONDS"]
fn changed_files() {
    let seconds = env::var("FUZZ_SECONDS")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(30);
    let mut files = vec![file()];
    if let Ok(folder) = env::var("FUZZ_FILES") {
        for entry in fs::read_dir(folder).unwrap().flatten() {
            files.extend(
                fs::read(entry.path())
                    .ok()
                    .filter(|file| file.len() < 300_000),
            );
        }
    }
    // Panics of the reader are caught, and would fill the output.
    panic::set_hook(Box::new(|_| {}));
    let seed = env::var("FUZZ_SEED")
        .ok()
        .and_then(|text| text.parse().ok());
    let seed = seed.unwrap_or_else(|| u64::from(std::process::id()) * 7919 + 1);
    println!("FUZZ_SEED={seed}, {} files", files.len());
    let mut random = Random(seed);
    let started = Instant::now();
    let (mut count, mut drawn, mut slowest) = (0, 0, Duration::ZERO);
    while started.elapsed() < Duration::from_secs(seconds) {
        let mut file = files[random.below(files.len())].clone();
        for _ in 0..=random.below(12) {
            change(&mut random, &mut file);
        }
        // What ends the process leaves the file behind.
        let path = env::temp_dir().join("fuzz.pdf");
        fs::write(&path, &file).unwrap();
        let before = Instant::now();
        match try_file(&file) {
            Ok(is_drawn) => drawn += usize::from(is_drawn),
            Err(what) => {
                let _ = panic::take_hook();
                panic!("no answer to {what}, see {}", path.display());
            }
        }
        slowest = slowest.max(before.elapsed());
        count += 1;
    }
    println!("{count} files, {drawn} of them drawn, the slowest in {slowest:?}");
    let _ = panic::take_hook();
    assert!(drawn > 0);
}

/// Tries the file `FUZZ_FILE`, such as one that `changed_files` has left behind.
#[test]
#[ignore = "needs FUZZ_FILE"]
fn one_file() {
    let file = fs::read(env::var("FUZZ_FILE").unwrap()).unwrap();
    let started = Instant::now();
    println!("{:?} in {:?}", try_file(&file), started.elapsed());
}
