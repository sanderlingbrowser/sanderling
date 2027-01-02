//! Scene to graphics card, light to picture.

use crate::bvh::{Bounds, Node, build, shift};
use crate::math::V3;
use crate::scene::{Kind, Scene};
use bytemuck::{Pod, Zeroable, bytes_of, cast_slice};
use std::borrow::Borrow;
use std::time::{Duration, Instant};
use wgpu::util::DeviceExt;

#[derive(Clone, Debug, PartialEq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}

fn wrong<T>(what: impl Into<String>) -> Result<T, Error> {
    Err(Error(what.into()))
}

/// The card with everything that is the same for all scenes. Made once, off the window's thread.
pub struct Studio {
    device: wgpu::Device,
    queue: wgpu::Queue,
    trace: wgpu::ComputePipeline,
    finish: [wgpu::ComputePipeline; 5],
    /// What the system calls the card.
    pub card: String,
    /// Whether the processor does the card's work.
    pub software: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct View {
    eye: [f32; 3],
    lens: f32,
    right: [f32; 3],
    focus: f32,
    up: [f32; 3],
    half_wide: f32,
    ahead: [f32; 3],
    half_high: f32,
    sun: [f32; 3],
    sun_spread: f32,
    sun_color: [f32; 3],
    sun_sky: f32,
    high: [f32; 3],
    clouds: f32,
    low: [f32; 3],
    glow: f32,
    ground: [f32; 3],
    lights: u32,
    cloud: [f32; 3],
    cloud_seed: f32,
    mist: [f32; 3],
    mist_dense: f32,
    mist_fall: f32,
    mist_ahead: f32,
    top: u32,
    bounces: u32,
    size: [u32; 2],
    corner: [u32; 2],
    sample: u32,
    calm: f32,
    mist_base: f32,
    stars: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Placed {
    rows: [[f32; 4]; 3],
    tint: [f32; 3],
    root: u32,
    soft: [f32; 3],
    surface: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Painted {
    color: [f32; 3],
    rough: f32,
    deep: [f32; 3],
    kind: u32,
    metal: f32,
    coat: f32,
    coat_rough: f32,
    through: f32,
    shine: f32,
    bump: f32,
    bump_size: f32,
    soft: f32,
    glow: [f32; 3],
    mottle: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Finish {
    size: [u32; 2],
    step: u32,
    level: u32,
    balance: [f32; 3],
    exposure: f32,
    shadows: [f32; 3],
    contrast: f32,
    highlights: [f32; 3],
    color: f32,
    bloom: f32,
    vignette: f32,
    grain: f32,
    quiet: f32,
    from_size: [u32; 2],
    to_size: [u32; 2],
    from_at: u32,
    to_at: u32,
    pad: [u32; 2],
}

/// Bytes of one pixel's sums.
const PIXEL: u64 = 64;
/// Seconds that a strip should take while a picture is finished.
const STRIP: f32 = 0.008;
/// The very first piece, in squares of eight by eight pixels: small, for cards of any speed.
const FIRST: u32 = 8;
/// So many bytes of a scene are sent at a time.
const PIECE: usize = 8 << 20;
/// And at most so many where it is not known yet what is to be seen. Sky says nothing about grass.
const UNKNOWN: u32 = 32;
/// Bytes for each pixel, in all rooms of a [`Take`] together.
const ROOM: u64 = PIXEL + 16 + 8 + 4 + 4 + 16;
/// Limits against descriptions that would fill the card.
const MOST_TRIANGLES: usize = 24_000_000;
const MOST_THINGS: usize = 8_000_000;
const MOST_PIXELS: u64 = 3840 * 2160;

impl Studio {
    pub fn new() -> Result<Studio, Error> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|e| Error(format!("no graphics card: {e}")))?;
        let offered = adapter.limits();
        let info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("film"),
            required_limits: wgpu::Limits {
                max_storage_buffer_binding_size: offered.max_storage_buffer_binding_size,
                max_buffer_size: offered.max_buffer_size,
                ..wgpu::Limits::default()
            },
            // Otherwise it claims up to 256 MB at a time, in the computer's memory too.
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .map_err(|e| Error(format!("the graphics card refused: {e}")))?;
        let module = |text: &str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: None,
                source: wgpu::ShaderSource::Wgsl(text.into()),
            })
        };
        let pipeline = |module: &wgpu::ShaderModule, layout: &wgpu::PipelineLayout, name: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(name),
                layout: Some(layout),
                module,
                entry_point: Some(name),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let layout = |kinds: &[wgpu::BufferBindingType]| {
            let entries: Vec<_> = kinds
                .iter()
                .enumerate()
                .map(|(i, ty)| wgpu::BindGroupLayoutEntry {
                    binding: i as u32,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: *ty,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                })
                .collect();
            let group = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: None,
                entries: &entries,
            });
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&group)],
                ..Default::default()
            })
        };
        let uniform = wgpu::BufferBindingType::Uniform;
        let read = wgpu::BufferBindingType::Storage { read_only: true };
        let write = wgpu::BufferBindingType::Storage { read_only: false };
        let tracing = layout(&[uniform, read, read, read, read, read, read, write]);
        let trace = pipeline(&module(include_str!("trace.wgsl")), &tracing, "main");
        let finishing = layout(&[uniform, read, write, write, write, write, write]);
        let text = module(include_str!("finish.wgsl"));
        let finish = ["unsure", "quiet", "smaller", "larger", "develop"]
            .map(|name| pipeline(&text, &finishing, name));
        Ok(Studio {
            device,
            queue,
            trace,
            finish,
            card: info.name,
            software: info.device_type == wgpu::DeviceType::Cpu,
        })
    }

    /// Sends a part of the scene, in pieces: each one waits in the computer's memory until the card
    /// has it.
    fn storage<T: Pod>(&self, part: Vec<T>) -> Result<wgpu::Buffer, Error> {
        let bytes: &[u8] = cast_slice(&part);
        // An empty buffer cannot be bound.
        let size = bytes.len().max(128) as u64;
        let buffer = self.room(size, wgpu::BufferUsages::COPY_DST);
        for (i, piece) in bytes.chunks(PIECE).enumerate() {
            self.queue.write_buffer(&buffer, (i * PIECE) as u64, piece);
            self.queue.submit([]);
            self.device
                .poll(wgpu::PollType::wait_indefinitely())
                .map_err(|e| Error(format!("the graphics card stopped: {e}")))?;
        }
        Ok(buffer)
    }

    fn room(&self, size: u64, more: wgpu::BufferUsages) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: size.max(16),
            usage: wgpu::BufferUsages::STORAGE | more,
            mapped_at_creation: false,
        })
    }

    fn group(
        &self,
        pipeline: &wgpu::ComputePipeline,
        buffers: &[&wgpu::Buffer],
    ) -> wgpu::BindGroup {
        let entries: Vec<_> = buffers
            .iter()
            .enumerate()
            .map(|(i, b)| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: b.as_entire_binding(),
            })
            .collect();
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        })
    }
}

