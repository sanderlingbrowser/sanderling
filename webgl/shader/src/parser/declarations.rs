//! Types, variables, uniform blocks and functions.

use super::lexer::Token;
use super::{Parser, Symbol};
use crate::Stage;
use crate::ast::*;
use crate::types::{Precision, Scalar, Type};

/// The words before a type.
#[derive(Clone, Copy)]
pub(super) struct Qualifiers {
    constant: bool,
    input: bool,
    output: bool,
    both: bool,
    uniform: bool,
    varying: bool,
    attribute: bool,
    flat: bool,
    centroid: bool,
    pub(super) invariant: bool,
    row_major: bool,
    column_major: bool,
    precision: Precision,
    location: Option<u32>,
}

impl<'a> Parser<'a> {
    pub(super) fn qualifiers(&mut self) -> Result<Qualifiers, String> {
        let mut found = Qualifiers {
            constant: false,
            input: false,
            output: false,
            both: false,
            uniform: false,
            varying: false,
            attribute: false,
            flat: false,
            centroid: false,
            invariant: false,
            row_major: false,
            column_major: false,
            precision: Precision::Default,
            location: None,
        };
        while let Token::Word(word) = *self.peek() {
            match word {
                "const" => found.constant = true,
                "in" => found.input = true,
                "out" => found.output = true,
                "inout" => found.both = true,
                "uniform" => found.uniform = true,
                "varying" => found.varying = true,
                "attribute" => found.attribute = true,
                "flat" => found.flat = true,
                "centroid" => found.centroid = true,
                "invariant" => found.invariant = true,
                "lowp" => found.precision = Precision::Low,
                "mediump" => found.precision = Precision::Medium,
                "highp" => found.precision = Precision::High,
                // The last is a macro in the code that ANGLE adds.
                "smooth" | "precise" | "emu_precision" => {}
                "layout" => {
                    self.position += 1;
                    self.layout_qualifier(&mut found)?;
                    continue;
                }
                _ => break,
            }
            self.position += 1;
        }
        Ok(found)
    }

    fn layout_qualifier(&mut self, found: &mut Qualifiers) -> Result<(), String> {
        self.expect("(")?;
        while !self.eat(")") {
            match self.word()? {
                "row_major" => (found.row_major, found.column_major) = (true, false),
                "column_major" => (found.row_major, found.column_major) = (false, true),
                "location" => {
                    self.expect("=")?;
                    found.location = Some(self.constant_index()?);
                }
                // `std140`, which is the only layout we have.
                _ => {}
            }
            self.eat(",");
        }
        Ok(())
    }

    fn constant_index(&mut self) -> Result<u32, String> {
        let value = self.conditional()?;
        match self.ast.expr(value).kind {
            ExprKind::Literal(literal) => literal.index().ok_or("a number below zero".into()),
            _ => Err("a number that is not constant".into()),
        }
    }

    /// The length in brackets after a type or name. None stands for empty brackets.
    fn array_length(&mut self) -> Result<Option<Option<u32>>, String> {
        if !self.eat("[") {
            return Ok(None);
        }
        let length = if self.sees("]") {
            None
        } else {
            Some(self.constant_index()?)
        };
        self.expect("]")?;
        Ok(Some(length))
    }

    /// Whether a declaration of a variable or a struct begins here.
    pub(super) fn sees_declaration(&self) -> bool {
        let Token::Word(word) = *self.peek() else {
            return false;
        };
        match word {
            "const" | "in" | "out" | "inout" | "lowp" | "mediump" | "highp" | "struct"
            | "invariant" | "precise" => true,
            _ => {
                let is_type = Type::from_name(word).is_some()
                    || matches!(self.lookup(word), Some(Symbol::Struct(_)));
                // Otherwise it constructs a value.
                let mut next = 1;
                if matches!(self.peek_at(1), Token::Sign("[")) {
                    while !matches!(self.peek_at(next), Token::Sign("]") | Token::End) {
                        next += 1;
                    }
                    next += 1;
                }
                is_type && matches!(self.peek_at(next), Token::Word(_))
            }
        }
    }

