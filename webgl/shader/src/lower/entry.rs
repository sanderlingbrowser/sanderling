//! The entry points: what goes into and out of a stage.

use naga::{
    AddressSpace, ArraySize, BinaryOperator, Binding, BuiltIn, EntryPoint, Expression,
    FunctionArgument, FunctionResult, Handle, Interpolation, MathFunction, Module, Sampling,
    ShaderStage, Statement, StorageAccess, StructMember, TypeInner, UnaryOperator,
};

use super::body::Body;
use super::{Builder, Global};
use crate::ast::*;
use crate::link::{Leaf, Place, VaryingLocation, leaves};
use crate::program::*;
use crate::types::{Scalar, Type};

type Value = Handle<Expression>;

/// The binding in group 2 of the first vertex and the number of vertices.
const FEEDBACK_RANGE: u32 = 8;

const VEC4: Type = Type::Vector(Scalar::Float, 4);

/// The result of an entry point, as it comes together.
#[derive(Default)]
struct Outputs {
    members: Vec<StructMember>,
    values: Vec<Value>,
    size: u32,
}

pub fn vertex(program: &Program, variant: &VertexVariant) -> Result<Module, String> {
    let places = &program.interface.vertex;
    let mut builder = Builder::new(program, &program.vertex.0, places);
    let main = builder.functions()?;
    let ast = builder.ast;
    let mut body = Body::new(&mut builder, "main");
    for (id, global) in ast.used_globals() {
        match (global.storage, places.get(&id)) {
            (Storage::Attribute, Some(&Place::Attribute { location })) => {
                body.attribute(id, global.ty, location, &variant.inputs)?;
            }
            (Storage::Special(special @ (Special::VertexId | Special::InstanceId)), _) => {
                let index = body.input_index(special)?;
                let value = body.convert(index, Type::UINT, Scalar::Int);
                body.set_global(id, value)?;
            }
            _ => {}
        }
    }
    body.run_main(main)?;
    if variant.feedback && !program.feedback.is_empty() {
        body.write_feedback()?;
    }
    let mut outputs = Outputs::default();
    body.position(&mut outputs)?;
    let point_size = body.find_special(Special::PointSize);
    if variant.point_size {
        let value = match point_size {
            Some(id) => body.get_global(id)?,
            None => body.float(1.0),
        };
        body.output(
            &mut outputs,
            value,
            Type::FLOAT,
            Binding::BuiltIn(BuiltIn::PointSize),
        )?;
    }
    for (location, varying) in (0..).zip(&program.interface.varyings) {
        let mut parts = Vec::with_capacity(varying.parts.len());
        for part in &varying.parts {
            let pointer = body.leaf(part.vertex, &part.leaf)?;
            parts.push(body.load(pointer));
        }
        let ty = Type::sized(varying.scalar, varying.size);
        let value = match parts[..] {
            [whole] => whole,
            _ => body.compose(ty, parts)?,
        };
        body.output(&mut outputs, value, ty, varying_binding(varying, location))?;
    }
    finish(end(body, outputs), builder, ShaderStage::Vertex)
}

pub fn fragment(program: &Program, variant: &FragmentVariant) -> Result<Module, String> {
    let places = &program.interface.fragment;
    let mut builder = Builder::new(program, &program.fragment.0, places);
    let main = builder.functions()?;
    let ast = builder.ast;
    let mut body = Body::new(&mut builder, "main");
    for (id, global) in ast.used_globals() {
        let Storage::Special(special) = global.storage else {
            continue;
        };
        let value = match special {
            Special::FragCoord => body.input(VEC4, BuiltIn::Position { invariant: false })?,
            Special::FrontFacing => body.input(Type::BOOL, BuiltIn::FrontFacing)?,
            Special::PointCoord if variant.point_coord => {
                // Vulkan counts from the top of its picture, where our bottom is.
                let ty = Type::Vector(Scalar::Float, 2);
                let coordinate = body.input(ty, BuiltIn::PointCoord)?;
                let x = body.part(coordinate, 0);
                let y = body.part(coordinate, 1);
                let one = body.float(1.0);
                let y = body.binary(BinaryOperator::Subtract, one, y);
                body.compose(ty, vec![x, y])?
            }
            _ => continue,
        };
        body.set_global(id, value)?;
    }
    for (location, varying) in (0..).zip(&program.interface.varyings) {
        body.varying(varying, location)?;
    }
    body.run_main(main)?;
    let mut outputs = Outputs::default();
    for (id, global) in ast.used_globals() {
        if global.storage == Storage::Special(Special::FragDepth) {
            let value = body.get_global(id)?;
            // OpenGL limits this, and Vulkan leaves it open what happens beyond.
            let (zero, one) = (body.float(0.0), body.float(1.0));
            let value = body.math(MathFunction::Clamp, &[value, zero, one]);
            let binding = Binding::BuiltIn(BuiltIn::FragDepth);
            body.output(&mut outputs, value, Type::FLOAT, binding)?;
        }
        let Some(&Place::Output { location }) = places.get(&id) else {
            continue;
        };
        let broadcasts = ast.broadcasts && global.storage == Storage::Special(Special::FragColor);
        for (index, leaf) in (0..).zip(leaves(&ast.types, global.ty)) {
            let locations = if broadcasts {
                0..8
            } else {
                location + index..location + index + 1
            };
            for location in locations.filter(|&location| variant.outputs >> location & 1 != 0) {
                body.colour(&mut outputs, id, &leaf, location)?;
            }
        }
    }
    finish(end(body, outputs), builder, ShaderStage::Fragment)
}

