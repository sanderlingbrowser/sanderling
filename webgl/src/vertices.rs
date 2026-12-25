//! Vertex arrays, and vertex and index data in forms that wgpu knows.

use std::hash::Hash;

use glow::{
    BYTE, DOUBLE, FIXED, FLOAT, HALF_FLOAT, INT, INT_2_10_10_10_REV, LINE_LOOP, SHORT,
    TRIANGLE_FAN, UNSIGNED_BYTE, UNSIGNED_INT, UNSIGNED_INT_2_10_10_10_REV, UNSIGNED_SHORT,
};
use sanderling_shader::InputKind;
use wgpu::VertexFormat as F;

use crate::buffer::SharedBuffer;
use crate::gpu::Gpu;

pub const MAX_ATTRIBUTES: usize = 16;

/// Bytes of converted data for one draw, so that pages cannot use up all memory.
const MAX_CONVERTED: u64 = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Layout {
    pub size: i32,
    pub ty: u32,
    pub normalized: bool,
    pub integer: bool,
    /// As glVertexAttribPointer got it.
    pub stride: u32,
    pub offset: u32,
}

#[derive(Clone)]
pub struct Attribute {
    pub enabled: bool,
    pub buffer: Option<SharedBuffer>,
    pub layout: Layout,
    pub divisor: u32,
}

impl Default for Attribute {
    fn default() -> Self {
        Self {
            enabled: false,
            buffer: None,
            layout: Layout {
                size: 4,
                ty: FLOAT,
                normalized: false,
                integer: false,
                stride: 0,
                offset: 0,
            },
            divisor: 0,
        }
    }
}

#[derive(Clone, Default)]
pub struct VertexArray {
    pub attributes: [Attribute; MAX_ATTRIBUTES],
    pub indices: Option<SharedBuffer>,
}

/// The value of an attribute without an array.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Constant {
    pub words: [u32; 4],
    pub kind: InputKind,
}

impl Default for Constant {
    fn default() -> Self {
        Self {
            words: [0., 0., 0., 1f32].map(f32::to_bits),
            kind: InputKind::Float,
        }
    }
}

pub const fn type_size(ty: u32) -> u32 {
    match ty {
        BYTE | UNSIGNED_BYTE => 1,
        SHORT | UNSIGNED_SHORT | HALF_FLOAT => 2,
        DOUBLE => 8,
        _ => 4,
    }
}

impl Layout {
    pub fn element_size(&self) -> u32 {
        match self.ty {
            INT_2_10_10_10_REV | UNSIGNED_INT_2_10_10_10_REV => 4,
            ty => type_size(ty) * self.size as u32,
        }
    }

    pub fn step(&self) -> u32 {
        if self.stride == 0 {
            self.element_size()
        } else {
            self.stride
        }
    }

    /// The format in which the graphics card can read the data as it is, and what the shader
    /// then gets. `None` if the data has to be converted. `components` is how many of them the
    /// shader reads.
    pub fn native(&self, components: u32) -> Option<(F, InputKind)> {
        let step = self.step();
        if !step.is_multiple_of(4) || step < self.element_size() {
            return None;
        }
        // There are no formats with three small components. If the shader wants no fourth, it
        // does not matter what is there.
        let size = match (self.size, type_size(self.ty)) {
            (3, 1 | 2) if components <= 3 && step >= 4 * type_size(self.ty) => 4,
            (3, 1 | 2) => return None,
            (size, _) => size,
        };
        // Attributes begin at multiples of their size, up to 4.
        let bytes = match self.ty {
            INT_2_10_10_10_REV | UNSIGNED_INT_2_10_10_10_REV => 4,
            ty => type_size(ty) * size as u32,
        };
        if !(self.offset % 4).is_multiple_of(bytes.min(4)) || self.offset % 4 + bytes > step {
            return None;
        }
        let at = match size {
            1..=4 => size as usize - 1,
            _ => return None,
        };
        let float = |formats: [F; 4]| Some((formats[at], InputKind::Float));
        let int = |formats: [F; 4]| Some((formats[at], InputKind::Int));
        let uint = |formats: [F; 4]| Some((formats[at], InputKind::Uint));
        let normalized = self.normalized && !self.integer;
        match (self.ty, normalized) {
            (FLOAT, _) => float([F::Float32, F::Float32x2, F::Float32x3, F::Float32x4]),
            (HALF_FLOAT, _) => float([F::Float16, F::Float16x2, F::Float16x4, F::Float16x4]),
            (BYTE, true) => float([F::Snorm8, F::Snorm8x2, F::Snorm8x4, F::Snorm8x4]),
            (UNSIGNED_BYTE, true) => float([F::Unorm8, F::Unorm8x2, F::Unorm8x4, F::Unorm8x4]),
            (SHORT, true) => float([F::Snorm16, F::Snorm16x2, F::Snorm16x4, F::Snorm16x4]),
            (UNSIGNED_SHORT, true) => float([F::Unorm16, F::Unorm16x2, F::Unorm16x4, F::Unorm16x4]),
            (BYTE, false) => int([F::Sint8, F::Sint8x2, F::Sint8x4, F::Sint8x4]),
            (UNSIGNED_BYTE, false) => uint([F::Uint8, F::Uint8x2, F::Uint8x4, F::Uint8x4]),
            (SHORT, false) => int([F::Sint16, F::Sint16x2, F::Sint16x4, F::Sint16x4]),
            (UNSIGNED_SHORT, false) => uint([F::Uint16, F::Uint16x2, F::Uint16x4, F::Uint16x4]),
            (INT, false) => int([F::Sint32, F::Sint32x2, F::Sint32x3, F::Sint32x4]),
            (UNSIGNED_INT, false) => uint([F::Uint32, F::Uint32x2, F::Uint32x3, F::Uint32x4]),
            (UNSIGNED_INT_2_10_10_10_REV, true) => Some((F::Unorm10_10_10_2, InputKind::Float)),
            _ => None,
        }
    }