fn way(n: V3) -> u32 {
    let n = n.unit();
    let s = n.x.abs() + n.y.abs() + n.z.abs();
    let (mut x, mut y) = (n.x / s, n.y / s);
    if n.z < 0.0 {
        let (a, b) = (x, y);
        x = (1.0 - b.abs()) * if a >= 0.0 { 1.0 } else { -1.0 };
        y = (1.0 - a.abs()) * if b >= 0.0 { 1.0 } else { -1.0 };
    }
    let part = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16 as u16 as u32;
    part(x) | part(y) << 16
}

fn paint(c: V3) -> u32 {
    let part = |v: f32| (v.clamp(0.0, 1.0).sqrt() * 255.0).round() as u32;
    part(c.x) | part(c.y) << 8 | part(c.z) << 16
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Corner {
    at: [f32; 3],
    way: u32,
    color: u32,
}

/// A scene in the form that the shader reads.
struct Packed {
    nodes: Vec<Node>,
    triangles: Vec<[u32; 4]>,
    corners: Vec<Corner>,
    placed: Vec<Placed>,
    surfaces: Vec<Painted>,
    lamps: Vec<[f32; 8]>,
    top: u32,
}

fn pack(scene: &Scene) -> Result<Packed, Error> {
    let triangles: usize = scene.meshes.iter().map(|m| m.triangles.len()).sum();
    if triangles > MOST_TRIANGLES || scene.things.len() > MOST_THINGS {
        return wrong("too much in one scene");
    }
    for m in &scene.meshes {
        let n = m.at.len();
        if m.normal.len() != n || m.color.len() != n {
            return wrong("a mesh needs a normal and a color for each corner");
        }
        if m.triangles.iter().flatten().any(|c| *c as usize >= n) {
            return wrong("a triangle names a corner that isn't there");
        }
        if !m.surface.is_empty() && m.surface.len() != m.triangles.len() {
            return wrong("a mesh needs a surface for each triangle, or none");
        }
        if m.surface
            .iter()
            .any(|s| *s as usize >= scene.surfaces.len())
        {
            return wrong("a mesh names a surface that isn't there");
        }
        if !m.at.iter().all(|p| p.is_finite()) {
            return wrong("a corner is nowhere");
        }
    }
    let mut nodes = Vec::new();
    let mut sorted = Vec::with_capacity(triangles);
    let mut corners: Vec<Corner> = Vec::new();
    let mut roots = Vec::new();
    for m in &scene.meshes {
        let boxes: Vec<Bounds> = m
            .triangles
            .iter()
            .map(|t| {
                let mut b = Bounds::EMPTY;
                t.iter().for_each(|c| b.add(m.at[*c as usize]));
                b
            })
            .collect();
        let mut whole = Bounds::EMPTY;
        boxes.iter().for_each(|b| whole.join(b));
        let (mut tree, order) = build(&boxes, false);
        let (at, first) = (nodes.len() as u32, sorted.len() as u32);
        tree.iter_mut().for_each(|n| shift(n, at, first));
        roots.push((at, whole));
        nodes.append(&mut tree);
        // Corners in the order in which the triangles use them lie near each other on the card.
        let mut names = vec![u32::MAX; m.at.len()];
        for i in order {
            let surface = m.surface.get(i as usize).copied().unwrap_or(0);
            let [a, b, c] = m.triangles[i as usize].map(|c| {
                let name = &mut names[c as usize];
                if *name == u32::MAX {
                    *name = corners.len() as u32;
                    let c = c as usize;
                    corners.push(Corner {
                        at: m.at[c].array(),
                        way: way(m.normal[c]),
                        color: paint(m.color[c]),
                    });
                }
                *name
            });
            sorted.push([a, b, c, surface as u32]);
        }
    }
    let mut placed = Vec::with_capacity(scene.things.len());
    let mut boxes = Vec::with_capacity(scene.things.len());
    for t in &scene.things {
        let Some((root, b)) = roots.get(t.mesh as usize) else {
            return wrong("a thing names a mesh that isn't there");
        };
        if t.surface
            .is_some_and(|s| s as usize >= scene.surfaces.len())
        {
            return wrong("a thing names a surface that isn't there");
        }
        // The way back from the scene into the mesh's own space.
        let (a, b_, c) = (t.y.cross(t.z), t.z.cross(t.x), t.x.cross(t.y));
        let whole = t.x.dot(a);
        if b.low.x > b.high.x || whole == 0.0 || !whole.is_finite() || !t.at.is_finite() {
            continue;
        }
        let (a, b_, c) = (a / whole, b_ / whole, c / whole);
        if !(a.is_finite() && b_.is_finite() && c.is_finite()) {
            continue;
        }
        let row = |r: V3| [r.x, r.y, r.z, -r.dot(t.at)];
        placed.push(Placed {
            rows: [row(a), row(b_), row(c)],
            tint: t.tint.array(),
            root: *root,
            soft: t.soft.array(),
            surface: t.surface.map_or(u32::MAX, u32::from),
        });
        let middle = (b.low + b.high) * 0.5;
        let half = (b.high - b.low) * 0.5;
        let middle = t.at + t.x * middle.x + t.y * middle.y + t.z * middle.z;
        let reach = |i| {
            t.x.axis(i).abs() * half.x + t.y.axis(i).abs() * half.y + t.z.axis(i).abs() * half.z
        };
        let reach = V3 {
            x: reach(0),
            y: reach(1),
            z: reach(2),
        };
        boxes.push(Bounds {
            low: middle - reach,
            high: middle + reach,
        });
    }
    let (mut tree, order) = build(&boxes, true);
    // Things in the order of the tree lie near each other in the card's memory.
    let placed: Vec<Placed> = if placed.is_empty() {
        placed
    } else {
        order.iter().map(|i| placed[*i as usize]).collect()
    };
    let mut stands = vec![0u32; order.len()];
    order
        .iter()
        .enumerate()
        .for_each(|(at, i)| stands[*i as usize] = at as u32);
    let top = nodes.len() as u32;
    for n in &mut tree {
        for name in [&mut n.a, &mut n.b] {
            if *name & 0x8000_0000 != 0 {
                *name = stands[(*name & 0x7fff_ffff) as usize] | 0x8000_0000;
            }
        }
        shift(n, top, 0);
    }
    nodes.append(&mut tree);
    let surfaces = scene
        .surfaces
        .iter()
        .map(|s| Painted {
            color: s.color.array(),
            rough: s.rough,
            deep: s.deep.array(),
            kind: match s.kind {
                Kind::Solid => 0,
                Kind::Wax => 1,
                Kind::Clear => 2,
                Kind::Pane => 3,
            },
            metal: s.metal.clamp(0.0, 1.0),
            coat: s.coat.clamp(0.0, 1.0),
            coat_rough: s.coat_rough.clamp(0.0, 1.0),
            through: s.through.clamp(0.0, 1.0),
            shine: s.shine.max(0.0),
            bump: s.bump,
            bump_size: s.bump_size.max(1e-6),
            soft: s.soft.clamp(0.0, 1.0),
            glow: s.glow.array(),
            mottle: s.mottle.clamp(0.0, 1.0),
        })
        .collect();
    let lamps = scene
        .lamps
        .iter()
        .take(32)
        .map(|l| {
            [
                l.at.x, l.at.y, l.at.z, l.wide, l.color.x, l.color.y, l.color.z, 0.0,
            ]
        })
        .collect();
    Ok(Packed {
        nodes,
        triangles: sorted,
        corners,
        placed,
        surfaces,
        lamps,
        top,
    })
}

/// A picture that is being made, better with every [`Take::work`].
pub struct Take<'a> {
    studio: &'a Studio,
    /// The scene, as the card has it.
    sent: [wgpu::Buffer; 6],
    view: View,
    grade: crate::scene::Grade,
    views: wgpu::Buffer,
    group: wgpu::BindGroup,
    clean: wgpu::Buffer,
    spill: wgpu::Buffer,
    picture: wgpu::Buffer,
    depth: wgpu::Buffer,
    calmed: wgpu::Buffer,
    pixels: wgpu::Buffer,
    /// Seconds that each eight rows took last time, and eight by eight pixels just now.
    costs: Vec<Option<f32>>,
    each: f32,
    /// How far the rows that are drawn in parts have come, in eights, and what they took so far.
    column: u32,
    block_time: f32,
    /// The row that is next.
    row: u32,
    samples: u32,
    card_time: std::cell::Cell<Duration>,
    longest: std::cell::Cell<Duration>,
    card_bytes: u64,
}

