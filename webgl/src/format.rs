//! How the picture formats of OpenGL are stored on the graphics card.

use glow::*;
use wgpu::{ComponentSwizzle as C, TextureFormat as F};

use crate::gpu::Gpu;

/// Formats that glow has no names for.
pub const ALPHA8: u32 = 0x803C;
pub const LUMINANCE8: u32 = 0x8040;
pub const LUMINANCE8_ALPHA8: u32 = 0x8045;
pub const ALPHA32F: u32 = 0x8816;
pub const LUMINANCE32F: u32 = 0x8818;
pub const LUMINANCE_ALPHA32F: u32 = 0x8819;
pub const ALPHA16F: u32 = 0x881C;
pub const LUMINANCE16F: u32 = 0x881E;
pub const LUMINANCE_ALPHA16F: u32 = 0x881F;
pub const HALF_FLOAT_OES: u32 = 0x8D61;
const SRGB_EXT: u32 = 0x8C40;
const SRGB_ALPHA_EXT: u32 = 0x8C42;
const ETC1_RGB8: u32 = 0x8D64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Float,
    Int,
    Uint,
    Depth,
    DepthStencil,
    Stencil,
}

/// Where the stored channels come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Store {
    /// As they are.
    Rgba,
    /// Alpha is always one in memory, so that blending and copies see what GL prescribes.
    Rgb,
    Luminance,
    Alpha,
    LuminanceAlpha,
    /// The same three without swizzled views: spread over red, green, blue and alpha.
    WideLuminance,
    WideAlpha,
    WideLuminanceAlpha,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format {
    /// The sized internal format.
    pub gl: u32,
    pub wgpu: F,
    /// For views that shaders sample. Attachments never have one.
    pub swizzle: wgpu::TextureComponentSwizzle,
    /// What drawing may write. Combine it with glColorMask. Clears must write alpha one if it
    /// lacks alpha.
    pub color_mask: wgpu::ColorWrites,
    pub kind: Kind,
    pub store: Store,
    /// Whether GL allows it as an attachment, with the extensions of WebGL.
    pub renderable: bool,
    pub filterable: bool,
    /// Red, green, blue, alpha, depth, stencil, for getters.
    pub bits: [u8; 6],
}

const fn swizzle(r: C, g: C, b: C, a: C) -> wgpu::TextureComponentSwizzle {
    wgpu::TextureComponentSwizzle { r, g, b, a }
}

/// The sized format for what the page passed to glTexImage.
pub fn sized(internal: u32, ty: u32) -> u32 {
    let half = ty == HALF_FLOAT || ty == HALF_FLOAT_OES;
    let pick = |byte, half_float, float| match ty {
        FLOAT => float,
        _ if half => half_float,
        _ => byte,
    };
    match internal {
        RGBA => match ty {
            UNSIGNED_SHORT_4_4_4_4 => RGBA4,
            UNSIGNED_SHORT_5_5_5_1 => RGB5_A1,
            UNSIGNED_INT_2_10_10_10_REV => RGB10_A2,
            _ => pick(RGBA8, RGBA16F, RGBA32F),
        },
        BGRA => RGBA8,
        RGB => match ty {
            UNSIGNED_SHORT_5_6_5 => RGB565,
            UNSIGNED_INT_10F_11F_11F_REV => R11F_G11F_B10F,
            _ => pick(RGB8, RGB16F, RGB32F),
        },
        RED => pick(R8, R16F, R32F),
        RG => pick(RG8, RG16F, RG32F),
        LUMINANCE => pick(LUMINANCE8, LUMINANCE16F, LUMINANCE32F),
        ALPHA => pick(ALPHA8, ALPHA16F, ALPHA32F),
        LUMINANCE_ALPHA => pick(LUMINANCE8_ALPHA8, LUMINANCE_ALPHA16F, LUMINANCE_ALPHA32F),
        SRGB_EXT => SRGB8,
        SRGB_ALPHA_EXT => SRGB8_ALPHA8,
        DEPTH_COMPONENT => match ty {
            UNSIGNED_SHORT => DEPTH_COMPONENT16,
            FLOAT => DEPTH_COMPONENT32F,
            _ => DEPTH_COMPONENT24,
        },
        DEPTH_STENCIL if ty == FLOAT_32_UNSIGNED_INT_24_8_REV => DEPTH32F_STENCIL8,
        DEPTH_STENCIL => DEPTH24_STENCIL8,
        _ => internal,
    }
}

