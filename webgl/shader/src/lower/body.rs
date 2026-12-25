//! A function while it is being built.

use naga::{
    AddressSpace, Block, Expression, FastHashMap, FunctionArgument, FunctionResult, GlobalVariable,
    Handle, LocalVariable, Span, Statement, SwizzleComponent, TypeInner,
};

use super::{Builder, naga_literal, naga_size};
use crate::ast::*;
use crate::types::{Scalar, Type};

/// What stands for a local.
#[derive(Clone, Copy)]
pub(super) enum Local {
    /// Nothing yet, or it has only samplers.
    None,
    /// It never changes, so it needs no memory.
    Value(Handle<Expression>),
    Pointer(Handle<Expression>),
}

pub(super) struct Body<'b, 'a> {
    pub builder: &'b mut Builder<'a>,
    pub function: naga::Function,
    /// The statements so far in the innermost block.
    pub block: Block,
    /// The expressions before this one are part of a statement.
    emitted: usize,
    literals: FastHashMap<(Scalar, u32), Handle<Expression>>,
    variables: FastHashMap<Handle<GlobalVariable>, Handle<Expression>>,
    /// What the parser found out about the locals.
    pub source: &'a [crate::ast::Local],
    pub locals: Vec<Local>,
    /// The values of locals that never change.
    pub values: Vec<Option<ExprId>>,
    /// The first sampler that each parameter stands for.
    pub samplers: Vec<u32>,
    /// Whether the current statement can run more than once.
    pub repeats: bool,
    /// Whether nothing can come after the last statement in this block.
    pub ended: bool,
}

impl<'b, 'a> Body<'b, 'a> {
    pub fn new(builder: &'b mut Builder<'a>, name: &str) -> Self {
        let function = naga::Function {
            name: Some(name.into()),
            diagnostic_filter_leaf: builder.module.diagnostic_filter_leaf,
            ..Default::default()
        };
        Body {
            builder,
            function,
            block: Block::new(),
            emitted: 0,
            literals: FastHashMap::default(),
            variables: FastHashMap::default(),
            source: &[],
            locals: Vec::new(),
            values: Vec::new(),
            samplers: Vec::new(),
            repeats: false,
            ended: false,
        }
    }

    /// Builds a function of the shader. `samplers` are the first samplers that the parameters
    /// with samplers stand for.
    pub fn function(
        builder: &'b mut Builder<'a>,
        id: FunctionId,
        samplers: &[u32],
    ) -> Result<naga::Function, String> {
        let ast = builder.ast;
        let source = ast.function(id);
        let mut body = Body::new(builder, &source.name);
        body.source = &source.locals;
        body.locals = vec![Local::None; source.locals.len()];
        body.values = vec![None; source.locals.len()];
        let mut samplers = samplers.iter();
        for (index, (local, direction)) in source.locals.iter().zip(&source.parameters).enumerate()
        {
            let has_samplers = ast.types.sampler_count(local.ty) > 0;
            let first = if has_samplers {
                samplers.next().copied()
            } else {
                None
            };
            body.samplers.push(first.unwrap_or_default());
            if ast.types.has_data(local.ty) {
                body.locals[index] = body.parameter(local, *direction)?;
            }
        }
        if source.result != Type::Void {
            let ty = body.builder.ty(source.result)?;
            body.function.result = Some(FunctionResult { ty, binding: None });
        }
        body.statements(source.body.as_deref().unwrap_or_default())?;
        if !body.ended {
            let value = match source.result {
                Type::Void => None,
                ty => Some(body.zero(ty)?),
            };
            body.push(Statement::Return { value });
        }
        body.flush();
        body.function.body = body.block;
        Ok(body.function)
    }

    fn parameter(
        &mut self,
        local: &crate::ast::Local,
        direction: Direction,
    ) -> Result<Local, String> {
        let mut ty = self.builder.ty(local.ty)?;
        if direction != Direction::In {
            let pointer = TypeInner::Pointer {
                base: ty,
                space: AddressSpace::Function,
            };
            ty = self.builder.add_type(None, pointer);
        }
        let index = self.function.arguments.len() as u32;
        self.function.arguments.push(FunctionArgument {
            name: None,
            ty,
            binding: None,
        });
        let argument = self.add(Expression::FunctionArgument(index));
        Ok(if direction != Direction::In {
            Local::Pointer(argument)
        } else if local.written || local.indexed {
            Local::Pointer(self.spill(argument, local.ty)?)
        } else {
            Local::Value(argument)
        })
    }

    /// Adds an expression. It gets its value here, relative to the statements around.
    pub fn add(&mut self, expression: Expression) -> Handle<Expression> {
        // These have their value from the start or from a statement.
        let ready = expression.needs_pre_emit() || matches!(expression, Expression::CallResult(_));
        if ready {
            self.flush();
        }
        let handle = self
            .function
            .expressions
            .append(expression, Span::UNDEFINED);
        if ready {
            self.emitted = self.function.expressions.len();
        }
        handle
    }

    pub fn flush(&mut self) {
        if self.function.expressions.len() > self.emitted {
            let range = self.function.expressions.range_from(self.emitted);
            self.block.push(Statement::Emit(range), Span::UNDEFINED);
            self.emitted = self.function.expressions.len();
        }
    }

