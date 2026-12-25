//! Writes sheets as a PDF. Each is a picture, with its words over it where they cannot be seen, so
//! that they can be found and copied, and with its links.

use std::io::{self, Write};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, RgbaImage};

use super::{MARGIN, Place, RESOLUTION, Sheet};

/// PDF counts in these.
const PER_INCH: f64 = 72.0;
/// Pictures that are larger than this without loss, as those with photos are, may lose a little.
const LARGEST_EXACT: usize = 1 << 20;
const JPEG_QUALITY: u8 = 90;

// The first objects. Those of the sheets follow.
const CATALOG: usize = 1;
const PAGES: usize = 2;
const FONT: usize = 3;
const LETTERS: usize = 4;
const TO_UNICODE: usize = 5;
const INFO: usize = 6;
const FIRST_FREE: usize = 7;

pub struct Pdf<W: Write> {
    file: W,
    written: usize,
    /// Where each object starts, from the first one on.
    objects: Vec<usize>,
    sheets: Vec<usize>,
    /// Of a sheet, in PDF's units.
    size: (f64, f64),
}

impl<W: Write> Pdf<W> {
    /// `size` is that of the sheets in inches.
    pub fn new(file: W, size: (f64, f64), title: &str) -> io::Result<Self> {
        let mut pdf = Self {
            file,
            written: 0,
            objects: vec![0; FIRST_FREE - 1],
            sheets: Vec::new(),
            size: (size.0 * PER_INCH, size.1 * PER_INCH),
        };
        // The odd letters say that the file is not only text.
        pdf.write(b"%PDF-1.5\n%\xe2\xe3\xcf\xd3\n")?;
        // It has no shapes, because nobody sees it.
        pdf.object(
            FONT,
            &format!(
                "<</Type/Font/Subtype/Type0/BaseFont/Hidden/Encoding/Identity-H\
                 /DescendantFonts[{LETTERS} 0 R]/ToUnicode {TO_UNICODE} 0 R>>"
            ),
        )?;
        pdf.object(
            LETTERS,
            "<</Type/Font/Subtype/CIDFontType2/BaseFont/Hidden/DW 1000/CIDToGIDMap/Identity\
             /CIDSystemInfo<</Registry(Adobe)/Ordering(Identity)/Supplement 0>>\
             /FontDescriptor<</Type/FontDescriptor/FontName/Hidden/Flags 4/ItalicAngle 0\
             /FontBBox[0 0 1000 1000]/Ascent 800/Descent -200/CapHeight 700/StemV 80>>>>",
        )?;
        let map = letters_map();
        pdf.stream(TO_UNICODE, "", &compress(map.as_bytes())?)?;
        let title = hexadecimal(&format!("\u{feff}{title}"));
        pdf.object(INFO, &format!("<</Title<{title}>/Producer(Sanderling)>>"))?;
        Ok(pdf)
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.written += bytes.len();
        self.file.write_all(bytes)
    }

    fn object(&mut self, number: usize, content: &str) -> io::Result<()> {
        self.objects[number - 1] = self.written;
        self.write(format!("{number} 0 obj\n{content}\nendobj\n").as_bytes())
    }

    /// `about` is what else its dictionary says. The bytes are compressed already.
    fn stream(&mut self, number: usize, about: &str, bytes: &[u8]) -> io::Result<()> {
        self.objects[number - 1] = self.written;
        let filter = if about.contains("/Filter") {
            ""
        } else {
            "/Filter/FlateDecode"
        };
        let length = bytes.len();
        self.write(
            format!("{number} 0 obj\n<<{about}{filter}/Length {length}>>\nstream\n").as_bytes(),
        )?;
        self.write(bytes)?;
        self.write(b"\nendstream\nendobj\n")
    }

    fn new_object(&mut self) -> usize {
        self.objects.push(0);
        self.objects.len()
    }

    pub fn add(&mut self, sheet: &Sheet) -> io::Result<()> {
        let [page, picture, content] = [(); 3].map(|()| self.new_object());
        let rows = used_rows(&sheet.picture);
        let (about, bytes) = encode(&sheet.picture, rows)?;
        self.stream(picture, &about, &bytes)?;

        let margin = MARGIN * PER_INCH;
        let to_units = PER_INCH / RESOLUTION;
        let width = f64::from(sheet.picture.width()) * to_units;
        let height = f64::from(rows) * to_units;
        // PDF counts from the bottom.
        let bottom = self.size.1 - margin - height;
        let mut commands =
            format!("q {width:.3} 0 0 {height:.3} {margin:.3} {bottom:.3} cm /P Do Q\nBT 3 Tr\n");
        for (place, word) in &sheet.words {
            self.add_word(&mut commands, *place, word);
        }
        commands.push_str("ET\n");
        self.stream(content, "", &compress(commands.as_bytes())?)?;

        let links: String = sheet
            .links
            .iter()
            .map(|(place, address)| {
                let [left, bottom, right, top] = self.corners(*place);
                let address = in_brackets(address);
                format!(
                    "<</Type/Annot/Subtype/Link/Border[0 0 0]\
                     /Rect[{left:.2} {bottom:.2} {right:.2} {top:.2}]\
                     /A<</S/URI/URI({address})>>>>"
                )
            })
            .collect();
        let (width, height) = self.size;
        self.object(
            page,
            &format!(
                "<</Type/Page/Parent {PAGES} 0 R/MediaBox[0 0 {width:.3} {height:.3}]\
                 /Resources<</XObject<</P {picture} 0 R>>/Font<</F {FONT} 0 R>>>>\
                 /Contents {content} 0 R/Annots[{links}]>>"
            ),
        )?;
        self.sheets.push(page);
        Ok(())
    }

