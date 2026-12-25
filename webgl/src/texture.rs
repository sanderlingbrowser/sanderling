//! Textures and renderbuffers.
//!
//! GL defines the levels of a texture one by one, wgpu all at once. So every level knows which
//! wgpu texture holds it. They are brought together when the texture is sampled.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use glow::*;
use rustc_hash::FxHashMap;
use wgpu::{TextureAspect, TextureSampleType as SampleType, TextureViewDimension as Dimension};

use crate::copies::{Clear, ClearColor, read_buffer, temporary};
use crate::format::{Format, Kind, Store, is_unsized, sized};
use crate::gpu::{Gpu, Recorder, Use};
use crate::pixels::{Conversion, Layout, depth_and_stencil, pixel_size};

/// More levels than any texture can have.
const MAX_LEVELS: u32 = 32;

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// How the page's bytes are arranged (glPixelStorei).
#[derive(Clone, Copy, Debug)]
pub struct Unpack {
    pub alignment: u32,
    pub row_length: u32,
    pub image_height: u32,
    pub skip_pixels: u32,
    pub skip_rows: u32,
    pub skip_images: u32,
}

impl Default for Unpack {
    fn default() -> Self {
        Self {
            alignment: 4,
            row_length: 0,
            image_height: 0,
            skip_pixels: 0,
            skip_rows: 0,
            skip_images: 0,
        }
    }
}

/// Where pixels come from.
#[derive(Clone, Copy)]
pub enum Data<'a> {
    /// Zeros.
    None,
    Bytes(&'a [u8]),
    /// The PIXEL_UNPACK_BUFFER. It needs COPY_SRC.
    Buffer {
        buffer: &'a wgpu::Buffer,
        in_use: &'a Use,
        offset: u64,
    },
}

impl<'a> From<Option<&'a [u8]>> for Data<'a> {
    fn from(data: Option<&'a [u8]>) -> Self {
        data.map_or(Data::None, Data::Bytes)
    }
}

impl Data<'_> {
    /// Bytes that are there.
    fn len(&self) -> u64 {
        match self {
            Data::None => u64::MAX,
            Data::Bytes(bytes) => bytes.len() as u64,
            Data::Buffer { buffer, offset, .. } => buffer.size().saturating_sub(*offset),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Pixels<'a> {
    pub format: u32,
    pub ty: u32,
    pub unpack: Unpack,
    pub data: Data<'a>,
}

/// Something to draw to or copy from: one level and layer of a texture, or a renderbuffer.
#[derive(Clone, Debug)]
pub struct Attachment {
    /// All aspects, one level, no swizzle.
    pub view: wgpu::TextureView,
    /// For slices of 3D textures. Belongs into `RenderPassColorAttachment`.
    pub depth_slice: Option<u32>,
    pub format: Format,
    pub size: [u32; 2],
    pub samples: u32,
    /// Different for each view.
    pub id: u64,
    pub texture: wgpu::Texture,
    pub mip: u32,
    pub layer: u32,
    pub in_use: Rc<Use>,
}

impl Attachment {
    /// `depth_slice` is for 3D textures, `layer` is the same number there.
    pub(crate) fn new(
        texture: wgpu::Texture,
        format: Format,
        size: [u32; 2],
        mip: u32,
        layer: u32,
        depth_slice: Option<u32>,
        in_use: Rc<Use>,
    ) -> Self {
        let volume = depth_slice.is_some();
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(if volume { Dimension::D3 } else { Dimension::D2 }),
            base_mip_level: mip,
            mip_level_count: Some(1),
            base_array_layer: if volume { 0 } else { layer },
            array_layer_count: Some(1),
            ..Default::default()
        });
        Self {
            view,
            depth_slice,
            format,
            size,
            samples: texture.sample_count(),
            id: next_id(),
            texture,
            mip,
            layer,
            in_use,
        }
    }

    fn rect(&self) -> [i32; 4] {
        [0, 0, self.size[0] as i32, self.size[1] as i32]
    }

    /// Formats without alpha must have alpha one in memory: blending can read it.
    fn fill_alpha(&self, recorder: &mut Recorder) {
        if self.format.store != Store::Rgb || !self.format.renderable {
            return;
        }
        let clear = Clear {
            color: ClearColor::Float([1.0; 4]),
            masks: [wgpu::ColorWrites::ALPHA; 8],
            depth: None,
            stencil: None,
        };
        let copier = recorder.copier.clone();
        copier.clear_rect(recorder, &[Some(self)], None, self.rect(), &clear);
    }
}

/// What glTexParameter and glSamplerParameter set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplerState {
    pub min_filter: u32,
    pub mag_filter: u32,
    /// For s, t and r.
    pub wrap: [u32; 3],
    pub min_lod: f32,
    pub max_lod: f32,
    /// TEXTURE_COMPARE_MODE is COMPARE_REF_TO_TEXTURE.
    pub compare: bool,
    pub compare_func: u32,
    pub anisotropy: f32,
}

impl Default for SamplerState {
    fn default() -> Self {
        Self {
            min_filter: NEAREST_MIPMAP_LINEAR,
            mag_filter: LINEAR,
            wrap: [REPEAT; 3],
            min_lod: -1000.0,
            max_lod: 1000.0,
            compare: false,
            compare_func: LEQUAL,
            anisotropy: 1.0,
        }
    }
}

impl SamplerState {
    pub fn set_i32(&mut self, name: u32, value: i32) -> Result<(), u32> {
        let symbol = value as u32;
        let check = |ok: bool| ok.then_some(symbol).ok_or(INVALID_ENUM);
        match name {
            TEXTURE_MIN_FILTER => {
                self.min_filter = check(matches!(
                    symbol,
                    NEAREST
                        | LINEAR
                        | NEAREST_MIPMAP_NEAREST
                        | LINEAR_MIPMAP_NEAREST
                        | NEAREST_MIPMAP_LINEAR
                        | LINEAR_MIPMAP_LINEAR
                ))?;
            }
            TEXTURE_MAG_FILTER => {
                self.mag_filter = check(matches!(symbol, NEAREST | LINEAR))?;
            }
            TEXTURE_WRAP_S | TEXTURE_WRAP_T | TEXTURE_WRAP_R => {
                let at = match name {
                    TEXTURE_WRAP_S => 0,
                    TEXTURE_WRAP_T => 1,
                    _ => 2,
                };
                self.wrap[at] = check(matches!(symbol, REPEAT | CLAMP_TO_EDGE | MIRRORED_REPEAT))?;
            }
            TEXTURE_COMPARE_MODE => {
                let mode = check(matches!(symbol, NONE | COMPARE_REF_TO_TEXTURE))?;
                self.compare = mode == COMPARE_REF_TO_TEXTURE;
            }
            TEXTURE_COMPARE_FUNC => {
                self.compare_func = check((NEVER..=ALWAYS).contains(&symbol))?;
            }
            _ => return self.set_f32(name, value as f32),
        }
        Ok(())
    }

    pub fn set_f32(&mut self, name: u32, value: f32) -> Result<(), u32> {
        match name {
            TEXTURE_MIN_LOD => self.min_lod = value,
            TEXTURE_MAX_LOD => self.max_lod = value,
            TEXTURE_MAX_ANISOTROPY_EXT if value >= 1.0 => self.anisotropy = value,
            TEXTURE_MAX_ANISOTROPY_EXT => return Err(INVALID_VALUE),
            TEXTURE_MIN_FILTER | TEXTURE_MAG_FILTER | TEXTURE_WRAP_S | TEXTURE_WRAP_T
            | TEXTURE_WRAP_R | TEXTURE_COMPARE_MODE | TEXTURE_COMPARE_FUNC => {
                return self.set_i32(name, value as i32);
            }
            _ => return Err(INVALID_ENUM),
        }
        Ok(())
    }

