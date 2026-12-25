//! The types of GLSL, and how the std140 layout places them in a buffer.

use std::collections::HashMap;

/// No variable of a page needs more, and it keeps every sum of sizes far from overflowing.
pub const LARGEST_TYPE: u64 = 16 << 20;
/// The most samplers in a type. They take no bytes, so the limit above does not count them.
const MOST_SAMPLERS: u32 = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scalar {
    Float,
    Int,
    Uint,
    Bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dimension {
    D2,
    D3,
    Cube,
    D2Array,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SamplerType {
    pub dimension: Dimension,
    pub scalar: Scalar,
    pub shadow: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    Void,
    Scalar(Scalar),
    Vector(Scalar, u8),
    Matrix {
        columns: u8,
        rows: u8,
    },
    Sampler(SamplerType),
    /// An index into the structs of [`Types`].
    Struct(u32),
    /// An index into the arrays of [`Types`].
    Array(u32),
}

impl Type {
    pub const BOOL: Type = Type::Scalar(Scalar::Bool);
    pub const INT: Type = Type::Scalar(Scalar::Int);
    pub const UINT: Type = Type::Scalar(Scalar::Uint);
    pub const FLOAT: Type = Type::Scalar(Scalar::Float);

    /// A vector, or a scalar if `size` is 1.
    pub fn sized(scalar: Scalar, size: u8) -> Type {
        if size == 1 {
            Type::Scalar(scalar)
        } else {
            Type::Vector(scalar, size)
        }
    }

    /// The scalar that a scalar, vector or matrix consists of.
    pub fn scalar(self) -> Option<Scalar> {
        match self {
            Type::Scalar(scalar) | Type::Vector(scalar, _) => Some(scalar),
            Type::Matrix { .. } => Some(Scalar::Float),
            _ => None,
        }
    }

    /// The same shape with another scalar.
    pub fn with_scalar(self, scalar: Scalar) -> Type {
        Type::sized(scalar, self.components())
    }

    /// The number of scalars in a scalar, vector or matrix, and 1 for all else.
    pub fn components(self) -> u8 {
        match self {
            Type::Vector(_, size) => size,
            Type::Matrix { columns, rows } => columns * rows,
            _ => 1,
        }
    }

    pub fn is_vector(self) -> bool {
        matches!(self, Type::Vector(..))
    }

    pub fn is_matrix(self) -> bool {
        matches!(self, Type::Matrix { .. })
    }

    /// Finds the type that a word of the language stands for.
    pub fn from_name(name: &str) -> Option<Type> {
        let sized = |digit: &[u8]| match digit {
            [size @ b'2'..=b'4'] => Some(size - b'0'),
            _ => None,
        };
        Some(match name {
            "void" => Type::Void,
            "float" => Type::FLOAT,
            "int" => Type::INT,
            "uint" => Type::UINT,
            "bool" => Type::BOOL,
            _ => {
                let bytes = name.as_bytes();
                if let Some(digit) = bytes.strip_prefix(b"vec") {
                    Type::Vector(Scalar::Float, sized(digit)?)
                } else if let Some(digit) = bytes.strip_prefix(b"ivec") {
                    Type::Vector(Scalar::Int, sized(digit)?)
                } else if let Some(digit) = bytes.strip_prefix(b"uvec") {
                    Type::Vector(Scalar::Uint, sized(digit)?)
                } else if let Some(digit) = bytes.strip_prefix(b"bvec") {
                    Type::Vector(Scalar::Bool, sized(digit)?)
                } else if let Some(size) = bytes.strip_prefix(b"mat") {
                    let (columns, rows) = match size {
                        [columns, b'x', rows] => (sized(&[*columns])?, sized(&[*rows])?),
                        _ => (sized(size)?, sized(size)?),
                    };
                    Type::Matrix { columns, rows }
                } else {
                    Type::Sampler(SamplerType::from_name(name)?)
                }
            }
        })
    }
}

impl SamplerType {
    fn from_name(name: &str) -> Option<SamplerType> {
        let (scalar, rest) = if let Some(rest) = name.strip_prefix("sampler") {
            (Scalar::Float, rest)
        } else if let Some(rest) = name.strip_prefix("isampler") {
            (Scalar::Int, rest)
        } else {
            (Scalar::Uint, name.strip_prefix("usampler")?)
        };
        let (rest, shadow) = match rest.strip_suffix("Shadow") {
            Some(rest) => (rest, true),
            None => (rest, false),
        };
        let dimension = match rest {
            "2D" => Dimension::D2,
            "3D" if !shadow => Dimension::D3,
            "Cube" => Dimension::Cube,
            "2DArray" => Dimension::D2Array,
            _ => return None,
        };
        (!shadow || scalar == Scalar::Float).then_some(SamplerType {
            dimension,
            scalar,
            shadow,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precision {
    /// None was given, which the default of the type decides.
    Default,
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    pub ty: Type,
    /// How a uniform block lays out the matrices in this field.
    pub row_major: bool,
    /// Its place among the fields that hold data, if it does and is not just samplers.
    pub member: Option<u32>,
    /// Where its first sampler is among those of the struct.
    pub first_sampler: u32,
    /// Its std140 offsets, for column-major and row-major matrices.
    offsets: [u32; 2],
}

#[derive(Clone, Debug)]
pub struct Struct {
    pub name: String,
    pub fields: Vec<Field>,
    pub samplers: u32,
    /// Its std140 sizes, for column-major and row-major matrices.
    sizes: [u32; 2],
}

impl Struct {
    /// Whether it holds anything apart from samplers.
    pub fn has_data(&self) -> bool {
        self.fields.iter().any(|field| field.member.is_some())
    }
}

/// How std140 lays out a type.
#[derive(Clone, Copy, Debug, Default)]
pub struct Layout {
    pub size: u32,
    pub align: u32,
    /// From one element of an array to the next.
    pub array_stride: u32,
    /// From one column of a matrix to the next, or from one row if it is row-major.
    pub matrix_stride: u32,
}

/// The structs and arrays of one shader.
#[derive(Clone, Debug, Default)]
pub struct Types {
    structs: Vec<Struct>,
    arrays: Vec<(Type, u32)>,
    array_indices: HashMap<(Type, u32), u32>,
}

impl Types {
    pub fn structure(&self, index: u32) -> &Struct {
        &self.structs[index as usize]
    }

    /// The type of an array's elements and their number.
    pub fn array(&self, index: u32) -> (Type, u32) {
        self.arrays[index as usize]
    }

    pub fn add_array(&mut self, element: Type, length: u32) -> Result<Type, String> {
        if length == 0 || element == Type::Void {
            return Err("an array without elements".into());
        }
        let element_size = u64::from(self.layout(element, false).size.max(4))
            .max(u64::from(self.layout(element, true).size));
        if element_size.next_multiple_of(16) * u64::from(length) > LARGEST_TYPE {
            return Err("an array is too large".into());
        }
        if self.sampler_count(element).saturating_mul(length) > MOST_SAMPLERS {
            return Err("an array has too many samplers".into());
        }
        let next = self.arrays.len() as u32;
        let index = *self.array_indices.entry((element, length)).or_insert(next);
        if index == next {
            self.arrays.push((element, length));
        }
        Ok(Type::Array(index))
    }

    /// Adds a struct whose fields are given as name, type and row-major.
    pub fn add_struct(
        &mut self,
        name: &str,
        fields: &[(&str, Type, bool)],
    ) -> Result<Type, String> {
        let mut sizes = [0; 2];
        let mut samplers = 0;
        let mut members = 0;
        let mut laid_out = Vec::with_capacity(fields.len());
        for &(name, ty, row_major) in fields {
            let mut offsets = [0; 2];
            for (order, size) in sizes.iter_mut().enumerate() {
                let layout = self.layout(ty, row_major || order == 1);
                offsets[order] = u32::next_multiple_of(*size, layout.align);
                *size = offsets[order] + layout.size;
            }
            if u64::from(sizes[0].max(sizes[1])) > LARGEST_TYPE {
                return Err("a struct is too large".into());
            }
            let member = self.has_data(ty).then(|| {
                members += 1;
                members - 1
            });
            laid_out.push(Field {
                name: name.into(),
                ty,
                row_major,
                member,
                first_sampler: samplers,
                offsets,
            });
            samplers += self.sampler_count(ty);
            if samplers > MOST_SAMPLERS {
                return Err("a struct has too many samplers".into());
            }
        }
        if laid_out.is_empty() {
            return Err("a struct without fields".into());
        }
        self.structs.push(Struct {
            name: name.into(),
            fields: laid_out,
            samplers,
            sizes: sizes.map(|size| size.next_multiple_of(16)),
        });
        Ok(Type::Struct(self.structs.len() as u32 - 1))
    }

    /// Whether values of a type hold anything apart from samplers.
    pub fn has_data(&self, ty: Type) -> bool {
        match ty {
            Type::Void | Type::Sampler(_) => false,
            Type::Struct(index) => self.structure(index).has_data(),
            Type::Array(index) => self.has_data(self.array(index).0),
            _ => true,
        }
    }

    pub fn sampler_count(&self, ty: Type) -> u32 {
        match ty {
            Type::Sampler(_) => 1,
            Type::Struct(index) => self.structure(index).samplers,
            Type::Array(index) => {
                let (element, length) = self.array(index);
                self.sampler_count(element).saturating_mul(length)
            }
            _ => 0,
        }
    }

    pub fn layout(&self, ty: Type, row_major: bool) -> Layout {
        let plain = |size, align| Layout {
            size,
            align,
            ..Layout::default()
        };
        match ty {
            Type::Void | Type::Sampler(_) => plain(0, 1),
            Type::Scalar(_) => plain(4, 4),
            Type::Vector(_, 2) => plain(8, 8),
            Type::Vector(_, size) => plain(u32::from(size) * 4, 16),
            Type::Matrix { columns, rows } => Layout {
                size: 16 * u32::from(if row_major { rows } else { columns }),
                align: 16,
                array_stride: 0,
                matrix_stride: 16,
            },
            Type::Struct(index) => {
                let structure = self.structure(index);
                let align = if structure.has_data() { 16 } else { 1 };
                plain(structure.sizes[usize::from(row_major)], align)
            }
            Type::Array(index) => {
                let (element, length) = self.array(index);
                let inner = self.layout(element, row_major);
                let array_stride = inner.size.next_multiple_of(16);
                Layout {
                    size: array_stride * length,
                    align: inner.align.max(if array_stride > 0 { 16 } else { 1 }),
                    array_stride,
                    matrix_stride: inner.matrix_stride,
                }
            }
        }
    }

    /// Where std140 puts a field of a struct.
    pub fn field_offset(&self, field: &Field, row_major: bool) -> u32 {
        field.offsets[usize::from(row_major)]
    }

    /// Whether a type is the same as one of another shader, which must agree on all names too.
    pub fn same(&self, ty: Type, others: &Types, other: Type) -> bool {
        match (ty, other) {
            (Type::Array(a), Type::Array(b)) => {
                let ((a, a_length), (b, b_length)) = (self.array(a), others.array(b));
                a_length == b_length && self.same(a, others, b)
            }
            (Type::Struct(a), Type::Struct(b)) => {
                let (a, b) = (self.structure(a), others.structure(b));
                a.name == b.name
                    && a.fields.len() == b.fields.len()
                    && a.fields.iter().zip(&b.fields).all(|(a, b)| {
                        a.name == b.name
                            && a.row_major == b.row_major
                            && self.same(a.ty, others, b.ty)
                    })
            }
            _ => ty == other,
        }
    }
}