    /// Left, bottom, right and top on the sheet.
    fn corners(&self, [x, y, width, height]: Place) -> [f64; 4] {
        let left = (MARGIN + x) * PER_INCH;
        let top = self.size.1 - (MARGIN + y) * PER_INCH;
        [left, top - height * PER_INCH, left + width * PER_INCH, top]
    }

    fn add_word(&self, commands: &mut String, place: Place, word: &str) {
        let [left, bottom, right, top] = self.corners(place);
        let size = (top - bottom) * 0.85;
        let letters = word.encode_utf16().count();
        if size < 0.1 || letters == 0 {
            return;
        }
        // Every letter is as wide as it is high, until this makes the word as wide as it is.
        let stretch = (right - left) / (size * letters as f64) * 100.0;
        let baseline = bottom + (top - bottom) * 0.22;
        // The space keeps words apart when they are copied.
        let text = hexadecimal(&format!("{word} "));
        commands.push_str(&format!(
            "/F {size:.2} Tf {stretch:.2} Tz 1 0 0 1 {left:.2} {baseline:.2} Tm <{text}> Tj\n"
        ));
    }

    pub fn finish(mut self) -> io::Result<W> {
        let count = self.sheets.len();
        let kids: String = (self.sheets.iter())
            .map(|sheet| format!("{sheet} 0 R "))
            .collect();
        self.object(
            PAGES,
            &format!("<</Type/Pages/Count {count}/Kids[{kids}]>>"),
        )?;
        self.object(CATALOG, &format!("<</Type/Catalog/Pages {PAGES} 0 R>>"))?;
        let start = self.written;
        let count = self.objects.len() + 1;
        let mut end = format!("xref\n0 {count}\n0000000000 65535 f \n");
        for place in &self.objects {
            end.push_str(&format!("{place:010} 00000 n \n"));
        }
        end.push_str(&format!(
            "trailer\n<</Size {count}/Root {CATALOG} 0 R/Info {INFO} 0 R>>\nstartxref\n{start}\n%%EOF\n"
        ));
        self.write(end.as_bytes())?;
        self.file.flush()?;
        Ok(self.file)
    }
}

/// Says that each code in the text is the letter with that number in Unicode.
fn letters_map() -> String {
    let mut map = String::from(
        "/CIDInit/ProcSet findresource begin 12 dict begin begincmap\n\
         /CIDSystemInfo<</Registry(Adobe)/Ordering(UCS)/Supplement 0>>def\n\
         /CMapName/Adobe-Identity-UCS def/CMapType 2 def\n\
         1 begincodespacerange<0000><FFFF>endcodespacerange\n",
    );
    // A range may not go over a change of the first byte, and there may be 100 in a row.
    let ranges: Vec<_> = (0..=255u8)
        .map(|high| format!("<{high:02X}00><{high:02X}FF><{high:02X}00>\n"))
        .collect();
    for ranges in ranges.chunks(100) {
        map.push_str(&format!("{} beginbfrange\n", ranges.len()));
        map.extend(ranges.iter().map(String::as_str));
        map.push_str("endbfrange\n");
    }
    map.push_str("endcmap CMapName currentdict/CMap defineresource pop end end");
    map
}

fn hexadecimal(text: &str) -> String {
    text.encode_utf16()
        .map(|unit| format!("{unit:04X}"))
        .collect()
}

/// For an address, which is ASCII.
fn in_brackets(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for letter in text.chars().filter(|letter| letter.is_ascii_graphic()) {
        if matches!(letter, '(' | ')' | '\\') {
            safe.push('\\');
        }
        safe.push(letter);
    }
    safe
}

fn compress(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes)?;
    encoder.finish()
}

/// How many rows there are before nothing but white follows. At least one.
fn used_rows(picture: &RgbaImage) -> u32 {
    let row = picture.width() as usize * 4;
    let used = picture
        .as_raw()
        .chunks_exact(row.max(1))
        .rposition(|row| row.iter().any(|byte| *byte != 255));
    used.map_or(1, |last| last as u32 + 1)
}