/// Returns the outputs and ends the function.
fn end(mut body: Body, outputs: Outputs) -> naga::Function {
    if outputs.members.is_empty() {
        body.push(Statement::Return { value: None });
    } else {
        let inner = TypeInner::Struct {
            members: outputs.members,
            span: outputs.size.next_multiple_of(16),
        };
        let ty = body.builder.add_type(Some("Outputs".into()), inner);
        let value = body.add(Expression::Compose {
            ty,
            components: outputs.values,
        });
        body.push(Statement::Return { value: Some(value) });
        body.function.result = Some(FunctionResult { ty, binding: None });
    }
    body.function.body = body.block;
    body.function
}

fn finish(
    function: naga::Function,
    builder: Builder,
    stage: ShaderStage,
) -> Result<Module, String> {
    let mut module = builder.module;
    module.entry_points.push(EntryPoint {
        name: "main".into(),
        stage,
        early_depth_test: None,
        workgroup_size: [0; 3],
        workgroup_size_overrides: None,
        function,
        mesh_info: None,
        task_payload: None,
        incoming_ray_payload: None,
    });
    Ok(module)
}

fn location_binding(location: u32) -> Binding {
    Binding::Location {
        location,
        interpolation: None,
        sampling: None,
        blend_src: None,
        per_primitive: false,
    }
}

fn varying_binding(varying: &VaryingLocation, location: u32) -> Binding {
    let (interpolation, sampling) = match (varying.flat, varying.centroid) {
        // Of the vertices of a triangle, WebGL takes the last, which is up to the drawing code.
        (true, _) => (Interpolation::Flat, Sampling::First),
        (false, true) => (Interpolation::Perspective, Sampling::Centroid),
        (false, false) => (Interpolation::Perspective, Sampling::Center),
    };
    Binding::Location {
        location,
        interpolation: Some(interpolation),
        sampling: Some(sampling),
        blend_src: None,
        per_primitive: false,
    }
}

impl Body<'_, '_> {
    fn argument(&mut self, ty: Type, binding: Binding) -> Result<Value, String> {
        let ty = self.builder.ty(ty)?;
        let index = self.function.arguments.len() as u32;
        self.function.arguments.push(FunctionArgument {
            name: None,
            ty,
            binding: Some(binding),
        });
        Ok(self.add(Expression::FunctionArgument(index)))
    }

    fn input(&mut self, ty: Type, built_in: BuiltIn) -> Result<Value, String> {
        self.argument(ty, Binding::BuiltIn(built_in))
    }

    /// `gl_VertexID` or `gl_InstanceID` as `uint`. Asking twice gives the same.
    fn input_index(&mut self, special: Special) -> Result<Value, String> {
        let built_in = match special {
            Special::VertexId => BuiltIn::VertexIndex,
            _ => BuiltIn::InstanceIndex,
        };
        let binding = Some(Binding::BuiltIn(built_in));
        let known = self
            .function
            .arguments
            .iter()
            .position(|known| known.binding == binding);
        match known {
            Some(index) => Ok(self.add(Expression::FunctionArgument(index as u32))),
            None => self.input(Type::UINT, built_in),
        }
    }

    /// Whether the shader uses such a variable, and which it is.
    fn find_special(&self, special: Special) -> Option<GlobalId> {
        let mut globals = self.builder.ast.used_globals();
        globals
            .find(|(_, global)| global.storage == Storage::Special(special))
            .map(|(id, _)| id)
    }