    /// Reads a type. The length of the array is the inner option, if it is one.
    pub(super) fn type_specifier(&mut self) -> Result<(Type, Option<Option<u32>>), String> {
        let ty = if self.eat_word("struct") {
            self.structure()?
        } else {
            let name = self.word()?;
            match self.lookup(name) {
                Some(Symbol::Struct(ty)) => ty,
                _ => Type::from_name(name).ok_or_else(|| format!("an unknown type: {name}"))?,
            }
        };
        Ok((ty, self.array_length()?))
    }

    fn structure(&mut self) -> Result<Type, String> {
        let name = match self.peek() {
            Token::Word(_) => self.word()?,
            _ => "",
        };
        let fields = self.nested(|parser| parser.fields(false))?;
        let ty = self.ast.types.add_struct(name, &fields)?;
        if !name.is_empty() {
            self.define(name, Symbol::Struct(ty));
        }
        Ok(ty)
    }

    fn fields(&mut self, row_major: bool) -> Result<Vec<(&'a str, Type, bool)>, String> {
        self.expect("{")?;
        let mut fields = Vec::new();
        while !self.eat("}") {
            let qualifiers = self.qualifiers()?;
            let row_major = qualifiers.row_major || row_major && !qualifiers.column_major;
            let (ty, length) = self.type_specifier()?;
            loop {
                let name = self.word()?;
                let ty = self.array_type(ty, length)?;
                let own_length = self.array_length()?;
                let ty = self.array_type(ty, own_length)?;
                fields.push((name, ty, row_major));
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(";")?;
        }
        Ok(fields)
    }

    fn array_type(&mut self, ty: Type, length: Option<Option<u32>>) -> Result<Type, String> {
        match length {
            None => Ok(ty),
            Some(Some(length)) => self.ast.types.add_array(ty, length),
            Some(None) => Err("an array without a length".into()),
        }
    }

    /// Reads what follows the type in a declaration of a variable, up to its value.
    fn declarator(
        &mut self,
        ty: Type,
        length: Option<Option<u32>>,
    ) -> Result<(&'a str, Type, Option<ExprId>), String> {
        let name = self.word()?;
        let length = self.array_length()?.or(length);
        let init = if self.eat("=") {
            Some(self.assignment()?)
        } else {
            None
        };
        let ty = match (length, init) {
            // The value says how long it is.
            (Some(None), Some(init)) => self.ast.expr(init).ty,
            _ => self.array_type(ty, length)?,
        };
        if ty == Type::Void || init.is_some_and(|init| self.ast.expr(init).ty != ty) {
            return Err(format!("the variable {name} has the wrong type"));
        }
        Ok((name, ty, init))
    }

    /// The value of a constant that needs no variable, since it is a single number.
    fn constant_value(&self, constant: bool, init: Option<ExprId>) -> Option<Symbol> {
        match self.ast.expr(init.filter(|_| constant)?).kind {
            ExprKind::Literal(literal) => Some(Symbol::Constant(literal)),
            _ => None,
        }
    }

    /// Reads the declaration of locals without the semicolon.
    pub(super) fn local_declaration(
        &mut self,
        in_switch: bool,
        statements: &mut Vec<Stmt>,
    ) -> Result<(), String> {
        let qualifiers = self.qualifiers()?;
        let (ty, length) = self.type_specifier()?;
        if self.sees(";") {
            return Ok(());
        }
        loop {
            let (name, ty, init) = self.declarator(ty, length)?;
            if let Some(symbol) = self.constant_value(qualifiers.constant, init) {
                self.define(name, symbol);
            } else {
                let local = self.add_local(ty, in_switch);
                self.define(name, Symbol::Local(local));
                statements.push(Stmt::Declare { local, init });
            }
            if !self.eat(",") {
                return Ok(());
            }
        }
    }

    pub(super) fn add_local(&mut self, ty: Type, in_switch: bool) -> LocalId {
        self.locals.push(Local {
            ty,
            written: false,
            indexed: false,
            in_switch,
        });
        self.locals.len() as LocalId - 1
    }

    pub(super) fn global_declaration(&mut self) -> Result<(), String> {
        if self.eat(";") {
            return Ok(());
        }
        if self.eat_word("precision") {
            while !self.eat(";") {
                self.word()?;
            }
            return Ok(());
        }
        let qualifiers = self.qualifiers()?;
        if qualifiers.invariant
            && let Token::Word(name) = *self.peek()
            && matches!(self.peek_at(1), Token::Sign(";" | ","))
        {
            self.position += 1;
            self.invariant.insert(name);
            while self.eat(",") {
                let name = self.word()?;
                self.invariant.insert(name);
            }
            return self.expect(";");
        }
        if self.eat(";") {
            // Defaults for the blocks that follow, which ANGLE writes out for each.
            return Ok(());
        }
        if qualifiers.uniform
            && *self.peek() != Token::Word("struct")
            && matches!(self.peek_at(1), Token::Sign("{"))
        {
            return self.uniform_block(qualifiers);
        }
        let (ty, length) = self.type_specifier()?;
        if matches!(self.peek_at(1), Token::Sign("(")) {
            let ty = self.array_type(ty, length)?;
            return self.function(ty);
        }
        while !self.eat(";") {
            let (name, ty, init) = self.declarator(ty, length)?;
            if let Some(symbol) = self.constant_value(qualifiers.constant, init) {
                self.define(name, symbol);
            } else {
                let storage = self.storage(qualifiers);
                self.add_global(name, ty, storage, qualifiers, init);
            }
            self.eat(",");
        }
        Ok(())
    }

    fn storage(&self, qualifiers: Qualifiers) -> Storage {
        let vertex = self.ast.stage == Stage::Vertex;
        if qualifiers.uniform {
            Storage::Uniform
        } else if qualifiers.attribute || qualifiers.input && vertex {
            Storage::Attribute
        } else if qualifiers.varying || qualifiers.input || qualifiers.output && vertex {
            Storage::Varying
        } else if qualifiers.output {
            Storage::Output
        } else if qualifiers.constant {
            Storage::Const
        } else {
            Storage::Private
        }
    }

    fn add_global(
        &mut self,
        name: &'a str,
        ty: Type,
        storage: Storage,
        qualifiers: Qualifiers,
        init: Option<ExprId>,
    ) {
        self.define(name, Symbol::Global(self.ast.globals.len() as GlobalId));
        // What the value mentions counts as used, for the sake of simplicity.
        for global in std::mem::take(&mut self.mentions) {
            self.ast.globals[global as usize].used = true;
        }
        self.ast.globals.push(Global {
            name: name.into(),
            ty,
            storage,
            precision: qualifiers.precision,
            location: qualifiers.location,
            flat: qualifiers.flat || !matches!(ty.scalar(), None | Some(Scalar::Float)),
            centroid: qualifiers.centroid,
            invariant: qualifiers.invariant,
            instanced: false,
            init,
            used: false,
        });
    }

    fn uniform_block(&mut self, qualifiers: Qualifiers) -> Result<(), String> {
        let name = self.word()?;
        let fields = self.fields(qualifiers.row_major)?;
        let mut ty = self.ast.types.add_struct(name, &fields)?;
        let global = self.ast.globals.len() as GlobalId;
        let instance = if self.sees(";") {
            None
        } else {
            Some(self.word()?)
        };
        let length = self.array_length()?;
        if instance.is_some() {
            ty = self.array_type(ty, length)?;
        }
        self.expect(";")?;
        if let Some(instance) = instance {
            self.add_global(instance, ty, Storage::Block, qualifiers, None);
        } else {
            for (field, &(name, ..)) in (0..).zip(&fields) {
                self.define(name, Symbol::Member(global, field));
            }
            self.add_global("", ty, Storage::Block, qualifiers, None);
        }
        let block = &mut self.ast.globals[global as usize];
        block.name = name.into();
        block.instanced = instance.is_some();
        Ok(())
    }

    /// Reads a function from its name on, with or without a body.
    fn function(&mut self, result: Type) -> Result<(), String> {
        let name = self.word()?;
        self.expect("(")?;
        self.locals.clear();
        self.calls.clear();
        self.mentions.clear();
        self.scoped(|parser| {
            let directions = parser.parameters()?;
            let types: Vec<Type> = parser.locals.iter().map(|local| local.ty).collect();
            let overloads = parser.function_names.entry(name).or_default();
            let known = overloads
                .iter()
                .find(|(parameters, _)| *parameters == types);
            let id = match known {
                Some(&(_, id)) => id,
                None => {
                    let id = parser.ast.functions.len() as FunctionId;
                    overloads.push((types, id));
                    parser.ast.functions.push(Function {
                        name: name.into(),
                        result,
                        parameters: directions,
                        locals: Vec::new(),
                        body: None,
                        depth: 0,
                        calls: Vec::new(),
                        globals: Vec::new(),
                    });
                    id
                }
            };
            if parser.eat(";") {
                return Ok(());
            }
            let body = parser.block()?;
            let function = &mut parser.ast.functions[id as usize];
            if function.body.is_some() || function.result != result {
                return Err(format!("the function {name} is there twice"));
            }
            function.body = Some(body);
            function.depth = std::mem::take(&mut parser.deepest);
            function.locals = std::mem::take(&mut parser.locals);
            parser.calls.sort_unstable();
            parser.calls.dedup();
            function.calls = std::mem::take(&mut parser.calls);
            parser.mentions.sort_unstable();
            parser.mentions.dedup();
            function.globals = std::mem::take(&mut parser.mentions);
            Ok(())
        })
    }

    fn parameters(&mut self) -> Result<Vec<Direction>, String> {
        let mut directions = Vec::new();
        if matches!(self.peek_at(1), Token::Sign(")")) && self.eat_word("void") {
            self.position += 1;
            return Ok(directions);
        }
        while !self.eat(")") {
            let qualifiers = self.qualifiers()?;
            let (mut ty, length) = self.type_specifier()?;
            ty = self.array_type(ty, length)?;
            let name = match self.peek() {
                Token::Word(_) => Some(self.word()?),
                _ => None,
            };
            let length = self.array_length()?;
            ty = self.array_type(ty, length)?;
            let local = self.add_local(ty, false);
            if let Some(name) = name {
                self.define(name, Symbol::Local(local));
            }
            directions.push(match qualifiers {
                Qualifiers { both: true, .. } => Direction::InOut,
                Qualifiers { output: true, .. } => Direction::Out,
                _ => Direction::In,
            });
            if !self.sees(")") {
                self.expect(",")?;
            }
        }
        Ok(directions)
    }

    /// Finds or adds a variable that the language defines.
    pub(super) fn special(&mut self, name: &'a str) -> Result<Option<GlobalId>, String> {
        let vec4 = Type::Vector(Scalar::Float, 4);
        let (special, ty) = match name {
            "gl_Position" => (Special::Position, vec4),
            "gl_PointSize" => (Special::PointSize, Type::FLOAT),
            "gl_VertexID" => (Special::VertexId, Type::INT),
            "gl_InstanceID" => (Special::InstanceId, Type::INT),
            "gl_FragCoord" => (Special::FragCoord, vec4),
            "gl_FrontFacing" => (Special::FrontFacing, Type::BOOL),
            "gl_PointCoord" => (Special::PointCoord, Type::Vector(Scalar::Float, 2)),
            "gl_FragDepth" | "gl_FragDepthEXT" => (Special::FragDepth, Type::FLOAT),
            "gl_FragColor" => (Special::FragColor, vec4),
            "gl_FragData" => (Special::FragData, self.ast.types.add_array(vec4, 8)?),
            "gl_DepthRange" => {
                let fields = ["near", "far", "diff"].map(|name| (name, Type::FLOAT, false));
                let ty = self
                    .ast
                    .types
                    .add_struct("gl_DepthRangeParameters", &fields)?;
                return Ok(Some(self.add_special(name, ty, Storage::Uniform)));
            }
            _ => return Ok(None),
        };
        Ok(Some(self.add_special(name, ty, Storage::Special(special))))
    }

    fn add_special(&mut self, name: &'a str, ty: Type, storage: Storage) -> GlobalId {
        self.ast.globals.push(Global {
            name: name.into(),
            ty,
            storage,
            precision: Precision::High,
            location: None,
            flat: false,
            centroid: false,
            invariant: false,
            instanced: false,
            init: None,
            used: false,
        });
        let id = self.ast.globals.len() as GlobalId - 1;
        // It belongs to the outermost scope, below all that is open.
        self.names
            .entry(name)
            .or_default()
            .insert(0, Symbol::Global(id));
        id
    }
}