    pub fn push(&mut self, statement: Statement) {
        self.flush();
        self.block.push(statement, Span::UNDEFINED);
    }

    /// Collects the statements that `inner` adds into a block of their own.
    pub fn collect<T>(
        &mut self,
        inner: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<(Block, T), String> {
        self.flush();
        let outer = std::mem::take(&mut self.block);
        let outer_ended = std::mem::replace(&mut self.ended, false);
        let result = inner(self)?;
        self.flush();
        self.ended = outer_ended;
        Ok((std::mem::replace(&mut self.block, outer), result))
    }

    pub fn literal(&mut self, literal: Literal) -> Handle<Expression> {
        let bits = match literal {
            Literal::Float(value) => value.to_bits(),
            Literal::Int(value) => value as u32,
            Literal::Uint(value) => value,
            Literal::Bool(value) => value.into(),
        };
        let key = (literal.scalar(), bits);
        if let Some(&handle) = self.literals.get(&key) {
            return handle;
        }
        match naga_literal(literal) {
            Some(value) => {
                let handle = self.add(Expression::Literal(value));
                self.literals.insert(key, handle);
                handle
            }
            // Infinity and the like are only made at run time.
            None => {
                let bits = self.literal(Literal::Uint(bits));
                self.bitcast(bits, Type::FLOAT)
            }
        }
    }

    pub fn float(&mut self, value: f32) -> Handle<Expression> {
        self.literal(Literal::Float(value))
    }

    pub fn uint(&mut self, value: u32) -> Handle<Expression> {
        self.literal(Literal::Uint(value))
    }

    pub fn zero(&mut self, ty: Type) -> Result<Handle<Expression>, String> {
        let ty = self.builder.ty(ty)?;
        Ok(self.add(Expression::ZeroValue(ty)))
    }

    /// A pointer to a global variable, or the thing itself if it is a texture.
    pub fn global_variable(&mut self, variable: Handle<GlobalVariable>) -> Handle<Expression> {
        if let Some(&handle) = self.variables.get(&variable) {
            return handle;
        }
        let handle = self.add(Expression::GlobalVariable(variable));
        self.variables.insert(variable, handle);
        handle
    }

    /// Makes a local variable and returns the pointer to it.
    pub fn variable(&mut self, ty: Type) -> Result<Handle<Expression>, String> {
        let ty = self.builder.ty(ty)?;
        let variable = LocalVariable {
            name: None,
            ty,
            init: None,
        };
        let variable = self
            .function
            .local_variables
            .append(variable, Span::UNDEFINED);
        Ok(self.add(Expression::LocalVariable(variable)))
    }

    /// Puts a value into memory, so that an index can select any part of it.
    pub fn spill(
        &mut self,
        value: Handle<Expression>,
        ty: Type,
    ) -> Result<Handle<Expression>, String> {
        let pointer = self.variable(ty)?;
        self.push(Statement::Store { pointer, value });
        Ok(pointer)
    }

    pub fn load(&mut self, pointer: Handle<Expression>) -> Handle<Expression> {
        self.add(Expression::Load { pointer })
    }

    /// Selects a part of a value, or points to a part of what a pointer points to.
    pub fn part(&mut self, base: Handle<Expression>, index: u32) -> Handle<Expression> {
        self.add(Expression::AccessIndex { base, index })
    }

    pub fn swizzle(&mut self, vector: Handle<Expression>, swizzle: Swizzle) -> Handle<Expression> {
        if swizzle.size == 1 {
            return self.part(vector, swizzle.components[0].into());
        }
        let pattern = swizzle.components.map(|component| match component {
            0 => SwizzleComponent::X,
            1 => SwizzleComponent::Y,
            2 => SwizzleComponent::Z,
            _ => SwizzleComponent::W,
        });
        self.add(Expression::Swizzle {
            size: naga_size(swizzle.size),
            vector,
            pattern,
        })
    }

    /// The first components of a vector.
    pub fn first(&mut self, vector: Handle<Expression>, size: u8) -> Handle<Expression> {
        self.swizzle(
            vector,
            Swizzle {
                size,
                components: [0, 1, 2, 3],
            },
        )
    }

    pub fn compose(
        &mut self,
        ty: Type,
        components: Vec<Handle<Expression>>,
    ) -> Result<Handle<Expression>, String> {
        let ty = self.builder.ty(ty)?;
        Ok(self.add(Expression::Compose { ty, components }))
    }

    /// Repeats a scalar in all components of `ty`, which may be a scalar itself.
    pub fn splat(&mut self, value: Handle<Expression>, ty: Type) -> Handle<Expression> {
        match ty {
            Type::Vector(_, size) => self.add(Expression::Splat {
                size: naga_size(size),
                value,
            }),
            _ => value,
        }
    }

    pub fn bitcast(&mut self, expr: Handle<Expression>, ty: Type) -> Handle<Expression> {
        match self.builder.ty(ty) {
            Ok(ty) => self.add(Expression::Bitcast { expr, ty }),
            Err(_) => expr,
        }
    }
}