    fn set_global(&mut self, id: GlobalId, value: Value) -> Result<(), String> {
        let variable = self.builder.variable(id)?;
        let pointer = self.global_variable(variable);
        self.push(Statement::Store { pointer, value });
        Ok(())
    }

    fn get_global(&mut self, id: GlobalId) -> Result<Value, String> {
        let variable = self.builder.variable(id)?;
        let pointer = self.global_variable(variable);
        Ok(self.load(pointer))
    }

    /// A pointer to one scalar or vector in a global.
    fn leaf(&mut self, id: GlobalId, leaf: &Leaf) -> Result<Value, String> {
        let variable = self.builder.variable(id)?;
        let mut pointer = self.global_variable(variable);
        for &index in &leaf.path {
            pointer = self.part(pointer, index);
        }
        Ok(pointer)
    }

    fn attribute(
        &mut self,
        id: GlobalId,
        ty: Type,
        location: u32,
        kinds: &[InputKind],
    ) -> Result<(), String> {
        for (index, leaf) in (0..).zip(leaves(&self.builder.ast.types, ty)) {
            let location = location + index;
            let kind = match kinds.get(location as usize).copied().unwrap_or_default() {
                InputKind::Float => Scalar::Float,
                InputKind::Int => Scalar::Int,
                InputKind::Uint => Scalar::Uint,
            };
            let input = leaf.ty.with_scalar(kind);
            let value = self.argument(input, location_binding(location))?;
            let value = self.convert(value, input, leaf.ty.scalar().unwrap_or(kind));
            let pointer = self.leaf(id, &leaf)?;
            self.push(Statement::Store { pointer, value });
        }
        Ok(())
    }

    /// Takes apart what arrives at one location.
    fn varying(&mut self, varying: &VaryingLocation, location: u32) -> Result<(), String> {
        let ty = Type::sized(varying.scalar, varying.size);
        let input = self.argument(ty, varying_binding(varying, location))?;
        let mut first = 0;
        for part in &varying.parts {
            let size = part.leaf.ty.components();
            let components = [0, 1, 2, 3].map(|index: u8| (first + index).min(varying.size - 1));
            let value = if size == varying.size {
                input
            } else {
                self.swizzle(input, Swizzle { size, components })
            };
            let pointer = self.leaf(part.fragment, &part.leaf)?;
            self.push(Statement::Store { pointer, value });
            first += size;
        }
        Ok(())
    }

    /// Gives the globals the values that are not constant, and calls the shader's own `main`.
    fn run_main(&mut self, main: Handle<naga::Function>) -> Result<(), String> {
        let ast = self.builder.ast;
        for (id, global) in ast.used_globals() {
            if let Some(init) = global.init
                && let Global::Variable(variable) = self.builder.global(id)?
                && self.builder.module.global_variables[variable]
                    .init
                    .is_none()
            {
                let value = self.value(init)?;
                self.set_global(id, value)?;
            }
        }
        self.push(Statement::Call {
            function: main,
            arguments: Vec::new(),
            result: None,
        });
        Ok(())
    }

    fn output(
        &mut self,
        outputs: &mut Outputs,
        value: Value,
        ty: Type,
        binding: Binding,
    ) -> Result<(), String> {
        let ty = self.builder.ty(ty)?;
        let member = StructMember {
            name: None,
            ty,
            binding: Some(binding),
            offset: outputs.size,
        };
        outputs.members.push(member);
        outputs.values.push(value);
        outputs.size += 16;
        Ok(())
    }

    /// Outputs `gl_Position` in the space of wgpu: with y upside down, so that the first row in
    /// memory is the bottom one as in OpenGL, and with a depth from 0 to w instead of from -w.
    fn position(&mut self, outputs: &mut Outputs) -> Result<(), String> {
        let special = self.find_special(Special::Position);
        let position = match special {
            Some(id) => self.get_global(id)?,
            None => self.zero(VEC4)?,
        };
        let [x, y, z, w] = [0, 1, 2, 3].map(|index| self.part(position, index));
        let y = self.add(Expression::Unary {
            op: UnaryOperator::Negate,
            expr: y,
        });
        let sum = self.binary(BinaryOperator::Add, z, w);
        let half = self.float(0.5);
        let z = self.binary(BinaryOperator::Multiply, sum, half);
        let position = self.compose(VEC4, vec![x, y, z, w])?;
        let invariant = special.is_some_and(|id| self.builder.ast.global(id).invariant);
        let binding = Binding::BuiltIn(BuiltIn::Position { invariant });
        self.output(outputs, position, VEC4, binding)
    }

