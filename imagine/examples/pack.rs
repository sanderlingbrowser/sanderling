//! Makes our small files from the published ones:
//! `pack BITS OUT words tokenizer.json model.safetensors`, `pack BITS OUT picture FILE`,
//! `pack BITS OUT solid FILE`, `pack BITS OUT people FILE ROW`, where ROW has our own numbers.

use std::borrow::Cow;

use sanderling_imagine::weights::{GROUP, half, write};
use serde_json::Value;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let bits: u8 = args[1].parse().unwrap();
    let (out, what) = (&args[2], args[3].as_str());
    let file = if what == "words" {
        let all: Value = serde_json::from_slice(&std::fs::read(&args[4]).unwrap()).unwrap();
        let lines: Vec<String> = (all["model"]["vocab"].as_array().unwrap().iter())
            .map(|v| format!("{}\t{}", v[1].as_f64().unwrap() as f32, v[0].as_str().unwrap()))
            .collect();
        std::fs::write(format!("{out}/words.txt"), lines.join("\n")).unwrap();
        &args[5]
    } else {
        &args[4]
    };
    let bytes = std::fs::read(file).unwrap();
    let head = 8 + u64::from_le_bytes(bytes[..8].try_into().unwrap()) as usize;
    let names: Value = serde_json::from_slice(&bytes[8..head]).unwrap();
    let mut lists = Vec::new();
    for (name, about) in names.as_object().unwrap() {
        // The last one is a part of DINO that nobody asks.
        if name == "__metadata__" || name.contains("pooler") || name.contains("position_ids") {
            continue;
        }
        // We only look, and read nothing.
        if what == "people" && !name.starts_with("vis") {
            continue;
        }
        let end = |i: usize| head + about["data_offsets"][i].as_u64().unwrap() as usize;
        let data = &bytes[end(0)..end(1)];
        let numbers: Vec<f32> = match about["dtype"].as_str().unwrap() {
            "F16" => data.as_chunks().0.iter().map(|b| half(u16::from_le_bytes(*b))).collect(),
            "F32" => data.as_chunks().0.iter().map(|b| f32::from_le_bytes(*b)).collect(),
            other => panic!("{name}: {other}"),
        };
        let large = numbers.len() > 20_000 && numbers.len().is_multiple_of(GROUP);
        let bits = if large { bits } else { 16 };
        let name = name.strip_prefix("model.net.").unwrap_or(name).to_string();
        lists.push((name, bits, Cow::Owned(numbers)));
    }
    if what == "people" {
        let row = std::fs::read_to_string(&args[5]).unwrap();
        let mut row: Vec<f32> = row.split_whitespace().map(|v| v.parse().unwrap()).collect();
        let shift = row.pop().unwrap();
        lists.push(("people.weight".into(), 32, Cow::Owned(row)));
        lists.push(("people.bias".into(), 32, Cow::Owned(vec![shift])));
    }
    let packed = write(&lists);
    println!("{what}: {} lists, {} MB", lists.len(), packed.len() / 1_000_000);
    std::fs::write(format!("{out}/{what}.sand"), packed).unwrap();
}