/// The dictionary and the bytes of a picture's first rows.
fn encode(picture: &RgbaImage, rows: u32) -> io::Result<(String, Vec<u8>)> {
    let (width, height) = (picture.width() as usize, rows as usize);
    let pixels = &picture.as_raw()[..width * height * 4];
    let is_gray = pixels
        .chunks_exact(4)
        .all(|pixel| pixel[0] == pixel[1] && pixel[1] == pixel[2]);
    let channels = if is_gray { 1 } else { 3 };
    let samples: Vec<u8> = pixels
        .chunks_exact(4)
        .flat_map(|pixel| &pixel[..channels])
        .copied()
        .collect();
    let space = if is_gray { "DeviceGray" } else { "DeviceRGB" };
    let about = format!(
        "/Type/XObject/Subtype/Image/Width {width}/Height {height}/ColorSpace/{space}\
         /BitsPerComponent 8"
    );
    let row = width * channels;
    // Each row as what is different from the one above, as in PNG, which is mostly nothing.
    let mut differences = Vec::with_capacity((row + 1) * height);
    for (index, line) in samples.chunks_exact(row).enumerate() {
        differences.push(2);
        match index {
            0 => differences.extend_from_slice(line),
            _ => {
                let above = &samples[(index - 1) * row..index * row];
                differences.extend(
                    line.iter()
                        .zip(above)
                        .map(|(one, up)| one.wrapping_sub(*up)),
                );
            }
        }
    }
    let exact = compress(&differences)?;
    if exact.len() > LARGEST_EXACT {
        let kind = if is_gray {
            ExtendedColorType::L8
        } else {
            ExtendedColorType::Rgb8
        };
        let mut lossy = Vec::new();
        JpegEncoder::new_with_quality(&mut lossy, JPEG_QUALITY)
            .encode(&samples, width as u32, rows, kind)
            .map_err(io::Error::other)?;
        // Text gets dirty edges, which is only worth it for much smaller files.
        if lossy.len() * 2 < exact.len() {
            return Ok((format!("{about}/Filter/DCTDecode"), lossy));
        }
    }
    let about = format!(
        "{about}/Filter/FlateDecode/DecodeParms<</Predictor 15/Colors {channels}/Columns {width}>>"
    );
    Ok((about, exact))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn sheet(color: Rgba<u8>) -> Sheet {
        let mut picture = RgbaImage::from_pixel(300, 400, Rgba([255; 4]));
        picture.put_pixel(20, 99, color);
        Sheet {
            picture,
            words: vec![([0.1, 0.1, 0.5, 0.2], "Größe🦀".into())],
            links: vec![([0.1, 0.1, 0.5, 0.2], "https://example.com/a(b)".into())],
        }
    }

    #[test]
    fn places_of_objects() {
        let mut pdf = Pdf::new(Vec::new(), (8.5, 11.0), "Títle").unwrap();
        pdf.add(&sheet(Rgba([0, 0, 0, 255]))).unwrap();
        pdf.add(&sheet(Rgba([200, 0, 0, 255]))).unwrap();
        let file = pdf.finish().unwrap();
        let find = |text: &str| {
            let text = text.as_bytes();
            file.windows(text.len())
                .rposition(|part| part == text)
                .unwrap_or_else(|| panic!("{text:?}"))
        };
        let table = find("xref\n0 ");
        assert!(file[find("startxref\n") + 10..].starts_with(find_table(&file).as_bytes()));
        let lines: Vec<_> = file[table..]
            .split(|byte| *byte == b'\n')
            .skip(3)
            .take(12)
            .collect();
        for (index, line) in lines.iter().enumerate() {
            let place: usize = std::str::from_utf8(&line[..10]).unwrap().parse().unwrap();
            let expected = format!("{} 0 obj\n", index + 1);
            assert!(file[place..].starts_with(expected.as_bytes()), "{index}");
        }
        find("/Count 2");
        find("(https://example.com/a\\(b\\))");
        find("/Width 300/Height 100/ColorSpace/DeviceRGB");
        find("/Width 300/Height 100/ColorSpace/DeviceGray");
    }

    fn find_table(file: &[u8]) -> String {
        let table = file.windows(6).rposition(|part| part == b"\nxref\n");
        (table.unwrap() + 1).to_string()
    }

    #[test]
    fn photos_get_smaller() {
        let mut state = 1u32;
        let noise = RgbaImage::from_fn(1000, 1000, |x, y| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let part = |shift: u32| ((x + y) / 8 + (state >> shift) % 8) as u8;
            Rgba([part(8), part(16), part(24), 255])
        });
        let (about, bytes) = encode(&noise, 1000).unwrap();
        assert!(about.contains("DCTDecode"));
        assert!(bytes.len() < LARGEST_EXACT);
    }
}
