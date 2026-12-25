//! Translates a folder of real programs, given as `NAME.vert.essl` and `NAME.frag.essl` in
//! `SHADER_CORPUS`. Their SPIR-V goes to `SHADER_OUTPUT`, if that is set.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};
use std::{env, fs};

use sanderling_shader::LinkOptions;

#[test]
fn translates_corpus() {
    let Ok(folder) = env::var("SHADER_CORPUS") else {
        return;
    };
    let output = env::var("SHADER_OUTPUT").ok();
    let mut slowest = Duration::ZERO;
    let mut failures = Vec::new();
    let mut names: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .filter_map(|entry| {
            Some(
                entry
                    .unwrap()
                    .file_name()
                    .to_str()?
                    .strip_suffix(".vert.essl")?
                    .to_owned(),
            )
        })
        .collect();
    names.sort();
    for name in &names {
        let read = |stage| {
            fs::read_to_string(Path::new(&folder).join(format!("{name}.{stage}.essl"))).unwrap()
        };
        let (vertex, fragment) = (read("vert"), read("frag"));
        let start = Instant::now();
        let program = common::program(&vertex, &fragment, &LinkOptions::default());
        if let Ok(program) = &program {
            let _ = program.vertex_module(&Default::default());
            let _ = program.fragment_module(&Default::default());
        }
        slowest = slowest.max(start.elapsed());
        match program.and_then(|program| common::check_program(&program)) {
            Ok(modules) => {
                for (index, words) in modules.iter().enumerate() {
                    let Some(output) = &output else { break };
                    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
                    fs::write(format!("{output}/{name}.{index}.spv"), bytes).unwrap();
                }
            }
            Err(error) => failures.push(format!("{name}: {error}")),
        }
    }
    println!("{} programs, the slowest took {slowest:?}", names.len());
    assert!(
        failures.is_empty(),
        "{} failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