/// Whether glTexImage got a format without sizes.
pub fn is_unsized(internal: u32) -> bool {
    matches!(
        internal,
        RGBA | BGRA
            | RGB
            | RED
            | RG
            | LUMINANCE
            | ALPHA
            | LUMINANCE_ALPHA
            | SRGB_EXT
            | SRGB_ALPHA_EXT
            | DEPTH_COMPONENT
            | DEPTH_STENCIL
    )
}

fn compressed(gl: u32) -> Option<(F, bool)> {
    use wgpu::{AstcBlock as B, AstcChannel};
    // The format, and whether alpha has to read as one.
    Some(match gl {
        COMPRESSED_RGB_S3TC_DXT1_EXT => (F::Bc1RgbaUnorm, true),
        COMPRESSED_RGBA_S3TC_DXT1_EXT => (F::Bc1RgbaUnorm, false),
        COMPRESSED_RGBA_S3TC_DXT3_EXT => (F::Bc2RgbaUnorm, false),
        COMPRESSED_RGBA_S3TC_DXT5_EXT => (F::Bc3RgbaUnorm, false),
        COMPRESSED_SRGB_S3TC_DXT1_EXT => (F::Bc1RgbaUnormSrgb, true),
        COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT => (F::Bc1RgbaUnormSrgb, false),
        COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT => (F::Bc2RgbaUnormSrgb, false),
        COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT => (F::Bc3RgbaUnormSrgb, false),
        COMPRESSED_RED_RGTC1 => (F::Bc4RUnorm, false),
        COMPRESSED_SIGNED_RED_RGTC1 => (F::Bc4RSnorm, false),
        COMPRESSED_RG_RGTC2 => (F::Bc5RgUnorm, false),
        COMPRESSED_SIGNED_RG_RGTC2 => (F::Bc5RgSnorm, false),
        COMPRESSED_RGBA_BPTC_UNORM => (F::Bc7RgbaUnorm, false),
        COMPRESSED_SRGB_ALPHA_BPTC_UNORM => (F::Bc7RgbaUnormSrgb, false),
        COMPRESSED_RGB_BPTC_SIGNED_FLOAT => (F::Bc6hRgbFloat, false),
        COMPRESSED_RGB_BPTC_UNSIGNED_FLOAT => (F::Bc6hRgbUfloat, false),
        ETC1_RGB8 | COMPRESSED_RGB8_ETC2 => (F::Etc2Rgb8Unorm, false),
        COMPRESSED_SRGB8_ETC2 => (F::Etc2Rgb8UnormSrgb, false),
        COMPRESSED_RGB8_PUNCHTHROUGH_ALPHA1_ETC2 => (F::Etc2Rgb8A1Unorm, false),
        COMPRESSED_SRGB8_PUNCHTHROUGH_ALPHA1_ETC2 => (F::Etc2Rgb8A1UnormSrgb, false),
        COMPRESSED_RGBA8_ETC2_EAC => (F::Etc2Rgba8Unorm, false),
        COMPRESSED_SRGB8_ALPHA8_ETC2_EAC => (F::Etc2Rgba8UnormSrgb, false),
        COMPRESSED_R11_EAC => (F::EacR11Unorm, false),
        COMPRESSED_SIGNED_R11_EAC => (F::EacR11Snorm, false),
        COMPRESSED_RG11_EAC => (F::EacRg11Unorm, false),
        COMPRESSED_SIGNED_RG11_EAC => (F::EacRg11Snorm, false),
        0x93B0..=0x93BD | 0x93D0..=0x93DD => {
            let block = [
                B::B4x4,
                B::B5x4,
                B::B5x5,
                B::B6x5,
                B::B6x6,
                B::B8x5,
                B::B8x6,
                B::B8x8,
                B::B10x5,
                B::B10x6,
                B::B10x8,
                B::B10x10,
                B::B12x10,
                B::B12x12,
            ][(gl & 0xF) as usize];
            let channel = if gl & 0x20 == 0 {
                AstcChannel::UnormSrgb
            } else {
                AstcChannel::Unorm
            };
            // 0x93Bx is linear and 0x93Dx is sRGB; bit 5 is set in the first and not the second.
            (F::Astc { block, channel }, false)
        }
        _ => return None,
    })
}