    pub fn get_f32(&self, name: u32) -> Option<f32> {
        Some(match name {
            TEXTURE_MIN_LOD => self.min_lod,
            TEXTURE_MAX_LOD => self.max_lod,
            TEXTURE_MAX_ANISOTROPY_EXT => self.anisotropy,
            TEXTURE_MIN_FILTER => self.min_filter as f32,
            TEXTURE_MAG_FILTER => self.mag_filter as f32,
            TEXTURE_WRAP_S => self.wrap[0] as f32,
            TEXTURE_WRAP_T => self.wrap[1] as f32,
            TEXTURE_WRAP_R => self.wrap[2] as f32,
            TEXTURE_COMPARE_MODE if self.compare => COMPARE_REF_TO_TEXTURE as f32,
            TEXTURE_COMPARE_MODE => NONE as f32,
            TEXTURE_COMPARE_FUNC => self.compare_func as f32,
            _ => return None,
        })
    }

    /// Symbols are small enough to be exact as floats.
    pub fn get_i32(&self, name: u32) -> Option<i32> {
        self.get_f32(name).map(|value| value as i32)
    }

    fn uses_levels(&self) -> bool {
        !matches!(self.min_filter, NEAREST | LINEAR)
    }

    fn is_linear(&self) -> bool {
        self.mag_filter == LINEAR || !matches!(self.min_filter, NEAREST | NEAREST_MIPMAP_NEAREST)
    }
}

#[derive(Clone, Debug)]
pub struct Sampled {
    pub view: wgpu::TextureView,
    /// Different for each view.
    pub id: u64,
    /// Depth textures say Depth. A sampler2D that reads one has to be bound as
    /// Float { filterable: false }.
    pub sample_type: SampleType,
    pub dimension: Dimension,
    pub texture: wgpu::Texture,
    /// The first level and how many, to find out whether one of them is being drawn to.
    pub levels: (u32, u32),
}

/// A wgpu texture with the levels from 0 on.
#[derive(Clone)]
struct Storage {
    texture: wgpu::Texture,
    /// The size for GL. The texture can be a bit larger if it consists of blocks.
    size: [u32; 3],
    levels: u32,
}

/// A level that GL has defined, and where it is.
#[derive(Clone)]
struct Level {
    size: [u32; 3],
    format: Format,
    /// The page named a sized format.
    is_sized: bool,
    storage: Storage,
    mip: u32,
}

enum Cached {
    Unknown,
    Incomplete,
    Complete(Sampled),
}

/// One texture object of GL.
pub struct Texture {
    pub target: u32,
    pub sampler: SamplerState,
    pub in_use: Rc<Use>,
    /// For WebGL 1: textures whose sides are not powers of two can neither repeat nor have
    /// levels.
    pub strict_sizes: bool,
    base_level: u32,
    max_level: u32,
    /// Number of levels, after glTexStorage.
    immutable: Option<u32>,
    /// Where new levels go if they fit.
    main: Option<Storage>,
    /// By level and face of a cube.
    levels: Vec<[Option<Level>; 6]>,
    /// Without and with levels.
    sampled: [Cached; 2],
    attachments: Vec<(u32, u32, Attachment)>,
    version: u64,
}

fn face_of(target: u32) -> usize {
    match target {
        TEXTURE_CUBE_MAP_POSITIVE_X..=TEXTURE_CUBE_MAP_NEGATIVE_Z => {
            (target - TEXTURE_CUBE_MAP_POSITIVE_X) as usize
        }
        _ => 0,
    }
}

fn level_count(size: [u32; 3]) -> u32 {
    size.into_iter().max().unwrap_or(1).max(1).ilog2() + 1
}

impl Texture {
    /// `target` is what the texture was first bound to.
    pub fn new(target: u32) -> Self {
        Self {
            target,
            sampler: SamplerState::default(),
            in_use: Rc::default(),
            strict_sizes: false,
            base_level: 0,
            max_level: 1000,
            immutable: None,
            main: None,
            levels: Vec::new(),
            sampled: [Cached::Unknown, Cached::Unknown],
            attachments: Vec::new(),
            version: 0,
        }
    }

    /// Changes whenever attachments and views from before are no longer those of this texture.
    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn is_immutable(&self) -> bool {
        self.immutable.is_some()
    }

    /// Format and size of a level, if it is defined.
    pub fn level(&self, target: u32, level: u32) -> Option<(Format, [u32; 3])> {
        self.get(level, face_of(target))
            .map(|level| (level.format, level.size))
    }

    fn get(&self, level: u32, face: usize) -> Option<&Level> {
        self.levels.get(level as usize)?.get(face)?.as_ref()
    }

    fn set(&mut self, level: u32, face: usize, value: Option<Level>) {
        let at = level as usize;
        if self.levels.len() <= at {
            self.levels.resize_with(at + 1, Default::default);
        }
        self.levels[at][face] = value;
        self.changed();
    }

    fn changed(&mut self) {
        self.sampled = [Cached::Unknown, Cached::Unknown];
        self.attachments.clear();
        self.version += 1;
    }

    fn is_cube(&self) -> bool {
        self.target == TEXTURE_CUBE_MAP
    }

    fn is_volume(&self) -> bool {
        self.target == TEXTURE_3D
    }

    fn faces(&self) -> usize {
        if self.is_cube() { 6 } else { 1 }
    }

    /// The size of a level for GL. Layers of an array stay as many.
    fn shrink(&self, size: [u32; 3], level: u32) -> [u32; 3] {
        let half = |side: u32| side.checked_shr(level).unwrap_or(0).max(1);
        let depth = if self.is_volume() {
            half(size[2])
        } else {
            size[2]
        };
        [half(size[0]), half(size[1]), depth]
    }

    fn full_chain(&self, size: [u32; 3]) -> u32 {
        level_count(if self.is_volume() {
            size
        } else {
            [size[0], size[1], 1]
        })
    }

    fn allocate(
        &self,
        gpu: &Gpu,
        format: &Format,
        size: [u32; 3],
        levels: u32,
    ) -> Result<Storage, u32> {
        let (block_width, block_height) = format.wgpu.block_dimensions();
        let limits = &gpu.limits;
        let (side, depth) = if self.is_volume() {
            (
                limits.max_texture_dimension_3d,
                limits.max_texture_dimension_3d,
            )
        } else {
            (
                limits.max_texture_dimension_2d,
                limits.max_texture_array_layers,
            )
        };
        if size[0] > side || size[1] > side || size[2] > depth {
            return Err(INVALID_VALUE);
        }
        let texture = create(
            gpu,
            &wgpu::TextureDescriptor {
                label: Some("texture"),
                size: wgpu::Extent3d {
                    width: size[0].next_multiple_of(block_width),
                    height: size[1].next_multiple_of(block_height),
                    depth_or_array_layers: if self.is_cube() { 6 } else { size[2] },
                },
                mip_level_count: levels,
                sample_count: 1,
                dimension: if self.is_volume() {
                    wgpu::TextureDimension::D3
                } else {
                    wgpu::TextureDimension::D2
                },
                format: format.wgpu,
                usage: usages(gpu, format),
                view_formats: &[],
                texture_binding_view_dimension: None,
            },
        )?;
        Ok(Storage {
            texture,
            size,
            levels,
        })
    }

