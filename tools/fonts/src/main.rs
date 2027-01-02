//! How long DirectWrite and our own code (`engine/servo-fonts/platform/windows/design.rs`) take for
//! each step with a font, inside the sandbox that pages run in and outside. With `--compare`:
//! whether both give the same numbers. `.github/workflows/fonts.yml` runs this.
use std::{fs::File, io::Read, os::windows::io::*, sync::Arc, time::Instant};

use dwrote::*;
use sanderling_sandbox::Policy;

mod compare;
#[path = "../../../engine/servo-fonts/platform/windows/design.rs"]
mod design;

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    if arguments[1] == "--inside" {
        // SAFETY: the parent process has opened it for this one.
        let mut file =
            unsafe { File::from_raw_handle(arguments[2].parse::<usize>().unwrap() as RawHandle) };
        let mut data = vec![];
        file.read_to_end(&mut data).unwrap();
        return measure(&arguments[3], data);
    }
    if arguments[1] == "--compare" {
        return compare::all();
    }
    let confined = Policy::default();
    let policies = [
        (
            "no sandbox",
            Policy {
                confined: false,
                less_privileged: false,
                no_window_system: false,
            },
        ),
        (
            "only no windows",
            Policy {
                confined: false,
                less_privileged: false,
                no_window_system: true,
            },
        ),
        (
            "only confined",
            Policy {
                no_window_system: false,
                ..confined
            },
        ),
        ("sandbox", confined),
    ];
    for name in &arguments[1..] {
        let family = FontCollection::system()
            .font_family_by_name(name)
            .unwrap()
            .unwrap();
        let font = family
            .first_matching_font(FontWeight::Regular, FontStretch::Normal, FontStyle::Normal)
            .unwrap();
        let path = font.create_font_face().files().unwrap()[0]
            .font_file_path()
            .unwrap();
        for (what, policy) in policies.iter().chain(&policies) {
            let file = File::open(&path).unwrap();
            use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
            // SAFETY: the handle is open.
            unsafe {
                SetHandleInformation(
                    file.as_raw_handle(),
                    HANDLE_FLAG_INHERIT,
                    HANDLE_FLAG_INHERIT,
                )
            };
            let handle = file.as_raw_handle();
            let child = sanderling_sandbox::spawn(
                &std::env::current_exe().unwrap(),
                &[
                    "--inside",
                    &(handle as usize).to_string(),
                    &format!("{name},{what}").replace(" ", "_"),
                ],
                &[],
                &[handle],
                sanderling_sandbox::error_output(),
                *policy,
                |_| Ok(()),
            )
            .unwrap();
            child.wait().unwrap();
        }
    }
}

fn measure(name: &str, data: Vec<u8>) {
    let mut line = format!("STEP {name:32}");
    let mut last = Instant::now();
    let mut step = |what: &str| {
        line += &format!(" {what} {:.1} ", last.elapsed().as_secs_f64() * 1000.0);
        last = Instant::now();
    };
    let copy = data.clone();
    let file = FontFile::new_from_buffer(Arc::new(data)).unwrap();
    step("file");
    let face = file.create_face(0, 0).unwrap();
    step("face");
    face.metrics();
    step("metrics");
    let glyph = face.glyph_indices(&['X' as u32]).unwrap();
    step("glyph");
    face.glyph_indices(&['\u{6C34}' as u32]).unwrap();
    step("missing glyph");
    face.design_glyph_metrics(&glyph, false).unwrap();
    step("advance");
    face.design_glyph_metrics(&face.glyph_indices(&['a' as u32]).unwrap(), false)
        .unwrap();
    step("another");
    for tag in [b"head", b"GDEF", b"GSUB", b"GPOS", b"OS/2"] {
        _ = face.font_table(u32::from_le_bytes(*tag));
        step(std::str::from_utf8(tag).unwrap());
    }
    _ = face.variations();
    step("variations");

    use harfrust::{Buffer, Direction, Script, ShapeOptions, ShapePlan, ShaperFont, Tag};
    let font = skrifa::font::Font::new(skrifa::font::Blob::Shared(Arc::new(copy)), 0).unwrap();
    step("| our file");
    design::DesignMetrics::of(&font);
    step("metrics");
    let glyph = design::glyph_index(&font, 'X').unwrap();
    step("glyph");
    design::advance(&font, glyph);
    step("advance");
    design::bounds(&font, glyph);
    step("bounds");
    let script = Script::from_iso15924_tag(Tag::new(b"Latn"));
    let plan = ShapePlan::new(&font, Direction::LeftToRight, script, None, &[]);
    step("plan");
    let mut buffer = Buffer::new();
    buffer.set_direction(Direction::LeftToRight);
    buffer.set_script(script);
    buffer.push_str("Some words");
    let shaper = ShaperFont::new(&font).with_scale(16 << 16);
    harfrust::shape(&shaper, &mut buffer, ShapeOptions::new().plan(Some(&plan))).unwrap();
    step("shape");
    eprintln!("{line}");
}