/// What a picture has cost so far, measured. All of it is given back when the [`Take`] is dropped.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cost {
    /// How long the card was given work, from sending it to hearing that it is done. That is a
    /// little more than the card's own time, never less.
    pub card_time: Duration,
    /// The longest that one piece of work has kept the card.
    pub longest: Duration,
    /// Memory on the card that the scene and its picture take.
    pub card_bytes: u64,
}

/// A finished picture.
#[derive(Clone, Debug)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Red, green, blue and 255, as screens show them, from the top left.
    pub pixels: Vec<u8>,
    /// Metres along the view, 10,000 where there is only sky.
    pub depth: Vec<f32>,
    /// How often each pixel was looked at.
    pub samples: u32,
}

impl Studio {
    /// Sorts the scene and sends it to the card. Takes up to a second for millions of triangles.
    /// A scene that is given away, and not only lent, is gone from memory before the card gets it.
    pub fn start(
        &self,
        given: impl Borrow<Scene>,
        width: u32,
        height: u32,
    ) -> Result<Take<'_>, Error> {
        let scene = given.borrow();
        let count = width as u64 * height as u64;
        if width < 16 || height < 16 || count > MOST_PIXELS {
            return wrong("no such picture size");
        }
        let packed = pack(scene)?;
        let limits = self.device.limits();
        let most = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        let sizes = [
            size_of_val(&packed.nodes[..]),
            size_of_val(&packed.triangles[..]),
            size_of_val(&packed.corners[..]),
            size_of_val(&packed.placed[..]),
            size_of_val(&packed.surfaces[..]),
            size_of_val(&packed.lamps[..]),
        ]
        .map(|size| size as u64);
        if sizes.iter().any(|size| *size > most) || count * PIXEL > most {
            return wrong("the scene is too large for this graphics card");
        }
        let c = &scene.camera;
        let ahead = (c.look_at - c.eye).unit();
        let right = ahead.cross(V3::UP).unit().turned(ahead, c.roll);
        let up = right.cross(ahead);
        let half_wide = 18.0 / c.lens.clamp(8.0, 800.0);
        let (sky, mist) = (&scene.sky, &scene.mist);
        let view = View {
            eye: c.eye.array(),
            lens: c.lens * 0.0005 / c.stop.max(0.5) * c.blur,
            right: right.array(),
            focus: c.focus.max(0.001),
            up: up.array(),
            half_wide,
            ahead: ahead.array(),
            half_high: half_wide * height as f32 / width as f32,
            sun: sky.sun.unit().array(),
            sun_spread: sky.sun_spread.clamp(0.002, 1.0),
            sun_color: sky.sun_color.array(),
            sun_sky: 1.0,
            high: sky.high.array(),
            clouds: sky.clouds.clamp(0.0, 1.0),
            low: sky.low.array(),
            glow: sky.glow,
            ground: sky.ground.array(),
            lights: packed.lamps.len() as u32,
            cloud: sky.cloud.array(),
            cloud_seed: sky.cloud_seed,
            mist: mist.color.array(),
            mist_dense: mist.dense.max(0.0),
            mist_fall: mist.fall.max(0.0),
            mist_ahead: mist.ahead.clamp(0.0, 0.95),
            top: packed.top,
            bounces: 10,
            size: [width, height],
            corner: [0, 0],
            sample: 0,
            calm: 12.0,
            mist_base: mist.base,
            stars: sky.stars,
        };
        let grade = scene.grade;
        drop(given);
        let sent = [
            self.storage(packed.nodes)?,
            self.storage(packed.triangles)?,
            self.storage(packed.corners)?,
            self.storage(packed.placed)?,
            self.storage(packed.surfaces)?,
            self.storage(packed.lamps)?,
        ];
        Ok(self.take(sent, sizes.iter().sum(), view, grade))
    }

    /// An empty picture of a scene that the card has already.
    fn take(
        &self,
        sent: [wgpu::Buffer; 6],
        scene_bytes: u64,
        view: View,
        grade: crate::scene::Grade,
    ) -> Take<'_> {
        let [width, height] = view.size;
        let count = width as u64 * height as u64;
        let views = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: size_of::<View>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let copy = wgpu::BufferUsages::COPY_SRC;
        let none = wgpu::BufferUsages::empty();
        let pixels = self.room(count * PIXEL, none);
        let [a, b, c, d, e, f] = &sent;
        let group = self.group(&self.trace, &[&views, a, b, c, d, e, f, &pixels]);
        Take {
            studio: self,
            sent,
            view,
            grade,
            views,
            group,
            clean: self.room(count * 16, none),
            spill: self.room(count * 16 / 2, none),
            picture: self.room(count * 4, copy),
            depth: self.room(count * 4, copy),
            calmed: self.room(count * 16, none),
            pixels,
            costs: vec![None; height.div_ceil(8) as usize],
            each: 0.0,
            column: 0,
            block_time: 0.0,
            row: 0,
            samples: 0,
            card_time: Default::default(),
            longest: Default::default(),
            card_bytes: scene_bytes + count * ROOM,
        }
    }
}