    fn fits(&self, storage: &Storage, format: &Format, size: [u32; 3], level: u32) -> bool {
        storage.texture.format() == format.wgpu
            && level < storage.levels
            && self.shrink(storage.size, level) == size
    }

    #[allow(clippy::too_many_arguments)]
    /// Defines a level without contents. True if its memory is new, which means zero.
    fn place(
        &mut self,
        recorder: &Recorder,
        level: u32,
        face: usize,
        format: Format,
        is_sized: bool,
        size: [u32; 3],
        expects_levels: bool,
    ) -> Result<bool, u32> {
        let gpu = recorder.gpu();
        let before = self.main.clone();
        let is_only_one = self
            .levels
            .iter()
            .flatten()
            .zip(0..)
            .all(|(other, at)| other.is_none() || at == level as usize * 6 + face);
        if is_only_one && recorder.used_in_main(&self.in_use) {
            // Nothing of the old contents remains. With new memory, the upload does not have to
            // wait for the drawing that used it.
            self.main = None;
            self.in_use = Rc::default();
        }
        if let Some(main) = &self.main
            && self.fits(main, &format, size, level)
        {
            let level_in_main = Level {
                size,
                format,
                is_sized,
                storage: main.clone(),
                mip: level,
            };
            self.set(level, face, Some(level_in_main));
            return Ok(false);
        }
        // Guess level 0 from what is there or from this level.
        let base = if level == 0 {
            Some(size)
        } else {
            self.levels
                .first()
                .and_then(|faces| faces.iter().flatten().next())
                .map(|first| first.size)
                .or_else(|| {
                    let grow = |side: u32| side.checked_mul(1u32.checked_shl(level)?);
                    let depth = if self.is_volume() {
                        grow(size[2])?
                    } else {
                        size[2]
                    };
                    Some([grow(size[0])?, grow(size[1])?, depth])
                })
                .filter(|base| self.shrink(*base, level) == size)
        };
        let main = base.and_then(|base| {
            let levels = if level > 0 || expects_levels {
                self.full_chain(base)
            } else {
                1
            };
            if levels <= level {
                return None;
            }
            Some(self.allocate(gpu, &format, base, levels))
        });
        let (storage, mip) = match main {
            Some(Ok(main)) => {
                if let Some(before) = before {
                    recorder
                        .replaced
                        .set(recorder.replaced.get() + bytes_of(&before.texture));
                }
                self.main = Some(main.clone());
                (main, level)
            }
            Some(Err(error)) if level == 0 => return Err(error),
            // This level does not belong to the others, at least not yet.
            _ => (self.allocate(gpu, &format, size, 1)?, 0),
        };
        self.set(
            level,
            face,
            Some(Level {
                size,
                format,
                is_sized,
                storage,
                mip,
            }),
        );
        Ok(true)
    }

    /// Makes a level zero whose memory was used before.
    fn zero(&mut self, recorder: &mut Recorder, level: u32, face: usize) -> Result<(), u32> {
        let Some(old) = self.get(level, face).cloned() else {
            return Ok(());
        };
        if !recorder
            .gpu()
            .features
            .contains(wgpu::Features::CLEAR_TEXTURE)
        {
            let storage = self.allocate(recorder.gpu(), &old.format, old.size, 1)?;
            self.set(
                level,
                face,
                Some(Level {
                    storage,
                    mip: 0,
                    ..old
                }),
            );
            return Ok(());
        }
        recorder.for_upload(&self.in_use).clear_texture(
            &old.storage.texture,
            &wgpu::ImageSubresourceRange {
                aspect: TextureAspect::All,
                base_mip_level: old.mip,
                mip_level_count: Some(1),
                base_array_layer: if self.is_cube() { face as u32 } else { 0 },
                array_layer_count: self.is_cube().then_some(1),
            },
        );
        Ok(())
    }

    /// `target` may be a face of a cube. Sizes are width, height, and depth or layers.
    pub fn tex_image(
        &mut self,
        recorder: &mut Recorder,
        target: u32,
        level: u32,
        internal_format: u32,
        size: [u32; 3],
        pixels: &Pixels,
    ) -> Result<(), u32> {
        let format = sized(internal_format, pixels.ty);
        let format = Format::new(format, recorder.gpu()).ok_or(INVALID_OPERATION)?;
        if format.is_compressed() {
            return Err(INVALID_OPERATION);
        }
        let is_sized = !is_unsized(internal_format);
        let source = Source::new(&format, size, self.is_flat(), pixels)?;
        self.define(
            recorder,
            target,
            level,
            format,
            is_sized,
            size,
            &pixels.data,
            &source,
        )
    }

    /// Textures without third dimension ignore some of the unpack parameters.
    fn is_flat(&self) -> bool {
        !matches!(self.target, TEXTURE_3D | TEXTURE_2D_ARRAY)
    }

    #[allow(clippy::too_many_arguments)]
    fn define(
        &mut self,
        recorder: &mut Recorder,
        target: u32,
        level: u32,
        format: Format,
        is_sized: bool,
        size: [u32; 3],
        data: &Data,
        source: &Source,
    ) -> Result<(), u32> {
        if self.is_immutable() {
            return Err(INVALID_OPERATION);
        }
        if level >= MAX_LEVELS {
            return Err(INVALID_VALUE);
        }
        let face = face_of(target);
        if size.contains(&0) {
            self.set(level, face, None);
            return Ok(());
        }
        let has_data = !matches!(data, Data::None);
        // Without data it is something to draw to, and most of those have one level.
        let expects_levels = has_data && self.sampler.uses_levels();
        let is_new = self.place(
            recorder,
            level,
            face,
            format,
            is_sized,
            size,
            expects_levels,
        )?;
        if has_data {
            self.write(recorder, level, face, [0; 3], size, data, source)
        } else if is_new {
            Ok(())
        } else {
            self.zero(recorder, level, face)
        }
    }

    pub fn tex_storage(
        &mut self,
        recorder: &mut Recorder,
        levels: u32,
        internal_format: u32,
        size: [u32; 3],
    ) -> Result<(), u32> {
        if self.is_immutable() {
            return Err(INVALID_OPERATION);
        }
        if levels == 0 || size.contains(&0) {
            return Err(INVALID_VALUE);
        }
        if levels > self.full_chain(size) {
            return Err(INVALID_OPERATION);
        }
        let format = Format::new(internal_format, recorder.gpu())
            .filter(|_| !is_unsized(internal_format))
            .ok_or(INVALID_ENUM)?;
        let storage = self.allocate(recorder.gpu(), &format, size, levels)?;
        self.levels.clear();
        self.in_use = Rc::default();
        for mip in 0..levels {
            for face in 0..self.faces() {
                let level = Level {
                    size: self.shrink(size, mip),
                    format,
                    is_sized: true,
                    storage: storage.clone(),
                    mip,
                };
                self.set(mip, face, Some(level));
            }
        }
        self.main = Some(storage);
        self.immutable = Some(levels);
        Ok(())
    }

