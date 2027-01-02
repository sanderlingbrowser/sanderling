use regress::{Regex, fast::{Fast, Room}};
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (source, texts): (&str, &[&str]) = match args[1].as_str() {
        "versions" => (r"^\d{1,3}\.\d{1,3}\.\d{1,3}(-(preview|beta|rc)\.\d{1,3})?$", &[
            "0.1.0-preview.0","0.1.0-preview.1","0.1.0-preview.2","0.1.0-preview.3","0.1.0-preview.4",
            "0.1.0-preview.5","0.1.0-preview.6","0.1.0-preview.7","0.1.0-preview.8","0.1.0-preview.9",
        ]),
        "mixed" => (r"^([A-Za-z]+)(-(\d+))?$", &["red","green-4","blue-","cyan-188","!","amber-5","white","purple9"]),
        "backref" => (r"^([a-z]+)-\1$", &["red-red","blue-blue","x-y","xy-xy","lo-hi","a-a","hi-hi","one-two"]),
        _ => panic!("unknown corpus"),
    };
    let fast = Fast::new(&Regex::new(source).unwrap()).unwrap();
    let mut room = Room::default();
    let lookup = |text: &[u8], room: &mut Room| {
        #[cfg(feature = "bench_span")]
        if args[2] == "span" {
            return fast.find_span(text, 0, false, room, Some(8192), &|| false);
        }
        fast.find(text, 0, false, room, Some(8192), &|| false)
    };
    let mut sum = 0_u64;
    for _ in 0..2000 {
        for text in texts {
            black_box(lookup(black_box(text.as_bytes()), &mut room).unwrap());
        }
    }
    let start = Instant::now();
    for _ in 0..100_000 {
        for text in texts {
            if let Some(range) = lookup(black_box(text.as_bytes()), &mut room).unwrap() {
                sum += (range.end - range.start) as u64 + 1;
            }
        }
    }
    println!("{} {} {}", start.elapsed().as_nanos(), sum, texts.len() * 100_000);
}