    /// What converted data has: four words of these.
    pub fn converted_kind(&self) -> InputKind {
        match (self.integer, self.ty) {
            (false, _) => InputKind::Float,
            (true, BYTE | SHORT | INT) => InputKind::Int,
            (true, _) => InputKind::Uint,
        }
    }

    fn convert(&self, element: &[u8]) -> [u32; 4] {
        let mut words = if self.integer {
            [0, 0, 0, 1]
        } else {
            Constant::default().words
        };
        if matches!(self.ty, INT_2_10_10_10_REV | UNSIGNED_INT_2_10_10_10_REV) {
            let packed = u32::from_le_bytes(element[..4].try_into().unwrap());
            for (at, word) in words.iter_mut().enumerate() {
                let bits = if at == 3 { 2 } else { 10 };
                let shifted = packed << (32 - bits - 10 * at as u32);
                let value = if self.ty == INT_2_10_10_10_REV {
                    let value = (shifted as i32 >> (32 - bits)) as f32;
                    let max = ((1 << (bits - 1)) - 1) as f32;
                    if self.normalized {
                        (value / max).max(-1.)
                    } else {
                        value
                    }
                } else {
                    let value = (shifted >> (32 - bits)) as f32;
                    let max = ((1 << bits) - 1) as f32;
                    if self.normalized { value / max } else { value }
                };
                *word = value.to_bits();
            }
            return words;
        }
        let number = |value: f64, max: f64| {
            let value = if self.normalized {
                (value / max).max(-1.)
            } else {
                value
            };
            (value as f32).to_bits()
        };
        let parts = element.chunks_exact(type_size(self.ty) as usize);
        for (word, bytes) in words.iter_mut().zip(parts) {
            let two = |bytes: &[u8]| [bytes[0], bytes[1]];
            let four = |bytes: &[u8]| [bytes[0], bytes[1], bytes[2], bytes[3]];
            let (int, max) = match self.ty {
                BYTE => (i64::from(bytes[0] as i8), f64::from(i8::MAX)),
                UNSIGNED_BYTE => (i64::from(bytes[0]), f64::from(u8::MAX)),
                SHORT => (i16::from_le_bytes(two(bytes)).into(), f64::from(i16::MAX)),
                UNSIGNED_SHORT => (u16::from_le_bytes(two(bytes)).into(), f64::from(u16::MAX)),
                INT => (i32::from_le_bytes(four(bytes)).into(), f64::from(i32::MAX)),
                UNSIGNED_INT => (u32::from_le_bytes(four(bytes)).into(), f64::from(u32::MAX)),
                HALF_FLOAT => {
                    *word = half::f16::from_le_bytes(two(bytes)).to_f32().to_bits();
                    continue;
                }
                FIXED => {
                    let value = i32::from_le_bytes(four(bytes));
                    *word = (value as f32 / 65536.).to_bits();
                    continue;
                }
                FLOAT => {
                    *word = u32::from_le_bytes(four(bytes));
                    continue;
                }
                _ => continue,
            };
            *word = if self.integer {
                int as u32
            } else {
                number(int as f64, max)
            };
        }
        words
    }