    /// The level to change a part of.
    fn part(
        &self,
        target: u32,
        level: u32,
        offset: [u32; 3],
        size: [u32; 3],
    ) -> Result<&Level, u32> {
        let found = self.get(level, face_of(target)).ok_or(INVALID_OPERATION)?;
        let inside = (0..3).all(|at| {
            offset[at]
                .checked_add(size[at])
                .is_some_and(|end| end <= found.size[at])
        });
        if inside {
            Ok(found)
        } else {
            Err(INVALID_VALUE)
        }
    }

    pub fn tex_sub_image(
        &mut self,
        recorder: &mut Recorder,
        target: u32,
        level: u32,
        offset: [u32; 3],
        size: [u32; 3],
        pixels: &Pixels,
    ) -> Result<(), u32> {
        let found = self.part(target, level, offset, size)?;
        if found.format.is_compressed() {
            return Err(INVALID_OPERATION);
        }
        let source = Source::new(&found.format, size, self.is_flat(), pixels)?;
        self.write(
            recorder,
            level,
            face_of(target),
            offset,
            size,
            &pixels.data,
            &source,
        )
    }

    pub fn compressed_tex_image(
        &mut self,
        recorder: &mut Recorder,
        target: u32,
        level: u32,
        internal_format: u32,
        size: [u32; 3],
        data: Data,
    ) -> Result<(), u32> {
        let format = Format::new(internal_format, recorder.gpu())
            .filter(Format::is_compressed)
            .ok_or(INVALID_ENUM)?;
        let source = Source::blocks(&format, size, &data)?;
        self.define(recorder, target, level, format, true, size, &data, &source)
    }

    /// `internal_format` has to be that of the level; the caller has checked it.
    pub fn compressed_tex_sub_image(
        &mut self,
        recorder: &mut Recorder,
        target: u32,
        level: u32,
        offset: [u32; 3],
        size: [u32; 3],
        data: Data,
    ) -> Result<(), u32> {
        let found = self.part(target, level, offset, size)?;
        if !found.format.is_compressed() {
            return Err(INVALID_OPERATION);
        }
        // Parts consist of whole blocks, except at the far edges.
        let (width, height) = found.format.wgpu.block_dimensions();
        for (at, block) in [(0, width), (1, height)] {
            let end = offset[at] + size[at];
            if !offset[at].is_multiple_of(block)
                || !end.is_multiple_of(block) && end != found.size[at]
            {
                return Err(INVALID_OPERATION);
            }
        }
        let source = Source::blocks(&found.format, size, &data)?;
        self.write(
            recorder,
            level,
            face_of(target),
            offset,
            size,
            &data,
            &source,
        )
    }

    /// Uploads into a level. The part lies inside, and the data is long enough.
    #[allow(clippy::too_many_arguments)]
    fn write(
        &self,
        recorder: &mut Recorder,
        level: u32,
        face: usize,
        offset: [u32; 3],
        size: [u32; 3],
        data: &Data,
        source: &Source,
    ) -> Result<(), u32> {
        let Some(found) = self.get(level, face) else {
            return Err(INVALID_OPERATION);
        };
        if size.contains(&0) {
            return Ok(());
        }
        let place = wgpu::TexelCopyTextureInfo {
            texture: &found.storage.texture,
            mip_level: found.mip,
            origin: wgpu::Origin3d {
                x: offset[0],
                y: offset[1],
                z: offset[2] + face as u32,
            },
            aspect: TextureAspect::All,
        };
        let bytes = match *data {
            Data::None => return Err(INVALID_VALUE),
            Data::Bytes(bytes) => bytes,
            Data::Buffer {
                buffer,
                in_use,
                offset: start,
            } => {
                if source.copy_buffer(recorder, buffer, in_use, start, &self.in_use, place, size) {
                    return Ok(());
                }
                let bytes =
                    read_buffer(recorder, buffer, start, source.layout.end).ok_or(OUT_OF_MEMORY)?;
                return self.write(
                    recorder,
                    level,
                    face,
                    offset,
                    size,
                    &Data::Bytes(&bytes),
                    source,
                );
            }
        };
        let is_partial = [0, 1].iter().any(|at| size[*at] != found.size[*at]);
        match source.conversion {
            // Depth can only be copied as a whole.
            Some(conversion) if !(found.format.is_depth_or_stencil() && is_partial) => {
                source.stage(recorder, bytes, &conversion, &self.in_use, place, size)
            }
            _ => self.draw_depth(recorder, level, face, offset, size, bytes, source),
        }
    }

    /// Depth and stencil values cannot be copied, so they come from other textures.
    #[allow(clippy::too_many_arguments)]
    fn draw_depth(
        &self,
        recorder: &mut Recorder,
        level: u32,
        face: usize,
        offset: [u32; 3],
        size: [u32; 3],
        bytes: &[u8],
        source: &Source,
    ) -> Result<(), u32> {
        let gpu = recorder.gpu().clone();
        let copier = recorder.copier.clone();
        let (width, height) = (size[0] as usize, size[1] as usize);
        let has_stencil = source.pixel == 8 || source.ty == UNSIGNED_INT_24_8;
        for layer in 0..size[2] {
            let Some(target) = self.attach(level, face as u32 + offset[2] + layer) else {
                return Err(INVALID_OPERATION);
            };
            // Depth as floats, then stencil as bytes.
            for stencil in [false, true] {
                if stencil && !has_stencil {
                    continue;
                }
                let (format, each, aspect) = if stencil {
                    (R8UI, 1, STENCIL_BUFFER_BIT)
                } else {
                    (R32F, 4, DEPTH_BUFFER_BIT)
                };
                let format = Format::new(format, &gpu).ok_or(INVALID_OPERATION)?;
                let picture = temporary(&gpu, format, [size[0], size[1]]);
                let mut converted = Vec::new();
                converted
                    .try_reserve_exact(width * height * each)
                    .map_err(|_| OUT_OF_MEMORY)?;
                for row in 0..height {
                    let start = source.layout.start
                        + source.layout.image * u64::from(layer)
                        + source.layout.row * row as u64;
                    let row = &bytes[start as usize..][..width * source.pixel];
                    for pixel in row.chunks_exact(source.pixel) {
                        let (depth, bits) = depth_and_stencil(source.ty, pixel);
                        if stencil {
                            converted.push(bits);
                        } else {
                            converted.extend_from_slice(&depth.to_le_bytes());
                        }
                    }
                }
                let plain = Conversion::new(
                    &format,
                    if stencil { RED_INTEGER } else { RED },
                    if stencil { UNSIGNED_BYTE } else { FLOAT },
                )
                .ok_or(INVALID_OPERATION)?;
                let rows = Source {
                    layout: Layout {
                        start: 0,
                        row: (width * each) as u64,
                        image: 0,
                        end: converted.len() as u64,
                    },
                    pixel: each,
                    ty: 0,
                    conversion: None,
                    block: (1, 1),
                };
                rows.stage(
                    recorder,
                    &converted,
                    &plain,
                    &picture.in_use,
                    wgpu::TexelCopyTextureInfo {
                        texture: &picture.texture,
                        mip_level: 0,
                        origin: Default::default(),
                        aspect: TextureAspect::All,
                    },
                    [size[0], size[1], 1],
                )?;
                let [x, y] = [offset[0] as i32, offset[1] as i32];
                let to = [x, y, x + size[0] as i32, y + size[1] as i32];
                let from = [0, 0, size[0] as i32, size[1] as i32];
                copier.blit(recorder, &picture, &target, from, to, None, false, aspect);
            }
        }
        Ok(())
    }

