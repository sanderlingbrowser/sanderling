//! Hands a canvas, a map and its heights to `sanderling-walk`.

use sanderling_walk::elevation::Elevation;
use sanderling_walk::find::Bounds;
use sanderling_walk::glam::Vec2;
use sanderling_walk::materials::Materials;
use sanderling_walk::scan::Scan;
use sanderling_walk::times::{self, Times};
use sanderling_walk::{Land, Painter, Sheet, Town, Walk, Wish};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub struct Place {
    walk: Walk,
    painter: Painter,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
}

fn wrong(error: impl ToString) -> JsValue {
    JsValue::from_str(&error.to_string())
}

/// `map` is RGBA. `heights` is RGBA too: red and green hold sixteenths of a metre.
#[wasm_bindgen]
pub async fn open(
    canvas: web_sys::HtmlCanvasElement,
    map: Vec<u8>,
    map_width: u32,
    heights: Vec<u8>,
    across: u32,
    metres_across: f32,
    metres_down: f32,
    times: Option<Description>,
) -> Result<Place, JsValue> {
    let down = heights.len() / 4 / across as usize;
    let land = Land::new(
        across as usize,
        down,
        Vec2::new(metres_across, metres_down),
        heights
            .chunks_exact(4)
            .map(|p| (p[0] as f32 * 256. + p[1] as f32) / 16.)
            .collect(),
    )
    .ok_or("the heights do not fit")?;
    let times = times.unwrap_or_default();
    begin(canvas, map, map_width, land, true, times).await
}

/// Any map, with the heights that belong to it. `old` says that it is surely an old one.
#[wasm_bindgen]
pub async fn open_map(
    canvas: web_sys::HtmlCanvasElement,
    map: Vec<u8>,
    map_width: u32,
    heights: Heights,
    old: bool,
    times: Option<Description>,
) -> Result<Place, JsValue> {
    let (grid, across, size) = heights.0.grid();
    drop(heights);
    let down = grid.len() / across;
    let land = Land::new(across, down, size.into(), grid).ok_or("the heights do not fit")?;
    let old = old || Town::is_old(&map);
    let times = times.unwrap_or_default();
    begin(canvas, map, map_width, land, old, times).await
}

async fn begin(
    canvas: web_sys::HtmlCanvasElement,
    map: Vec<u8>,
    map_width: u32,
    land: Land,
    old: bool,
    times: Description,
) -> Result<Place, JsValue> {
    let (width, height) = (canvas.width().max(1), canvas.height().max(1));
    let map_height = (map.len() / 4) as u32 / map_width;
    let times = match &times.0 {
        Some((text, bounds)) => Times::read(text, bounds).0,
        None => Times::default(),
    };
    let town = match old {
        true => Town::read(&map, map_width as usize, map_height as usize, &land, &times),
        false => Town::empty(land.size),
    };
    let mut walk = Walk::new(land, town);
    walk.keep_print = !old;

    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::GL;
    let instance = wgpu::Instance::new(descriptor);
    let surface = instance
        .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
        .map_err(wrong)?;
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            ..Default::default()
        })
        .await
        .map_err(wrong)?;
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                .using_resolution(adapter.limits()),
            ..Default::default()
        })
        .await
        .map_err(wrong)?;
    let mut config = surface
        .get_default_config(&adapter, width, height)
        .ok_or("this canvas cannot be drawn on")?;
    config.format = config.format.remove_srgb_suffix();
    surface.configure(&device, &config);
    let sheet = Sheet {
        pixels: &map,
        width: map_width,
        height: map_height,
    };
    let painter = Painter::new(device, queue, config.format, &walk, sheet);
    Ok(Place {
        walk,
        painter,
        surface,
        config,
    })
}

/// What a town was like, in the words that `sanderling_walk::times` reads.
#[wasm_bindgen]
#[derive(Default)]
pub struct Description(Option<(String, times::Bounds)>);

#[wasm_bindgen]
impl Description {
    /// The text, where the map lies, and how many metres it is across and down.
    #[wasm_bindgen(constructor)]
    pub fn new(
        text: String,
        west: f64,
        south: f64,
        east: f64,
        north: f64,
        across: f32,
        down: f32,
    ) -> Self {
        let bounds = times::Bounds {
            west,
            south,
            east,
            north,
            size: Vec2::new(across, down),
        };
        Self(Some((text, bounds)))
    }
}

/// Heights for a piece of the Earth, from squares of open data.
#[wasm_bindgen]
pub struct Heights(Elevation);

#[wasm_bindgen]
impl Heights {
    #[wasm_bindgen(constructor)]
    pub fn new(west: f64, south: f64, east: f64, north: f64) -> Self {
        Self(Elevation::new(Bounds {
            west,
            south,
            east,
            north,
        }))
    }

    /// Zoom, column and row of each square that is needed.
    pub fn squares(&self) -> Vec<u32> {
        let numbers = |tile: sanderling_walk::find::Tile| [tile.zoom, tile.column, tile.row];
        self.0.tiles().into_iter().flat_map(numbers).collect()
    }