impl Format {
    /// How a sized internal format is stored. None if the graphics card or we do not know it.
    pub fn new(gl: u32, gpu: &Gpu) -> Option<Self> {
        use Kind::*;
        let norm16 = gpu
            .features
            .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM);
        if let Some((format, opaque)) = compressed(gl) {
            return gpu
                .features
                .contains(format.required_features())
                .then_some(Self {
                    gl,
                    wgpu: format,
                    swizzle: if opaque && can_swizzle(gpu) {
                        swizzle(C::R, C::G, C::B, C::One)
                    } else {
                        Default::default()
                    },
                    color_mask: wgpu::ColorWrites::ALL,
                    kind: Float,
                    store: Store::Rgba,
                    renderable: false,
                    filterable: true,
                    bits: [0; 6],
                });
        }
        // Storage, kind, how the channels are stored, whether GL can draw to it, bits.
        type Row = (F, Kind, Store, bool, [u8; 6]);
        const fn color(format: F, kind: Kind, r: u8, g: u8, b: u8, a: u8) -> Row {
            let store = if b != 0 && a == 0 {
                Store::Rgb
            } else {
                Store::Rgba
            };
            (format, kind, store, true, [r, g, b, a, 0, 0])
        }
        const fn still(row: Row) -> Row {
            (row.0, row.1, row.2, false, row.4)
        }
        const fn depth(format: F, kind: Kind, depth: u8, stencil: u8) -> Row {
            (
                format,
                kind,
                Store::Rgba,
                true,
                [0, 0, 0, 0, depth, stencil],
            )
        }
        let narrow = can_swizzle(gpu);
        let luminance = |one: F, two: F, four: F, bits: u8| -> Row {
            let (format, store, channels) = match gl {
                LUMINANCE8 | LUMINANCE16F | LUMINANCE32F if narrow => {
                    (one, Store::Luminance, [bits, bits, bits, 0, 0, 0])
                }
                LUMINANCE8 | LUMINANCE16F | LUMINANCE32F => {
                    (four, Store::WideLuminance, [bits, bits, bits, 0, 0, 0])
                }
                ALPHA8 | ALPHA16F | ALPHA32F if narrow => {
                    (one, Store::Alpha, [0, 0, 0, bits, 0, 0])
                }
                ALPHA8 | ALPHA16F | ALPHA32F => (four, Store::WideAlpha, [0, 0, 0, bits, 0, 0]),
                _ if narrow => (two, Store::LuminanceAlpha, [bits, bits, bits, bits, 0, 0]),
                _ => (
                    four,
                    Store::WideLuminanceAlpha,
                    [bits, bits, bits, bits, 0, 0],
                ),
            };
            (format, Float, store, false, channels)
        };
        let row = match gl {
            RGBA8 => color(F::Rgba8Unorm, Float, 8, 8, 8, 8),
            RGB8 => color(F::Rgba8Unorm, Float, 8, 8, 8, 0),
            RGB565 => color(F::Rgba8Unorm, Float, 5, 6, 5, 0),
            RGBA4 => color(F::Rgba8Unorm, Float, 4, 4, 4, 4),
            RGB5_A1 => color(F::Rgba8Unorm, Float, 5, 5, 5, 1),
            SRGB8_ALPHA8 => color(F::Rgba8UnormSrgb, Float, 8, 8, 8, 8),
            SRGB8 => still(color(F::Rgba8UnormSrgb, Float, 8, 8, 8, 0)),
            R8 => color(F::R8Unorm, Float, 8, 0, 0, 0),
            RG8 => color(F::Rg8Unorm, Float, 8, 8, 0, 0),
            RGB10_A2 => color(F::Rgb10a2Unorm, Float, 10, 10, 10, 2),
            RGB10_A2UI => color(F::Rgb10a2Uint, Uint, 10, 10, 10, 2),
            R8_SNORM => still(color(F::R8Snorm, Float, 8, 0, 0, 0)),
            RG8_SNORM => still(color(F::Rg8Snorm, Float, 8, 8, 0, 0)),
            RGB8_SNORM => still(color(F::Rgba8Snorm, Float, 8, 8, 8, 0)),
            RGBA8_SNORM => still(color(F::Rgba8Snorm, Float, 8, 8, 8, 8)),
            R16F => color(F::R16Float, Float, 16, 0, 0, 0),
            RG16F => color(F::Rg16Float, Float, 16, 16, 0, 0),
            RGB16F => color(F::Rgba16Float, Float, 16, 16, 16, 0),
            RGBA16F => color(F::Rgba16Float, Float, 16, 16, 16, 16),
            R32F => color(F::R32Float, Float, 32, 0, 0, 0),
            RG32F => color(F::Rg32Float, Float, 32, 32, 0, 0),
            RGB32F => still(color(F::Rgba32Float, Float, 32, 32, 32, 0)),
            RGBA32F => color(F::Rgba32Float, Float, 32, 32, 32, 32),
            R11F_G11F_B10F => (
                F::Rg11b10Ufloat,
                Float,
                Store::Rgba,
                gpu.features
                    .contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE),
                [11, 11, 10, 0, 0, 0],
            ),
            RGB9_E5 => (
                F::Rgb9e5Ufloat,
                Float,
                Store::Rgba,
                false,
                [9, 9, 9, 0, 0, 0],
            ),
            R8UI => color(F::R8Uint, Uint, 8, 0, 0, 0),
            RG8UI => color(F::Rg8Uint, Uint, 8, 8, 0, 0),
            RGB8UI => still(color(F::Rgba8Uint, Uint, 8, 8, 8, 0)),
            RGBA8UI => color(F::Rgba8Uint, Uint, 8, 8, 8, 8),
            R8I => color(F::R8Sint, Int, 8, 0, 0, 0),
            RG8I => color(F::Rg8Sint, Int, 8, 8, 0, 0),
            RGB8I => still(color(F::Rgba8Sint, Int, 8, 8, 8, 0)),
            RGBA8I => color(F::Rgba8Sint, Int, 8, 8, 8, 8),
            R16UI => color(F::R16Uint, Uint, 16, 0, 0, 0),
            RG16UI => color(F::Rg16Uint, Uint, 16, 16, 0, 0),
            RGB16UI => still(color(F::Rgba16Uint, Uint, 16, 16, 16, 0)),
            RGBA16UI => color(F::Rgba16Uint, Uint, 16, 16, 16, 16),
            R16I => color(F::R16Sint, Int, 16, 0, 0, 0),
            RG16I => color(F::Rg16Sint, Int, 16, 16, 0, 0),
            RGB16I => still(color(F::Rgba16Sint, Int, 16, 16, 16, 0)),
            RGBA16I => color(F::Rgba16Sint, Int, 16, 16, 16, 16),
            R32UI => color(F::R32Uint, Uint, 32, 0, 0, 0),
            RG32UI => color(F::Rg32Uint, Uint, 32, 32, 0, 0),
            RGB32UI => still(color(F::Rgba32Uint, Uint, 32, 32, 32, 0)),
            RGBA32UI => color(F::Rgba32Uint, Uint, 32, 32, 32, 32),
            R32I => color(F::R32Sint, Int, 32, 0, 0, 0),
            RG32I => color(F::Rg32Sint, Int, 32, 32, 0, 0),
            RGB32I => still(color(F::Rgba32Sint, Int, 32, 32, 32, 0)),
            RGBA32I => color(F::Rgba32Sint, Int, 32, 32, 32, 32),
            R16 if norm16 => color(F::R16Unorm, Float, 16, 0, 0, 0),
            RG16 if norm16 => color(F::Rg16Unorm, Float, 16, 16, 0, 0),
            RGB16 if norm16 => still(color(F::Rgba16Unorm, Float, 16, 16, 16, 0)),
            RGBA16 if norm16 => color(F::Rgba16Unorm, Float, 16, 16, 16, 16),
            R16_SNORM if norm16 => still(color(F::R16Snorm, Float, 16, 0, 0, 0)),
            RG16_SNORM if norm16 => still(color(F::Rg16Snorm, Float, 16, 16, 0, 0)),
            RGB16_SNORM if norm16 => still(color(F::Rgba16Snorm, Float, 16, 16, 16, 0)),
            RGBA16_SNORM if norm16 => still(color(F::Rgba16Snorm, Float, 16, 16, 16, 16)),
            LUMINANCE8 | ALPHA8 | LUMINANCE8_ALPHA8 => {
                luminance(F::R8Unorm, F::Rg8Unorm, F::Rgba8Unorm, 8)
            }
            LUMINANCE16F | ALPHA16F | LUMINANCE_ALPHA16F => {
                luminance(F::R16Float, F::Rg16Float, F::Rgba16Float, 16)
            }
            LUMINANCE32F | ALPHA32F | LUMINANCE_ALPHA32F => {
                luminance(F::R32Float, F::Rg32Float, F::Rgba32Float, 32)
            }
            DEPTH_COMPONENT16 => depth(F::Depth16Unorm, Depth, 16, 0),
            DEPTH_COMPONENT24 | DEPTH_COMPONENT32 => depth(F::Depth24Plus, Depth, 24, 0),
            DEPTH_COMPONENT32F => depth(F::Depth32Float, Depth, 32, 0),
            DEPTH_STENCIL | DEPTH24_STENCIL8 => depth(F::Depth24PlusStencil8, DepthStencil, 24, 8),
            DEPTH32F_STENCIL8 if gpu.features.contains(wgpu::Features::DEPTH32FLOAT_STENCIL8) => {
                depth(F::Depth32FloatStencil8, DepthStencil, 32, 8)
            }
            STENCIL_INDEX8 => depth(F::Stencil8, Stencil, 0, 8),
            _ => return None,
        };
        let (format, kind, store, renderable, bits) = row;
        let view = match store {
            Store::Rgb if narrow => swizzle(C::R, C::G, C::B, C::One),
            Store::Luminance => swizzle(C::R, C::R, C::R, C::One),
            Store::Alpha => swizzle(C::Zero, C::Zero, C::Zero, C::R),
            Store::LuminanceAlpha => swizzle(C::R, C::R, C::R, C::G),
            _ => Default::default(),
        };
        let float32 = matches!(format, F::R32Float | F::Rg32Float | F::Rgba32Float);
        Some(Self {
            gl,
            wgpu: format,
            swizzle: view,
            color_mask: if store == Store::Rgb {
                wgpu::ColorWrites::COLOR
            } else {
                wgpu::ColorWrites::ALL
            },
            kind,
            store,
            renderable,
            filterable: kind == Float
                && (!float32 || gpu.features.contains(wgpu::Features::FLOAT32_FILTERABLE)),
            bits,
        })
    }

    pub fn is_compressed(&self) -> bool {
        self.wgpu.is_compressed()
    }

    pub fn is_depth_or_stencil(&self) -> bool {
        self.wgpu.is_depth_stencil_format()
    }

    /// How shaders see it.
    pub fn sample_type(&self) -> wgpu::TextureSampleType {
        match self.kind {
            Kind::Float => wgpu::TextureSampleType::Float {
                filterable: self.filterable,
            },
            Kind::Int => wgpu::TextureSampleType::Sint,
            Kind::Uint | Kind::Stencil => wgpu::TextureSampleType::Uint,
            Kind::Depth | Kind::DepthStencil => wgpu::TextureSampleType::Depth,
        }
    }

    pub fn features(&self, gpu: &Gpu) -> wgpu::TextureFormatFeatures {
        if gpu
            .features
            .contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
        {
            gpu.adapter.get_texture_format_features(self.wgpu)
        } else {
            self.wgpu.guaranteed_format_features(gpu.features)
        }
    }

    /// The numbers of samples that multisampled renderbuffers can have, largest first, without 1.
    /// Integer formats have none, as in WebGL.
    pub fn samples(&self, gpu: &Gpu) -> Vec<u32> {
        if !self.renderable || matches!(self.kind, Kind::Int | Kind::Uint) {
            return Vec::new();
        }
        let flags = self.features(gpu).flags;
        [16, 8, 4, 2]
            .into_iter()
            .filter(|count| flags.sample_count_supported(*count))
            .collect()
    }
}

fn can_swizzle(gpu: &Gpu) -> bool {
    gpu.features
        .contains(wgpu::Features::TEXTURE_COMPONENT_SWIZZLE)
}