    /// `rect` is x, y, width, height in `from`. What lies outside of it becomes zero.
    pub fn copy_tex_image(
        &mut self,
        recorder: &mut Recorder,
        target: u32,
        level: u32,
        internal_format: u32,
        from: &Attachment,
        rect: [i32; 4],
    ) -> Result<(), u32> {
        if self.is_immutable() {
            return Err(INVALID_OPERATION);
        }
        let size = [
            u32::try_from(rect[2]).map_err(|_| INVALID_VALUE)?,
            u32::try_from(rect[3]).map_err(|_| INVALID_VALUE)?,
            1,
        ];
        let ty = match from.format.bits[0] {
            32 => FLOAT,
            11 | 16 if from.format.gl != R16 && from.format.gl != RGBA16 => HALF_FLOAT,
            _ => UNSIGNED_BYTE,
        };
        let format = Format::new(sized(internal_format, ty), recorder.gpu())
            .filter(|format| !format.is_compressed())
            .ok_or(INVALID_OPERATION)?;
        // Its own memory stays alive if this texture gets another.
        let from = from.clone();
        let source = Source::nothing();
        let is_sized = !is_unsized(internal_format);
        // A level cannot be copied to itself once it is zero.
        let is_own = self
            .get(level, face_of(target))
            .is_some_and(|old| old.storage.texture == from.texture);
        if is_own {
            self.main = None;
        }
        self.define(
            recorder,
            target,
            level,
            format,
            is_sized,
            size,
            &Data::None,
            &source,
        )?;
        self.copy_tex_sub_image(recorder, target, level, [0; 3], &from, rect)
    }

    pub fn copy_tex_sub_image(
        &mut self,
        recorder: &mut Recorder,
        target: u32,
        level: u32,
        offset: [u32; 3],
        from: &Attachment,
        rect: [i32; 4],
    ) -> Result<(), u32> {
        let [x, y, width, height] = rect;
        if width < 0 || height < 0 {
            return Err(INVALID_VALUE);
        }
        if width == 0 || height == 0 {
            return Ok(());
        }
        let size = [width as u32, height as u32, 1];
        let found = self.part(target, level, offset, size)?;
        let kinds = (from.format.kind, found.format.kind);
        if kinds.0 != kinds.1 {
            return Err(INVALID_OPERATION);
        }
        let can_draw = found
            .storage
            .texture
            .usage()
            .contains(wgpu::TextureUsages::RENDER_ATTACHMENT);
        if !can_draw && found.format.wgpu != from.format.wgpu {
            return Err(INVALID_OPERATION);
        }
        let layer = face_of(target) as u32 + offset[2];
        let to = self.attach(level, layer).ok_or(INVALID_OPERATION)?;
        let [to_x, to_y] = [offset[0] as i32, offset[1] as i32];
        let copier = recorder.copier.clone();
        copier.blit(
            recorder,
            from,
            &to,
            [x, y, x.saturating_add(width), y.saturating_add(height)],
            [to_x, to_y, to_x + width, to_y + height],
            None,
            false,
            COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT,
        );
        Ok(())
    }

    pub fn generate_mipmap(&mut self, recorder: &mut Recorder) -> Result<(), u32> {
        let base = match self.immutable {
            Some(levels) => self.base_level.min(levels - 1),
            None => self.base_level,
        };
        let first = self.get(base, 0).ok_or(INVALID_OPERATION)?.clone();
        let same = |level: &Level| level.format == first.format && level.size == first.size;
        if !(0..self.faces()).all(|face| self.get(base, face).is_some_and(same))
            || self.is_cube() && first.size[0] != first.size[1]
        {
            return Err(INVALID_OPERATION);
        }
        let can_draw =
            usages(recorder.gpu(), &first.format).contains(wgpu::TextureUsages::RENDER_ATTACHMENT);
        if first.format.kind != Kind::Float || first.format.is_compressed() || !can_draw {
            return Err(INVALID_OPERATION);
        }
        let mut last = base + self.full_chain(first.size) - 1;
        last = last.min(self.max_level).min(MAX_LEVELS - 1);
        if let Some(levels) = self.immutable {
            last = last.min(levels - 1);
        }
        if last <= base {
            return Ok(());
        }
        let (storage, first_mip) = self.gather(recorder, base, base, last)?;
        for level in base + 1..=last {
            for face in 0..self.faces() {
                let made = Level {
                    size: self.shrink(first.size, level - base),
                    storage: storage.clone(),
                    mip: first_mip + level - base,
                    ..first
                };
                // Attachments and views stay valid if this level is where it was.
                let is_there = self.get(level, face).is_some_and(|old| {
                    old.storage.texture == made.storage.texture
                        && old.mip == made.mip
                        && old.format == made.format
                });
                if !is_there {
                    self.set(level, face, Some(made));
                }
            }
        }
        let copier = recorder.copier.clone();
        copier.mipmaps(
            recorder,
            &storage.texture,
            &first.format,
            &self.in_use,
            first_mip,
            last - base,
        );
        Ok(())
    }

