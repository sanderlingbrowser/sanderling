//! Writes down what is said in files of 32-bit samples, 16000 a second:
//! `hear model.safetensors tokenizer.json sound...`, or `hear packed.bin - sound...`.
use sanderling_focus::hearing::{Hearing, RATE};
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut file = std::fs::read(&args[1]).unwrap();
    if args[2] != "-" {
        file = Hearing::pack(&file, &std::fs::read(&args[2]).unwrap()).expect("is the model");
        std::fs::write(format!("{}.packed", args[1]), &file).unwrap();
    }
    let hearing = Hearing::from_packed(&file).expect("is what was packed");
    for path in &args[3..] {
        let bytes = std::fs::read(path).unwrap();
        let sound: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|four| f32::from_le_bytes(*four)).collect();
        let start = std::time::Instant::now();
        let words = hearing.words(&sound, || true);
        println!("{:.1}\t{:.2}\t{}", sound.len() as f32 / RATE as f32, start.elapsed().as_secs_f32(), words.unwrap_or_default());
    }
}