    /// Outputs one colour. wgpu wants no fewer components than the attachment has.
    fn colour(
        &mut self,
        outputs: &mut Outputs,
        id: GlobalId,
        leaf: &Leaf,
        location: u32,
    ) -> Result<(), String> {
        let pointer = self.leaf(id, leaf)?;
        let mut value = self.load(pointer);
        let scalar = leaf.ty.scalar().ok_or("an output without numbers")?;
        let ty = Type::Vector(scalar, 4);
        let size = leaf.ty.components();
        if size < 4 {
            let mut parts = vec![value];
            for index in size..4 {
                parts.push(self.literal(Literal::Bool(index == 3).convert(scalar)));
            }
            value = self.compose(ty, parts)?;
        }
        self.output(outputs, value, ty, location_binding(location))
    }

    /// Writes the feedback varyings of this vertex, if there is room for them.
    fn write_feedback(&mut self) -> Result<(), String> {
        let program = self.builder.program;
        let range_type = self.builder.ty(Type::Vector(Scalar::Uint, 4))?;
        let binding = Some((2, FEEDBACK_RANGE));
        let range =
            self.builder
                .add_variable("range", AddressSpace::Uniform, binding, range_type, None);
        let range = self.global_variable(range);
        let range = self.load(range);
        let first = self.part(range, 0);
        let count = self.part(range, 1);
        let vertex = self.input_index(Special::VertexId)?;
        let instance = self.input_index(Special::InstanceId)?;
        let before = self.binary(BinaryOperator::Multiply, instance, count);
        let vertex = self.binary(BinaryOperator::Subtract, vertex, first);
        let vertex = self.binary(BinaryOperator::Add, before, vertex);
        for (buffer, &stride) in (0..).zip(&program.feedback_strides) {
            let pointer = self.feedback_buffer(buffer)?;
            let stride = self.uint(stride);
            let start = self.binary(BinaryOperator::Multiply, vertex, stride);
            let end = self.binary(BinaryOperator::Add, start, stride);
            let length = self.add(Expression::ArrayLength(pointer));
            let condition = self.binary(BinaryOperator::LessEqual, end, length);
            let (accept, ()) = self.collect(|body| {
                for (index, feedback) in program.feedback.iter().enumerate() {
                    if feedback.buffer == buffer {
                        body.write_words(index, feedback, pointer, start)?;
                    }
                }
                Ok(())
            })?;
            self.push(Statement::If {
                condition,
                accept,
                reject: naga::Block::new(),
            });
        }
        Ok(())
    }

    fn feedback_buffer(&mut self, buffer: u32) -> Result<Value, String> {
        let base = self.builder.ty(Type::UINT)?;
        let inner = TypeInner::Array {
            base,
            size: ArraySize::Dynamic,
            stride: 4,
        };
        let ty = self.builder.add_type(None, inner);
        let space = AddressSpace::Storage {
            access: StorageAccess::LOAD | StorageAccess::STORE,
        };
        let variable = self
            .builder
            .add_variable("feedback", space, Some((2, buffer)), ty, None);
        Ok(self.global_variable(variable))
    }

    fn write_words(
        &mut self,
        index: usize,
        feedback: &Feedback,
        buffer: Value,
        start: Value,
    ) -> Result<(), String> {
        let source = &self.builder.program.interface.feedback[index];
        let ast = self.builder.ast;
        let mut offset = feedback.offset;
        for leaf in leaves(&ast.types, ast.global(source.global).ty) {
            if source
                .element
                .is_some_and(|element| leaf.path.first() != Some(&element))
            {
                continue;
            }
            let pointer = self.leaf(source.global, &leaf)?;
            let value = self.load(pointer);
            let words = self.bitcast(value, leaf.ty.with_scalar(Scalar::Uint));
            for component in 0..leaf.ty.components() {
                let value = if leaf.ty.is_vector() {
                    self.part(words, component.into())
                } else {
                    words
                };
                let distance = self.uint(offset);
                let index = self.binary(BinaryOperator::Add, start, distance);
                let pointer = self.add(Expression::Access {
                    base: buffer,
                    index,
                });
                self.push(Statement::Store { pointer, value });
                offset += 1;
            }
        }
        Ok(())
    }
}