    /// Brings the levels from `base` to `filled` into one wgpu texture that has room up to
    /// `last`. Returns it and the place of `base` in it. All are defined and fit together.
    fn gather(
        &mut self,
        recorder: &mut Recorder,
        base: u32,
        filled: u32,
        last: u32,
    ) -> Result<(Storage, u32), u32> {
        let first = self.get(base, 0).ok_or(INVALID_OPERATION)?.clone();
        let has_room = |storage: &Storage, mip: u32| {
            storage.texture.format() == first.format.wgpu
                && mip + (last - base) < storage.levels
                && self.shrink(storage.size, mip) == first.size
                && (base..=last).all(|level| {
                    self.shrink(storage.size, mip + level - base)
                        == self.shrink(first.size, level - base)
                })
        };
        let (storage, mip) = if has_room(&first.storage, first.mip) {
            (first.storage.clone(), first.mip)
        } else if let Some(main) = self.main.clone().filter(|main| has_room(main, base)) {
            (main, base)
        } else {
            let levels = if base == 0 {
                self.full_chain(first.size)
            } else {
                last - base + 1
            };
            let storage = self.allocate(recorder.gpu(), &first.format, first.size, levels)?;
            if base == 0 {
                self.main = Some(storage.clone());
            }
            (storage, 0)
        };
        for level in base..=filled {
            for face in 0..self.faces() {
                let old = self.get(level, face).ok_or(INVALID_OPERATION)?.clone();
                let new_mip = mip + level - base;
                if old.storage.texture == storage.texture && old.mip == new_mip {
                    continue;
                }
                let place = |texture, mip_level| wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: face as u32,
                    },
                    aspect: TextureAspect::All,
                };
                recorder.for_upload(&self.in_use).copy_texture_to_texture(
                    place(&old.storage.texture, old.mip),
                    place(&storage.texture, new_mip),
                    extent(&old.format, old.size),
                );
                self.set(
                    level,
                    face,
                    Some(Level {
                        storage: storage.clone(),
                        mip: new_mip,
                        ..old
                    }),
                );
            }
        }
        Ok((storage, mip))
    }

    pub fn set_parameter_i32(&mut self, name: u32, value: i32) -> Result<(), u32> {
        let level = u32::try_from(value).map_err(|_| INVALID_VALUE);
        match name {
            TEXTURE_BASE_LEVEL => self.base_level = level?,
            TEXTURE_MAX_LEVEL => self.max_level = level?,
            _ => return self.sampler.set_i32(name, value),
        }
        self.sampled = [Cached::Unknown, Cached::Unknown];
        Ok(())
    }

    pub fn set_parameter_f32(&mut self, name: u32, value: f32) -> Result<(), u32> {
        match name {
            TEXTURE_BASE_LEVEL | TEXTURE_MAX_LEVEL => self.set_parameter_i32(name, value as i32),
            _ => self.sampler.set_f32(name, value),
        }
    }

    pub fn parameter_i32(&self, name: u32) -> Option<i32> {
        Some(match name {
            TEXTURE_BASE_LEVEL => self.base_level as i32,
            TEXTURE_MAX_LEVEL => self.max_level as i32,
            TEXTURE_IMMUTABLE_FORMAT => self.is_immutable().into(),
            TEXTURE_IMMUTABLE_LEVELS => self.immutable.unwrap_or(0) as i32,
            _ => return self.sampler.get_i32(name),
        })
    }

    pub fn parameter_f32(&self, name: u32) -> Option<f32> {
        self.sampler
            .get_f32(name)
            .or_else(|| self.parameter_i32(name).map(|value| value as f32))
    }

    /// None if the texture is incomplete with this sampler, which is its own or a sampler
    /// object. Then shaders read `Blanks`.
    pub fn sample_view(
        &mut self,
        recorder: &mut Recorder,
        sampler: &SamplerState,
    ) -> Option<&Sampled> {
        let with_levels = sampler.uses_levels();
        let at = usize::from(with_levels);
        if matches!(self.sampled[at], Cached::Unknown) {
            self.sampled[at] = match self.make_view(recorder, with_levels) {
                Some(sampled) => Cached::Complete(sampled),
                None => Cached::Incomplete,
            };
        }
        let Cached::Complete(sampled) = &self.sampled[at] else {
            return None;
        };
        let base = match self.immutable {
            Some(levels) => self.base_level.min(levels - 1),
            None => self.base_level,
        };
        let level = self.get(base, 0)?;
        if sampler.is_linear() {
            let nearest_only = match level.format.kind {
                Kind::Float => !level.format.filterable,
                // Formats without size come from WebGL 1, which allows it.
                Kind::Depth | Kind::DepthStencil => level.is_sized && !sampler.compare,
                _ => true,
            };
            if nearest_only {
                return None;
            }
        }
        if self.strict_sizes {
            let [width, height, _] = level.size;
            let is_free = width.is_power_of_two() && height.is_power_of_two();
            let is_simple = !with_levels && sampler.wrap[..2] == [CLAMP_TO_EDGE; 2];
            if !is_free && !is_simple {
                return None;
            }
        }
        Some(sampled)
    }

    fn make_view(&mut self, recorder: &mut Recorder, with_levels: bool) -> Option<Sampled> {
        let (mut base, mut max) = (self.base_level, self.max_level);
        if let Some(levels) = self.immutable {
            base = base.min(levels - 1);
            max = max.clamp(base, levels - 1);
        }
        let first = self.get(base, 0)?.clone();
        if max < base || self.is_cube() && first.size[0] != first.size[1] {
            return None;
        }
        let last = if with_levels {
            (base + self.full_chain(first.size) - 1).min(max)
        } else {
            base
        };
        for level in base..=last {
            let size = self.shrink(first.size, level - base);
            for face in 0..self.faces() {
                let found = self.get(level, face)?;
                if found.size != size || found.format.gl != first.format.gl {
                    return None;
                }
            }
        }
        let (storage, mip) = self.gather(recorder, base, last, last).ok()?;
        let count = last - base + 1;
        let format = &first.format;
        let dimension = match self.target {
            TEXTURE_CUBE_MAP => Dimension::Cube,
            TEXTURE_3D => Dimension::D3,
            TEXTURE_2D_ARRAY => Dimension::D2Array,
            _ => Dimension::D2,
        };
        let view = storage.texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(dimension),
            usage: Some(wgpu::TextureUsages::TEXTURE_BINDING),
            aspect: if format.kind == Kind::DepthStencil {
                TextureAspect::DepthOnly
            } else {
                TextureAspect::All
            },
            base_mip_level: mip,
            mip_level_count: Some(count),
            swizzle: format.swizzle,
            ..Default::default()
        });
        Some(Sampled {
            view,
            id: next_id(),
            sample_type: format.sample_type(),
            dimension,
            texture: storage.texture,
            levels: (mip, count),
        })
    }

    fn attach(&self, level: u32, layer: u32) -> Option<Attachment> {
        let face = if self.is_cube() { layer as usize } else { 0 };
        let found = self.get(level, face)?;
        if !self.is_cube() && layer >= found.size[2] {
            return None;
        }
        Some(Attachment::new(
            found.storage.texture.clone(),
            found.format,
            [found.size[0], found.size[1]],
            found.mip,
            layer,
            self.is_volume().then_some(layer),
            self.in_use.clone(),
        ))
    }

    /// `layer` is the face of a cube, the layer of an array or the slice of a 3D texture. None if
    /// that does not exist. The attachment is valid as long as `version` is the same.
    pub fn attachment(
        &mut self,
        recorder: &mut Recorder,
        level: u32,
        layer: u32,
    ) -> Option<Attachment> {
        let known = self
            .attachments
            .iter()
            .find(|known| (known.0, known.1) == (level, layer));
        if let Some((.., attachment)) = known {
            return Some(attachment.clone());
        }
        let attachment = self.attach(level, layer)?;
        attachment.fill_alpha(recorder);
        self.attachments.push((level, layer, attachment.clone()));
        Some(attachment)
    }
}

fn usages(gpu: &Gpu, format: &Format) -> wgpu::TextureUsages {
    (wgpu::TextureUsages::COPY_SRC
        | wgpu::TextureUsages::COPY_DST
        | wgpu::TextureUsages::TEXTURE_BINDING
        | wgpu::TextureUsages::RENDER_ATTACHMENT)
        & format.features(gpu).allowed_usages
}

/// Copies of compressed formats consist of whole blocks.
fn extent(format: &Format, size: [u32; 3]) -> wgpu::Extent3d {
    let (width, height) = format.wgpu.block_dimensions();
    wgpu::Extent3d {
        width: size[0].next_multiple_of(width),
        height: size[1].next_multiple_of(height),
        depth_or_array_layers: size[2],
    }
}

fn create(gpu: &Gpu, descriptor: &wgpu::TextureDescriptor) -> Result<wgpu::Texture, u32> {
    let invalid = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let memory = gpu.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let texture = gpu.device.create_texture(descriptor);
    let (memory, invalid) = (
        pollster::block_on(memory.pop()),
        pollster::block_on(invalid.pop()),
    );
    if let Some(error) = memory {
        log::warn!("No memory for a texture: {error}");
        return Err(OUT_OF_MEMORY);
    }
    if let Some(error) = invalid {
        log::warn!("Impossible texture: {error}");
        return Err(INVALID_OPERATION);
    }
    Ok(texture)
}

/// The arrangement of data for an upload, checked.
struct Source {
    layout: Layout,
    /// Bytes of a pixel or block of the page.
    pixel: usize,
    ty: u32,
    /// None if a shader has to write it, as for most depth formats.
    conversion: Option<Conversion>,
    block: (u32, u32),
}

