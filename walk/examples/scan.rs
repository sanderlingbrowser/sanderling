//! Straightens a scanned map: scan MAP.tif OUT.png WIDTH

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let bytes = std::fs::read(&args[1]).unwrap();
    let scan =
        sanderling_walk::scan::Scan::read(&bytes).expect("not a map that says where it lies");
    let bounds = scan.bounds().expect("no frame");
    println!("{bounds:?}");
    let width = args[3].parse().unwrap();
    let start = std::time::Instant::now();
    let (pixels, height) = scan.straight(bounds, width);
    println!("{width} x {height} in {:?}", start.elapsed());
    image::save_buffer(
        &args[2],
        &pixels,
        width as u32,
        height as u32,
        image::ColorType::Rgba8,
    )
    .unwrap();
}