    /// Four words for each element, and each element `repeat` times. At most `limit` of them.
    pub fn converted(&self, gpu: &Gpu, bytes: &[u8], repeat: u32, limit: u64) -> Option<Converted> {
        let (size, step) = (self.element_size() as usize, self.step().max(1) as usize);
        let bytes = bytes.get(self.offset as usize..)?;
        let count = if bytes.len() < size {
            0
        } else {
            (bytes.len() - size) as u64 / step as u64 + 1
        };
        let repeated = count.saturating_mul(repeat.into()).min(limit);
        if repeated == 0 || repeated * 16 > MAX_CONVERTED {
            return None;
        }
        let elements = (0..repeated.div_ceil(repeat.into()) as usize)
            .map(|at| self.convert(&bytes[at * step..at * step + size]));
        let words: Vec<[u32; 4]> = elements
            .flat_map(|words| std::iter::repeat_n(words, repeat as usize))
            .take(repeated as usize)
            .collect();
        Some(Converted {
            buffer: filled(gpu, bytemuck::cast_slice(&words)),
            count: repeated,
        })
    }
}

/// What converted data was made for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Conversion {
    Vertices {
        layout: Layout,
        repeat: u32,
        limit: u64,
    },
    /// The mode, the type and which part.
    Indices {
        mode: u32,
        ty: u32,
        offset: u32,
        count: u32,
    },
}

#[derive(Clone)]
pub struct Converted {
    pub buffer: wgpu::Buffer,
    pub count: u64,
}

fn filled(gpu: &Gpu, data: &[u8]) -> wgpu::Buffer {
    use wgpu::util::DeviceExt;
    gpu.device
        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("converted"),
            contents: data,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::INDEX,
        })
}

/// Whether wgpu cannot draw this as it is.
pub fn needs_indices(mode: u32) -> bool {
    matches!(mode, TRIANGLE_FAN | LINE_LOOP)
}

/// Indices for modes that wgpu lacks: a list for fans, a strip for loops.
fn rearranged(mode: u32, indices: Vec<u32>) -> Vec<u32> {
    match (mode, indices.as_slice()) {
        (TRIANGLE_FAN, [first, rest @ ..]) => rest
            .windows(2)
            .flat_map(|pair| [*first, pair[0], pair[1]])
            .collect(),
        (TRIANGLE_FAN, []) => Vec::new(),
        (LINE_LOOP, [first, _, ..]) => {
            let first = *first;
            let mut indices = indices;
            indices.push(first);
            indices
        }
        _ => indices,
    }
}

/// Indices 0, 1, 2 and so on for a mode that wgpu lacks.
pub fn counted(gpu: &Gpu, mode: u32, count: u32) -> Option<Converted> {
    if u64::from(count) * 12 > MAX_CONVERTED {
        return None;
    }
    from_indices(gpu, rearranged(mode, (0..count).collect()))
}

/// 32-bit indices for a mode or type that wgpu lacks.
pub fn indices(gpu: &Gpu, mode: u32, ty: u32, bytes: &[u8]) -> Option<Converted> {
    let size = match ty {
        UNSIGNED_BYTE => 1,
        UNSIGNED_SHORT => 2,
        _ => 4,
    };
    // Some modes take three times as many.
    if (bytes.len() / size) as u64 * 12 > MAX_CONVERTED {
        return None;
    }
    let restart = |value: u32, max: u32| if value == max { u32::MAX } else { value };
    let indices: Vec<u32> = match ty {
        UNSIGNED_BYTE => bytes
            .iter()
            .map(|value| restart((*value).into(), u8::MAX.into()))
            .collect(),
        UNSIGNED_SHORT => bytes
            .chunks_exact(2)
            .map(|value| {
                restart(
                    u16::from_le_bytes([value[0], value[1]]).into(),
                    u16::MAX.into(),
                )
            })
            .collect(),
        _ => bytes
            .chunks_exact(4)
            .map(|value| u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
            .collect(),
    };
    if !needs_indices(mode) {
        return from_indices(gpu, indices);
    }
    // Each run between two restarts is a fan or loop of its own.
    let mut all = Vec::with_capacity(indices.len() * 3);
    for run in indices.split(|index| *index == u32::MAX) {
        all.extend(rearranged(mode, run.to_vec()));
        if mode == LINE_LOOP {
            all.push(u32::MAX);
        }
    }
    from_indices(gpu, all)
}

fn from_indices(gpu: &Gpu, indices: Vec<u32>) -> Option<Converted> {
    if indices.is_empty() || indices.len() as u64 * 4 > MAX_CONVERTED {
        return None;
    }
    Some(Converted {
        buffer: filled(gpu, bytemuck::cast_slice(&indices)),
        count: indices.len() as u64,
    })
}