impl Source {
    fn nothing() -> Self {
        Self {
            layout: Layout {
                start: 0,
                row: 0,
                image: 0,
                end: 0,
            },
            pixel: 1,
            ty: 0,
            conversion: None,
            block: (1, 1),
        }
    }

    fn new(format: &Format, size: [u32; 3], is_flat: bool, pixels: &Pixels) -> Result<Self, u32> {
        let pixel = pixel_size(pixels.format, pixels.ty).ok_or(INVALID_OPERATION)?;
        let conversion = Conversion::new(format, pixels.format, pixels.ty);
        let fits = match format.kind {
            Kind::Depth => {
                pixels.format == DEPTH_COMPONENT
                    && matches!(pixels.ty, UNSIGNED_SHORT | UNSIGNED_INT | FLOAT)
            }
            Kind::DepthStencil => pixels.format == DEPTH_STENCIL,
            Kind::Stencil => false,
            _ => conversion.is_some(),
        };
        if !fits {
            return Err(INVALID_OPERATION);
        }
        let mut unpack = pixels.unpack;
        if is_flat {
            unpack.image_height = 0;
            unpack.skip_images = 0;
        }
        if size.contains(&0) || matches!(pixels.data, Data::None) {
            return Ok(Self::nothing());
        }
        let layout = Layout::new(&unpack, size, pixel).ok_or(INVALID_OPERATION)?;
        if layout.end > pixels.data.len() {
            return Err(INVALID_OPERATION);
        }
        Ok(Self {
            layout,
            pixel,
            ty: pixels.ty,
            // Among the depth formats, only this one can be copied to.
            conversion: conversion.filter(|_| {
                !format.is_depth_or_stencil() || format.wgpu == wgpu::TextureFormat::Depth16Unorm
            }),
            block: (1, 1),
        })
    }

    fn blocks(format: &Format, size: [u32; 3], data: &Data) -> Result<Self, u32> {
        let block = format.wgpu.block_dimensions();
        let bytes = format.wgpu.block_copy_size(None).ok_or(INVALID_OPERATION)? as usize;
        if size.contains(&0) || matches!(data, Data::None) {
            return Ok(Self::nothing());
        }
        let blocks = [
            size[0].div_ceil(block.0),
            size[1].div_ceil(block.1),
            size[2],
        ];
        let tight = Unpack {
            alignment: 1,
            ..Default::default()
        };
        let layout = Layout::new(&tight, blocks, bytes).ok_or(INVALID_VALUE)?;
        let wrong = match data {
            Data::Bytes(bytes) => bytes.len() as u64 != layout.end,
            _ => layout.end > data.len(),
        };
        if wrong {
            return Err(INVALID_VALUE);
        }
        Ok(Self {
            layout,
            pixel: bytes,
            ty: 0,
            conversion: Some(Conversion::blocks(bytes)),
            block,
        })
    }

    /// Size in pixels or blocks, and in pixels of whole blocks.
    fn extents(&self, size: [u32; 3]) -> ([usize; 3], wgpu::Extent3d) {
        let (width, height) = (
            size[0].div_ceil(self.block.0),
            size[1].div_ceil(self.block.1),
        );
        (
            [width as usize, height as usize, size[2] as usize],
            wgpu::Extent3d {
                width: width * self.block.0,
                height: height * self.block.1,
                depth_or_array_layers: size[2],
            },
        )
    }

    /// Converts straight into memory that the graphics card copies from.
    fn stage(
        &self,
        recorder: &mut Recorder,
        bytes: &[u8],
        conversion: &Conversion,
        in_use: &Use,
        place: wgpu::TexelCopyTextureInfo,
        size: [u32; 3],
    ) -> Result<(), u32> {
        let ([width, height, depth], extent) = self.extents(size);
        let used = width * conversion.to;
        let pitch = used.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize);
        let total = pitch as u64 * height as u64 * depth as u64;
        if total > recorder.gpu().limits.max_buffer_size {
            return Err(OUT_OF_MEMORY);
        }
        let layout = self.layout;
        let (buffer, offset) = recorder.stage(total, 16, |mut memory| {
            if conversion.is_copy()
                && layout.row == pitch as u64
                && (depth == 1 || layout.image == layout.row * height as u64)
            {
                // The last row of the page may end early.
                let bytes = &bytes[layout.start as usize..layout.end as usize];
                memory.slice(..bytes.len()).copy_from_slice(bytes);
                return;
            }
            for image in 0..depth {
                for row in 0..height {
                    let from = layout.start as usize
                        + image * layout.image as usize
                        + row * layout.row as usize;
                    let to = (image * height + row) * pitch;
                    conversion.row(
                        &bytes[from..from + width * conversion.from],
                        memory.slice(to..to + used),
                    );
                }
            }
        });
        recorder.for_upload(in_use).copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset,
                    bytes_per_row: Some(pitch as u32),
                    rows_per_image: Some(height as u32),
                },
            },
            place,
            extent,
        );
        Ok(())
    }

    /// Lets the graphics card copy from the page's buffer. False if it needs a conversion.
    #[allow(clippy::too_many_arguments)]
    fn copy_buffer(
        &self,
        recorder: &mut Recorder,
        buffer: &wgpu::Buffer,
        buffer_in_use: &Use,
        offset: u64,
        in_use: &Use,
        place: wgpu::TexelCopyTextureInfo,
        size: [u32; 3],
    ) -> bool {
        let Some(conversion) = self.conversion else {
            return false;
        };
        let ([_, height, _], extent) = self.extents(size);
        let layout = self.layout;
        let is_free = recorder
            .gpu()
            .features
            .contains(wgpu::Features::UNRESTRICTED_BYTES_PER_ROW);
        let alignment = if is_free { self.pixel as u64 } else { 256 };
        let start = offset + layout.start;
        if !conversion.is_copy()
            || !start.is_multiple_of(self.pixel.max(4) as u64)
            || !layout.row.is_multiple_of(alignment)
            || !layout.image.is_multiple_of(layout.row)
            || layout.row > u64::from(u32::MAX)
            || layout.image / layout.row < height as u64
            || layout.image / layout.row > u64::from(u32::MAX)
            || layout.row < (extent.width / self.block.0) as u64 * self.pixel as u64
            || place.texture.format().is_depth_stencil_format()
        {
            return false;
        }
        if recorder.used_in_main(buffer_in_use) || recorder.used_in_main(in_use) {
            recorder.uses(buffer_in_use);
            recorder.uses(in_use);
        }
        recorder.for_upload(in_use).copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: start,
                    bytes_per_row: Some(layout.row as u32),
                    rows_per_image: Some((layout.image / layout.row) as u32),
                },
            },
            place,
            extent,
        );
        true
    }
}

