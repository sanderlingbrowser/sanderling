//! Reads the GLSL that ANGLE prints. ANGLE has checked it, so this looks only for what the
//! translation relies on, and never trusts it to be there.

mod declarations;
mod expressions;
mod lexer;
mod statements;

use std::collections::{HashMap, HashSet};

use crate::Stage;
use crate::ast::*;
use crate::types::{LARGEST_TYPE, Type, Types};
use lexer::Token;

/// How deeply statements and expressions may nest. ANGLE allows less.
const DEEPEST: u16 = 300;

pub fn parse(stage: Stage, text: &str) -> Result<Ast, String> {
    let source = lexer::read(text)?;
    let mut parser = Parser {
        tokens: &source.tokens,
        position: 0,
        depth: 0,
        deepest: 0,
        names: HashMap::new(),
        scopes: Vec::new(),
        function_names: HashMap::new(),
        invariant: HashSet::new(),
        locals: Vec::new(),
        calls: Vec::new(),
        mentions: Vec::new(),
        ast: Ast {
            stage,
            broadcasts: source.draw_buffers,
            types: Types::default(),
            globals: Vec::new(),
            functions: Vec::new(),
            exprs: Vec::with_capacity(source.tokens.len() / 3),
            main: 0,
            reachable: Vec::new(),
        },
    };
    while *parser.peek() != Token::End {
        parser.global_declaration()?;
    }
    parser.finish()
}

/// What a name stands for.
#[derive(Clone, Copy)]
enum Symbol {
    Struct(Type),
    Global(GlobalId),
    /// A field of a uniform block without a name for its instance.
    Member(GlobalId, u32),
    Local(LocalId),
    Constant(Literal),
}

struct Parser<'a> {
    tokens: &'a [Token<'a>],
    position: usize,
    depth: u16,
    /// The deepest that anything nests in the current function.
    deepest: u16,
    /// The meanings of each name, the innermost last.
    names: HashMap<&'a str, Vec<Symbol>>,
    /// The names that each open scope has declared.
    scopes: Vec<Vec<&'a str>>,
    function_names: HashMap<&'a str, Vec<(Vec<Type>, FunctionId)>>,
    /// The names that `invariant` was applied to.
    invariant: HashSet<&'a str>,
    /// The locals of the current function, the functions it calls and the globals it mentions.
    locals: Vec<Local>,
    calls: Vec<FunctionId>,
    mentions: Vec<GlobalId>,
    ast: Ast,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> &Token<'a> {
        self.peek_at(0)
    }

    fn peek_at(&self, distance: usize) -> &Token<'a> {
        self.tokens
            .get(self.position + distance)
            .unwrap_or(&Token::End)
    }

    fn next(&mut self) -> Token<'a> {
        let token = *self.peek();
        self.position += 1;
        token
    }

    fn sees(&self, sign: &str) -> bool {
        matches!(self.peek(), Token::Sign(found) if *found == sign)
    }

    fn eat(&mut self, sign: &str) -> bool {
        let found = self.sees(sign);
        self.position += usize::from(found);
        found
    }

    fn eat_word(&mut self, word: &str) -> bool {
        let found = matches!(self.peek(), Token::Word(found) if *found == word);
        self.position += usize::from(found);
        found
    }

    fn expect(&mut self, sign: &str) -> Result<(), String> {
        if self.eat(sign) {
            Ok(())
        } else {
            Err(self.unexpected(sign))
        }
    }

    fn word(&mut self) -> Result<&'a str, String> {
        match self.next() {
            Token::Word(word) => Ok(word),
            _ => {
                self.position -= 1;
                Err(self.unexpected("a name"))
            }
        }
    }

    fn unexpected(&self, wanted: &str) -> String {
        let from = self.position.saturating_sub(4).min(self.tokens.len());
        let to = (self.position + 1).min(self.tokens.len());
        format!(
            "expected {wanted} at the end of {:?}",
            &self.tokens[from..to]
        )
    }

    /// Runs `inner` one level deeper, unless that is too deep.
    fn nested<T>(
        &mut self,
        inner: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        if self.depth == DEEPEST {
            return Err("the shader nests too deeply".into());
        }
        self.depth += 1;
        self.deepest = self.deepest.max(self.depth);
        let result = inner(self);
        self.depth -= 1;
        result
    }

    fn scoped<T>(
        &mut self,
        inner: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        self.scopes.push(Vec::new());
        let result = inner(self);
        for name in self.scopes.pop().unwrap_or_default() {
            if let Some(symbols) = self.names.get_mut(name) {
                symbols.pop();
            }
        }
        result
    }

    fn define(&mut self, name: &'a str, symbol: Symbol) {
        self.names.entry(name).or_default().push(symbol);
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(name);
        }
    }

    fn lookup(&self, name: &str) -> Option<Symbol> {
        self.names.get(name)?.last().copied()
    }

    /// Adds what the parser could not know before it had read all functions.
    fn finish(mut self) -> Result<Ast, String> {
        let main = self
            .function_names
            .get("main")
            .and_then(|overloads| overloads.first());
        self.ast.main = main.ok_or("there is no main function")?.1;
        self.ast.reachable = self.order_functions()?;
        for &function in &self.ast.reachable {
            for &global in &self.ast.functions[function as usize].globals {
                self.ast.globals[global as usize].used = true;
            }
        }
        for id in 0..self.ast.globals.len() {
            let name = &self.ast.globals[id].name;
            if self.invariant.contains(name.as_str()) {
                self.ast.globals[id].invariant = true;
            }
        }
        self.limit_memory()?;
        Ok(self.ast)
    }

    /// Refuses shaders whose variables take more memory for each vertex or pixel than drivers can
    /// be trusted with.
    fn limit_memory(&self) -> Result<(), String> {
        let ast = &self.ast;
        let globals = ast.used_globals().map(|(_, global)| global);
        let globals = globals
            .filter(|global| !matches!(global.storage, Storage::Uniform | Storage::Block))
            .map(|global| global.ty);
        let functions = ast.reachable.iter().map(|&id| ast.function(id));
        let locals = functions.flat_map(|function| function.locals.iter().map(|local| local.ty));
        let size = |ty| u64::from(ast.types.layout(ty, false).size);
        if globals.chain(locals).map(size).sum::<u64>() > LARGEST_TYPE {
            return Err("the variables are too large".into());
        }
        Ok(())
    }

    /// The functions that `main` reaches, each after those that it calls.
    fn order_functions(&self) -> Result<Vec<FunctionId>, String> {
        #[derive(Clone, Copy, PartialEq)]
        enum State {
            New,
            Open,
            Done,
        }
        let functions = &self.ast.functions;
        let mut states = vec![State::New; functions.len()];
        let mut order = Vec::new();
        let mut stack = vec![(self.ast.main, 0)];
        while let Some((function, call)) = stack.pop() {
            let calls = &functions[function as usize].calls;
            states[function as usize] = State::Open;
            let Some(&callee) = calls.get(call) else {
                states[function as usize] = State::Done;
                order.push(function);
                continue;
            };
            stack.push((function, call + 1));
            match states[callee as usize] {
                State::New if functions[callee as usize].body.is_none() => {
                    return Err("a function without a body is called".into());
                }
                State::New => stack.push((callee, 0)),
                State::Open => return Err("a function calls itself".into()),
                State::Done => {}
            }
        }
        Ok(order)
    }
}