impl<'a> Take<'a> {
    /// The same scene again from the start, in another size of the same shape. That takes no time,
    /// so a first picture can be a small one. What this one has learned of the card goes along.
    pub fn resized(self, width: u32, height: u32) -> Result<Take<'a>, Error> {
        let count = width as u64 * height as u64;
        let limits = self.studio.device.limits();
        let most = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        if width < 16 || height < 16 || count > MOST_PIXELS || count * PIXEL > most {
            return wrong("no such picture size");
        }
        let [old_width, old_height] = self.view.size;
        let view = View {
            size: [width, height],
            half_high: self.view.half_wide * height as f32 / width as f32,
            ..self.view
        };
        let scene_bytes = self.card_bytes - old_width as u64 * old_height as u64 * ROOM;
        let mut take = self.studio.take(self.sent, scene_bytes, view, self.grade);
        let wider = width as f32 / old_width as f32;
        for (i, cost) in take.costs.iter_mut().enumerate() {
            let same = i * old_height as usize / height as usize;
            *cost = self.costs[same.min(self.costs.len() - 1)].map(|c| c * wider);
        }
        take.each = self.each;
        take.card_time = self.card_time;
        take.longest = self.longest;
        Ok(take)
    }

    /// How often every pixel has been looked at.
    pub fn samples(&self) -> u32 {
        self.samples
    }

    pub fn cost(&self) -> Cost {
        Cost {
            card_time: self.card_time.get(),
            longest: self.longest.get(),
            card_bytes: self.card_bytes,
        }
    }

    /// Works for about `time`, in portions of about `portion`, between which other programs get
    /// the card. Returns the number of samples so far.
    pub fn work(&mut self, time: Duration, portion: Duration) -> Result<u32, Error> {
        let start = Instant::now();
        while start.elapsed() < time {
            self.portion(portion)?;
        }
        Ok(self.samples)
    }

    /// One portion of work. Where eight rows are too much for the card, or nobody knows yet how
    /// fast it is, a portion is only a part of them.
    pub fn portion(&mut self, aim: Duration) -> Result<(), Error> {
        let [width, height] = self.view.size;
        let aim = aim.as_secs_f32();
        let block = (self.row / 8) as usize;
        let across = width.div_ceil(8);
        let known = self.costs[block];
        let (wide, rows) = if self.column > 0 || known.is_none_or(|cost| cost > aim * 2.0) {
            let mut most = if self.each > 0.0 {
                (aim / self.each) as u32
            } else {
                FIRST
            };
            if known.is_none() {
                most = most.min(UNKNOWN);
            }
            (most.clamp(1, across - self.column), 8)
        } else {
            (across, self.next_rows(aim).min(height - self.row))
        };
        self.view.corner = [self.column * 8, self.row];
        self.view.sample = self.samples;
        let s = self.studio;
        s.queue.write_buffer(&self.views, 0, bytes_of(&self.view));
        let mut work = s.device.create_command_encoder(&Default::default());
        {
            let mut pass = work.begin_compute_pass(&Default::default());
            pass.set_pipeline(&s.trace);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(wide, rows.div_ceil(8), 1);
        }
        let took = self.wait(work)?.as_secs_f32().max(1e-5);
        self.each = took / (wide * rows.div_ceil(8)) as f32;
        self.block_time += took;
        self.column += wide;
        if self.column < across {
            return Ok(());
        }
        let blocks = rows.div_ceil(8) as usize;
        let one = self.block_time / blocks as f32;
        for cost in self.costs.iter_mut().skip(block).take(blocks) {
            // Slow to forget what was dear.
            *cost = Some(cost.map_or(one, |old| one.max(old * 0.8)));
        }
        (self.column, self.block_time) = (0, 0.0);
        self.row += rows;
        if self.row >= height {
            self.row = 0;
            self.samples += 1;
        }
        Ok(())
    }

    /// How many rows are likely to take as long as `aim`. Sky is quick and grass is slow, so each
    /// part of the picture is judged by itself.
    fn next_rows(&self, aim: f32) -> u32 {
        let (mut sum, mut blocks) = (0.0, 0);
        for cost in &self.costs[(self.row / 8) as usize..] {
            // What nobody knows yet is drawn in parts.
            let Some(cost) = cost else { break };
            sum += cost;
            if sum > aim {
                break;
            }
            blocks += 1;
        }
        blocks.max(1) * 8
    }

    /// Sends work and waits for it. Returns how long that took.
    fn wait(&self, work: wgpu::CommandEncoder) -> Result<Duration, Error> {
        let s = self.studio;
        let start = Instant::now();
        let Some(sent) = s.queue.submit([work.finish()]) else {
            return wrong("the graphics card took no work");
        };
        s.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(sent),
                timeout: None,
            })
            .map_err(|e| Error(format!("the graphics card stopped: {e}")))?;
        let took = start.elapsed();
        self.card_time.set(self.card_time.get() + took);
        self.longest.set(self.longest.get().max(took));
        Ok(took)
    }

    /// The picture as it is now. `quiet` from 0 to 1 takes noise away.
    pub fn picture(&self, quiet: f32) -> Result<Picture, Error> {
        let [width, height] = self.view.size;
        if self.samples == 0 {
            return wrong("nothing is drawn yet");
        }
        let g = &self.grade;
        let base = Finish {
            size: [width, height],
            step: 0,
            level: 0,
            balance: g.balance.array(),
            exposure: g.exposure,
            shadows: g.shadows.array(),
            contrast: g.contrast.clamp(0.3, 3.0),
            highlights: g.highlights.array(),
            color: g.color,
            bloom: g.bloom.clamp(0.0, 1.0),
            vignette: g.vignette,
            grain: g.grain,
            quiet,
            from_size: [width, height],
            to_size: [width, height],
            from_at: 0,
            to_at: 0,
            pad: [0, 0],
        };
        let mut sizes: Vec<([u32; 2], u32)> = Vec::new();
        let (mut size, mut at) = ([width, height], 0);
        for _ in 0..8 {
            let next = [size[0] / 2, size[1] / 2];
            if next[0] < 4 || next[1] < 4 {
                break;
            }
            sizes.push((next, at));
            at += next[0] * next[1];
            size = next;
        }
        self.strips(0, base)?;
        self.strips(1, base)?;
        let mut steps = Vec::new();
        for (i, (to_size, to_at)) in sizes.iter().enumerate() {
            let (from_size, from_at) = if i == 0 { (base.size, 0) } else { sizes[i - 1] };
            steps.push((
                2,
                Finish {
                    level: i as u32,
                    from_size,
                    from_at,
                    to_size: *to_size,
                    to_at: *to_at,
                    ..base
                },
            ));
        }
        for i in (1..sizes.len()).rev() {
            let ((from_size, from_at), (to_size, to_at)) = (sizes[i], sizes[i - 1]);
            steps.push((
                3,
                Finish {
                    from_size,
                    from_at,
                    to_size,
                    to_at,
                    ..base
                },
            ));
        }
        for (which, finish) in steps {
            self.finish(which, finish, finish.to_size)?;
        }
        let last = Finish {
            to_size: sizes[0].0,
            ..base
        };
        self.strips(4, last)?;
        Ok(Picture {
            width,
            height,
            pixels: self.read(&self.picture)?,
            depth: cast_slice(&self.read(&self.depth)?).to_vec(),
            samples: self.samples,
        })
    }

    /// A step of finishing over the whole picture, in strips, so that other programs get the card
    /// in between.
    fn strips(&self, which: usize, base: Finish) -> Result<(), Error> {
        let [width, height] = base.size;
        let (mut step, mut rows) = (0, 8);
        while step < height {
            let took = self.finish(which, Finish { step, ..base }, [width, rows])?;
            step += rows;
            let better = rows as f32 * (STRIP / took.as_secs_f32().max(1e-5)).clamp(0.25, 3.0);
            rows = (better as u32 / 8 * 8).clamp(8, 256);
        }
        Ok(())
    }

    /// One step of finishing over `size` pixels.
    fn finish(&self, which: usize, finish: Finish, size: [u32; 2]) -> Result<Duration, Error> {
        let s = self.studio;
        let uniform = s
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytes_of(&finish),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let pipeline = &s.finish[which];
        let group = s.group(
            pipeline,
            &[
                &uniform,
                &self.pixels,
                &self.clean,
                &self.spill,
                &self.picture,
                &self.depth,
                &self.calmed,
            ],
        );
        let mut work = s.device.create_command_encoder(&Default::default());
        {
            let mut pass = work.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        }
        self.wait(work)
    }

    fn read(&self, from: &wgpu::Buffer) -> Result<Vec<u8>, Error> {
        let s = self.studio;
        let to = s.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: from.size(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut work = s.device.create_command_encoder(&Default::default());
        work.copy_buffer_to_buffer(from, 0, &to, 0, from.size());
        s.queue.submit([work.finish()]);
        let (tell, told) = std::sync::mpsc::channel();
        to.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tell.send(r);
        });
        s.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| Error(format!("the graphics card stopped: {e}")))?;
        match told.recv() {
            Ok(Ok(())) => Ok(to
                .slice(..)
                .get_mapped_range()
                .map_err(|e| Error(e.to_string()))?
                .to_vec()),
            _ => wrong("the picture could not be read"),
        }
    }
}
