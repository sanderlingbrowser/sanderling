//! Draws pictures without a window: picture FOLDER OUT.png WIDTH HEIGHT LON LAT HEADING WALK SECONDS PITCH BACK
//!
//! With `FILM=60` it films the whole way from the flat map, at 60 pictures a second, and writes them
//! as plain RGBA to the standard output. `ALONE=1` leaves the figure out. `MATERIALS` names a folder with the pictures of materials.

use sanderling_walk::glam::Vec2;
use sanderling_walk::materials::{COUNT, Materials, NAMES};
use sanderling_walk::times::{Bounds, Times};
use sanderling_walk::{Land, Painter, Sheet, Town, Walk, Wish};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let number = |n: usize| args[n].parse::<f32>().unwrap();
    let folder = &args[1];
    let place = std::fs::read_to_string(format!("{folder}/place.json")).unwrap();
    let from = |name: &str| -> f64 {
        let rest = place.split(&format!("\"{name}\": ")).nth(1).unwrap();
        rest.split([',', '}']).next().unwrap().parse().unwrap()
    };
    let map = image::open(format!("{folder}/map.jpg")).unwrap().to_rgba8();
    let heights = image::open(format!("{folder}/height.png"))
        .unwrap()
        .to_rgb8();
    let size = Vec2::new(from("metres_across") as f32, from("metres_down") as f32);
    let land = Land::new(
        heights.width() as usize,
        heights.height() as usize,
        size,
        heights
            .pixels()
            .map(|p| (p[0] as f32 * 256. + p[1] as f32) / 16.)
            .collect(),
    )
    .unwrap();
    let bounds = Bounds {
        west: from("west"),
        south: from("south"),
        east: from("east"),
        north: from("north"),
        size,
    };
    let text = std::fs::read_to_string(format!("{folder}/town.txt")).unwrap_or_default();
    let (times, wrong) = Times::read(&text, &bounds);
    for error in wrong {
        eprintln!("town.txt: {error}");
    }
    let start = std::time::Instant::now();
    let town = Town::read(
        &map,
        map.width() as usize,
        map.height() as usize,
        &land,
        &times,
    );
    eprintln!("{} houses in {:?}", town.houses.len(), start.elapsed());
    let mut walk = Walk::new(land, town);
    let degrees = |n: usize| args[n].parse::<f64>().unwrap();
    let mut at = bounds.place(degrees(5), degrees(6));
    let mut heading = number(7).to_radians();
    // 0 0: where the walk in the browser begins.
    if number(5) == 0. && number(6) == 0. {
        (at, heading) = walk.start();
    }
    walk.show_walker = std::env::var_os("ALONE").is_none();
    let film: Option<f32> = std::env::var("FILM").ok().map(|rate| rate.parse().unwrap());
    if film.is_none() {
        walk.land_at(at, heading, false);
    }
    // Walk: 0 stands still, 1 walks, 2 runs, for the last seconds.
    while film.is_none() && walk.time < number(9) {
        let on_foot = number(8) > 0. && walk.time > 5.5;
        let way = if on_foot { Vec2::Y } else { Vec2::ZERO };
        if walk.time > 5. {
            walk.pitch = number(10);
            walk.back = number(11);
        }
        walk.step(
            Wish {
                way,
                run: number(8) > 1.,
            },
            0.02,
        );
    }

    let (width, height) = (number(3) as u32, number(4) as u32);
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::PRIMARY;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
    let start = std::time::Instant::now();
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let sheet = Sheet {
        pixels: &map,
        width: map.width(),
        height: map.height(),
    };
    let mut painter = Painter::new(device, queue, format, &walk, sheet);
    painter.patient = true;
    if let Ok(folder) = std::env::var("MATERIALS") {
        let mut pixels = Vec::new();
        for (name, _) in NAMES {
            let one = image::open(format!("{folder}/{name}.jpg"))
                .unwrap()
                .to_rgba8();
            pixels.extend_from_slice(&one);
        }
        let side = ((pixels.len() / 4 / COUNT) as f64).sqrt() as u32;
        painter.dress(&Materials::new(pixels, side).unwrap());
    }
    if let Ok(posters) = image::open(format!("{folder}/posters.jpg")) {
        let posters = posters.to_rgba8();
        let (wide, high) = posters.dimensions();
        assert!(painter.post(posters.into_raw(), wide, high));
    }
    eprintln!("ready in {:?}", start.elapsed());
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let texture = painter.device().create_texture(&wgpu::TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let row = (width * 4).next_multiple_of(256);
    let buffer = painter.device().create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (row * height) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut frame = |walk: &Walk| {
        painter.paint(
            walk,
            &texture.create_view(&Default::default()),
            width,
            height,
        );
        let mut encoder = painter.device().create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            size,
        );
        painter.queue().submit([encoder.finish()]);
        buffer.map_async(wgpu::MapMode::Read, .., |done| done.unwrap());
        painter
            .device()
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        let bytes = buffer.get_mapped_range(..).unwrap();
        let mut out = Vec::new();
        for line in bytes.chunks(row as usize) {
            out.extend_from_slice(&line[..width as usize * 4]);
        }
        drop(bytes);
        buffer.unmap();
        out
    };
    let Some(rate) = film else {
        let out = frame(&walk);
        let picture = image::RgbaImage::from_raw(width, height, out).unwrap();
        return picture.save(&args[2]).unwrap();
    };
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    // The film's cut wants the landing at this second.
    let landed: f32 = std::env::var("LANDED").map_or(6.1, |at| at.parse().unwrap());
    let quick = 5.5 / (landed - 0.6);
    let mut down = false;
    for n in 0..(number(9) * rate) as u32 {
        let time = n as f32 / rate;
        if time >= 0.6 && !down {
            walk.land_at(at, heading, false);
            down = true;
        }
        let way = match number(8) > 0. && time > landed {
            true => Vec2::Y,
            false => Vec2::ZERO,
        };
        let quick = if down && time < landed { quick } else { 1. };
        for _ in 0..8 {
            walk.step(Wish { way, run: false }, quick / rate / 8.);
        }
        out.write_all(&frame(&walk)).unwrap();
    }
}