    pub fn add(&mut self, column: u32, row: u32, pixels: &[u8]) {
        self.0.add(column, row, pixels);
    }
}

/// A scanned map, laid straight.
#[wasm_bindgen]
pub struct Straight {
    pixels: Vec<u8>,
    bounds: Bounds,
}

/// Nothing if the file does not say where the map lies, or is of a kind that is not known.
#[wasm_bindgen]
pub fn straighten(file: &[u8], width: u32) -> Option<Straight> {
    let scan = Scan::read(file)?;
    let bounds = scan.bounds()?;
    let (pixels, _) = scan.straight(bounds, width as usize);
    Some(Straight { pixels, bounds })
}

#[wasm_bindgen]
impl Straight {
    /// West, south, east, north.
    pub fn bounds(&self) -> Vec<f64> {
        let Bounds {
            west,
            south,
            east,
            north,
        } = self.bounds;
        vec![west, south, east, north]
    }

    pub fn pixels(self) -> Vec<u8> {
        self.pixels
    }
}

#[wasm_bindgen]
impl Place {
    /// A good place to begin, in parts of the map, and which way to look.
    pub fn start(&self) -> Vec<f32> {
        let (place, heading) = self.walk.start();
        let part = place / self.walk.land.size;
        vec![part.x, part.y, heading]
    }

    /// Pictures of materials, one below the other, as RGBA. False if they do not fit.
    pub fn dress(&mut self, pixels: Vec<u8>, side: u32) -> bool {
        let materials = Materials::new(pixels, side);
        if let Some(materials) = &materials {
            self.painter.dress(materials);
        }
        materials.is_some()
    }

    /// Posters for the walls, four beside each other in two rows, as RGBA. False if they do not fit.
    pub fn post(&mut self, pixels: Vec<u8>, width: u32, height: u32) -> bool {
        self.painter.post(pixels, width, height)
    }

    /// Whether the map is a modern one, whose ground stays as it is printed.
    pub fn is_new(&self) -> bool {
        self.walk.keep_print
    }

    pub fn houses(&self) -> usize {
        self.walk.town.houses.len()
    }

    /// `right` and `ahead` are -1 to 1.
    pub fn step(&mut self, right: f32, ahead: f32, run: bool, seconds: f32) {
        self.walk.step(
            Wish {
                way: Vec2::new(right, ahead),
                run,
            },
            seconds,
        );
    }

    pub fn draw(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if (self.config.width, self.config.height) != (width, height) {
            (self.config.width, self.config.height) = (width, height);
            self.surface.configure(self.painter.device(), &self.config);
        }
        use wgpu::CurrentSurfaceTexture::{Suboptimal, Success};
        if let Success(frame) | Suboptimal(frame) = self.surface.get_current_texture() {
            self.painter.paint(
                &self.walk,
                &frame.texture.create_view(&Default::default()),
                width,
                height,
            );
            self.painter.queue().present(frame);
        }
    }

    fn shape(&self) -> f32 {
        self.config.width as f32 / self.config.height as f32
    }

    /// Takes parts of the whole map, 0 to 1 from the north-west corner.
    pub fn land_at(&mut self, x: f32, y: f32, heading: f32, at_once: bool) {
        self.walk
            .land_at(Vec2::new(x, y) * self.walk.land.size, heading, at_once);
    }

    /// Goes to what is under a point of the window. False if that is not on the map.
    pub fn press(&mut self, x: f32, y: f32, at_once: bool) -> bool {
        let Some(place) = self.walk.under(Vec2::new(x, y), self.shape()) else {
            return false;
        };
        if self.walk.walking() {
            self.walk.go_to(place);
        } else {
            self.walk.land_at(place, self.walk.yaw, at_once);
        }
        true
    }

    /// Nothing while the sign is out of sight, else x, y and metres from the eye.
    pub fn sign(&self, x: f32, y: f32) -> Vec<f32> {
        match self
            .walk
            .sign(Vec2::new(x, y) * self.walk.land.size, self.shape())
        {
            Some((point, far)) => vec![point.x, point.y, far],
            None => Vec::new(),
        }
    }

    pub fn leave(&mut self, at_once: bool) {
        self.walk.leave(at_once);
    }

    pub fn pan(&mut self, x: f32, y: f32) {
        self.walk.pan(Vec2::new(x, y));
    }

    pub fn zoom(&mut self, by: f32) {
        self.walk.zoom(by);
    }

    pub fn turn(&mut self, yaw: f32, pitch: f32) {
        self.walk.turn(yaw, pitch);
    }

    pub fn show_houses(&mut self, show: bool) {
        self.walk.show_houses = show;
    }

    pub fn walking(&self) -> bool {
        self.walk.walking()
    }

    pub fn moving(&self) -> bool {
        self.walk.moving()
    }

    pub fn heading(&self) -> f32 {
        self.walk.yaw
    }

    /// How high the ground under the figure is, in metres.
    pub fn height(&self) -> f32 {
        self.walk.land.height(self.walk.walker.place)
    }
}
