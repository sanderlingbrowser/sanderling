//! Prints the first numbers of texts, for comparing them with those of the makers' own program. Writes
//! the small file next to the weights, as it is published in our releases.
use sanderling_focus::model::Model;
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let file = std::fs::read(&args[1]).unwrap();
    let list = std::fs::read_to_string(&args[2]).unwrap();
    let model = Model::from_published(&file, &list).expect("is the model");
    let packed = model.pack(&list);
    println!("{} bytes packed", packed.len());
    std::fs::write(format!("{}.packed", args[1]), &packed).unwrap();
    let model = Model::from_packed(&packed).expect("is the same");
    for text in &args[3..] {
        let start = std::time::Instant::now();
        let meaning = model.meaning(text);
        println!("{:?} {:?}", start.elapsed(), &meaning[..6]);
    }
}
