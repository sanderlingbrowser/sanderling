//! Checks a description from a file, and writes what the page would get.

fn main() {
    let mut names = std::env::args().skip(1);
    let text = std::fs::read_to_string(names.next().expect("a file")).expect("can be read");
    match sanderling_models::build(&text) {
        Ok(built) => {
            println!("fine: {} vertices", built.vertex_count());
            if let Some(output) = names.next() {
                std::fs::write(output, built.to_bytes()).expect("can be written");
            }
        }
        Err(error) => {
            println!("refused: {error}");
            std::process::exit(1);
        }
    }
}