/// glRenderbufferStorage. The contents are zero. None if a side is zero.
pub fn renderbuffer_storage(
    recorder: &mut Recorder,
    samples: u32,
    internal_format: u32,
    width: u32,
    height: u32,
) -> Result<Option<Attachment>, u32> {
    let gpu = recorder.gpu().clone();
    let format = Format::new(internal_format, &gpu)
        .filter(|format| format.renderable)
        .ok_or(INVALID_ENUM)?;
    let limit = gpu.limits.max_texture_dimension_2d;
    if width > limit || height > limit {
        return Err(INVALID_VALUE);
    }
    // The smallest number that is enough.
    let samples = match samples {
        0 => 1,
        _ => format
            .samples(&gpu)
            .into_iter()
            .rev()
            .find(|count| *count >= samples)
            .ok_or(INVALID_OPERATION)?,
    };
    if width == 0 || height == 0 {
        return Ok(None);
    }
    let texture = create(
        &gpu,
        &wgpu::TextureDescriptor {
            label: Some("renderbuffer"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format: format.wgpu,
            usage: usages(&gpu, &format),
            view_formats: &[],
            texture_binding_view_dimension: None,
        },
    )?;
    let attachment = Attachment::new(texture, format, [width, height], 0, 0, None, Rc::default());
    attachment.fill_alpha(recorder);
    Ok(Some(attachment))
}

/// Everything that makes one sampler differ from another.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SamplerKey {
    filters: [u32; 2],
    wrap: [u32; 3],
    lod: [u32; 2],
    compare: Option<u32>,
    anisotropy: u16,
}

/// How many samplers a context keeps for later.
const MAX_SAMPLERS: usize = 256;

/// Samplers, each made once.
#[derive(Default)]
pub struct SamplerCache {
    samplers: FxHashMap<SamplerKey, (wgpu::Sampler, u64)>,
}

impl SamplerCache {
    /// The sampler and its id. `sample_type` is what the shader's slot is bound as: Depth gives
    /// one that compares.
    pub fn get(
        &mut self,
        device: &wgpu::Device,
        state: &SamplerState,
        sample_type: SampleType,
    ) -> &(wgpu::Sampler, u64) {
        let compares = sample_type == SampleType::Depth;
        let can_filter = compares || sample_type == SampleType::Float { filterable: true };
        let filters = if can_filter {
            [state.min_filter, state.mag_filter]
        } else if state.uses_levels() {
            [NEAREST_MIPMAP_NEAREST, NEAREST]
        } else {
            [NEAREST; 2]
        };
        let is_smooth = filters == [LINEAR_MIPMAP_LINEAR, LINEAR];
        // wgpu knows no negative levels, and the lower limit wins in GL. NaN becomes 0.
        let min_lod = state.min_lod.max(0.0);
        let max_lod = state.max_lod.max(min_lod);
        let key = SamplerKey {
            filters,
            wrap: state.wrap,
            lod: [min_lod.to_bits(), max_lod.to_bits()],
            compare: compares.then_some(state.compare_func),
            anisotropy: if is_smooth {
                state.anisotropy.clamp(1.0, 16.0) as u16
            } else {
                1
            },
        };
        // A page can ask for any level of detail, and devices have few samplers to give.
        if self.samplers.len() >= MAX_SAMPLERS && !self.samplers.contains_key(&key) {
            self.samplers.clear();
        }
        self.samplers
            .entry(key)
            .or_insert_with(|| (key.create(device), next_id()))
    }
}

impl SamplerKey {
    fn create(&self, device: &wgpu::Device) -> wgpu::Sampler {
        let wrap = |at: usize| match self.wrap[at] {
            CLAMP_TO_EDGE => wgpu::AddressMode::ClampToEdge,
            MIRRORED_REPEAT => wgpu::AddressMode::MirrorRepeat,
            _ => wgpu::AddressMode::Repeat,
        };
        let filter = |linear: bool| {
            if linear {
                wgpu::FilterMode::Linear
            } else {
                wgpu::FilterMode::Nearest
            }
        };
        let [min, mag] = self.filters;
        // Views for filters without levels have a single one, so the filter between levels does
        // not matter then. The limits must stay: they decide between the other two filters.
        device.create_sampler(&wgpu::SamplerDescriptor {
            label: None,
            address_mode_u: wrap(0),
            address_mode_v: wrap(1),
            address_mode_w: wrap(2),
            mag_filter: filter(mag == LINEAR),
            min_filter: filter(matches!(
                min,
                LINEAR | LINEAR_MIPMAP_NEAREST | LINEAR_MIPMAP_LINEAR
            )),
            mipmap_filter: if matches!(min, NEAREST_MIPMAP_LINEAR | LINEAR_MIPMAP_LINEAR) {
                wgpu::MipmapFilterMode::Linear
            } else {
                wgpu::MipmapFilterMode::Nearest
            },
            lod_min_clamp: f32::from_bits(self.lod[0]),
            lod_max_clamp: f32::from_bits(self.lod[1]),
            compare: self.compare.map(|func| match func {
                NEVER => wgpu::CompareFunction::Never,
                LESS => wgpu::CompareFunction::Less,
                EQUAL => wgpu::CompareFunction::Equal,
                GREATER => wgpu::CompareFunction::Greater,
                NOTEQUAL => wgpu::CompareFunction::NotEqual,
                GEQUAL => wgpu::CompareFunction::GreaterEqual,
                ALWAYS => wgpu::CompareFunction::Always,
                _ => wgpu::CompareFunction::LessEqual,
            }),
            anisotropy_clamp: self.anisotropy,
            border_color: None,
        })
    }
}

/// What shaders read when a texture is missing or incomplete: (0, 0, 0, 1).
#[derive(Default)]
pub struct Blanks {
    made: FxHashMap<(Dimension, SampleType), Sampled>,
}

impl Blanks {
    pub fn get(
        &mut self,
        recorder: &mut Recorder,
        dimension: Dimension,
        sample_type: SampleType,
    ) -> &Sampled {
        self.made
            .entry((dimension, sample_type))
            .or_insert_with(|| blank(recorder, dimension, sample_type))
    }
}

fn blank(recorder: &mut Recorder, dimension: Dimension, sample_type: SampleType) -> Sampled {
    let (format, alpha) = match sample_type {
        SampleType::Float { .. } => (wgpu::TextureFormat::Rgba8Unorm, Some(255)),
        SampleType::Sint => (wgpu::TextureFormat::Rgba8Sint, Some(1)),
        SampleType::Uint => (wgpu::TextureFormat::Rgba8Uint, Some(1)),
        // Zero already, like all new memory.
        SampleType::Depth => (wgpu::TextureFormat::Depth16Unorm, None),
    };
    let layers = match dimension {
        Dimension::Cube | Dimension::CubeArray => 6,
        _ => 1,
    };
    let size = wgpu::Extent3d {
        width: 1,
        height: 1,
        depth_or_array_layers: layers,
    };
    let texture = recorder
        .gpu()
        .device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("blank"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: match dimension {
                Dimension::D1 => wgpu::TextureDimension::D1,
                Dimension::D3 => wgpu::TextureDimension::D3,
                _ => wgpu::TextureDimension::D2,
            },
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
    if let Some(alpha) = alpha {
        recorder.gpu().queue.write_texture(
            texture.as_image_copy(),
            &[0, 0, 0, alpha].repeat(layers as usize),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            size,
        );
    }
    let view = texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(dimension),
        ..Default::default()
    });
    Sampled {
        view,
        id: next_id(),
        sample_type,
        dimension,
        texture,
        levels: (0, 1),
    }
}

/// About how much memory a texture takes, without its smaller levels.
fn bytes_of(texture: &wgpu::Texture) -> u64 {
    let (size, format) = (texture.size(), texture.format());
    let (width, height) = format.block_dimensions();
    let block = format.block_copy_size(None).unwrap_or(4);
    u64::from(size.width / width)
        * u64::from(size.height / height)
        * u64::from(size.depth_or_array_layers)
        * u64::from(block)
}
