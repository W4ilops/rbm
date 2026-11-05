//! Translation of parsed statements into a `.bm` program: scopes and
//! bindings, the evaluator of constant expressions, deferred operands, macros
//! and includes.
//!
//! Scopes live in an arena indexed by `ScopeId`, each holding only its own
//! bindings and macros. A scope that nothing deferred refers to is released
//! when it is popped, so a `%for` over a body that emits no operands keeps no
//! per-iteration state. A scope with many bindings gets a hash index of
//! positions (see `INDEX_FROM`), so large scopes are not quadratic.
//!
//! The reference holds at most 1024 bindings, macros, deferred operands and
//! deferred assertions; this assembler grows these with the input and is
//! bounded only by memory. The program and memory image capacities of the
//! `.bm` format are kept and diagnosed.
//!
//! Recursion is bounded by explicit counters, each reported as a diagnostic:
//! expression nesting and height (`expr`), block nesting per source
//! (`MAX_BLOCK_DEPTH`), active macro expansions (`MAX_MACRO_DEPTH`), evaluator
//! frames (`MAX_EVAL_DEPTH`), include depth (`MAX_INCLUDE_DEPTH`) and the
//! blocks translated at once (`MAX_TRANSLATE_DEPTH`). Measured in a debug
//! build: 128 macros of three blocks each need 1 MiB, with an evaluator chain
//! of 500 constants 2 MiB, and 128 nested parentheses inside more than 64
//! blocks up to 3 MiB; a release build needs under 512 KiB for all of them.
//! The 8 MiB default main thread suffices for every accepted input.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use bm::{Arith, ArithError, ExternalName, Op, Program, RawInst, Type, Word, format};

use crate::expr::{BinaryOp, Expr};
use crate::linizer::Linizer;
use crate::source::{Error, ErrorKind, Extra, FileId, Loc, Sources, Span, os_reason};
use crate::statement::{Block, Statement, StatementKind, expect_no_lines, parse_block};

/// Depth of nested includes below the root source, which is depth 0. The
/// 69th nested include is accepted and the 70th is an error.
pub const MAX_INCLUDE_DEPTH: u32 = 69;

/// Frames the evaluator may nest, across expressions and the bindings they
/// refer to. An accepted expression (height up to `MAX_DEPTH`) fits with room
/// for chains of bindings.
pub const MAX_EVAL_DEPTH: u32 = 1024;

/// Macro expansions that may be active at once (a macro called from the body
/// of another counts as nested).
pub const MAX_MACRO_DEPTH: u32 = 128;

/// Active `translate_block` frames at once, counting blocks, macro bodies and
/// included files together. Each source nests at most `MAX_BLOCK_DEPTH`
/// blocks and at most `MAX_MACRO_DEPTH` macros are active, but their product
/// would not fit on a small stack, so the sum is bounded too.
pub const MAX_TRANSLATE_DEPTH: u32 = 512;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Value {
    word: Word,
    ty: Type,
}

/// A label whose address is not known yet.
#[derive(Clone, Copy, Debug)]
struct Pending {
    name: Span,
    loc: Loc,
}

enum Outcome {
    Value(Value),
    Pending(Pending),
}

#[derive(Debug)]
enum State {
    Unevaluated(Rc<Expr>),
    Evaluating,
    Evaluated(Value),
    Deferred,
}

#[derive(Debug)]
struct Binding {
    name: Span,
    loc: Loc,
    state: State,
    /// With a scope index: the previous binding of the scope whose name has
    /// the same hash, or `NO_CHAIN`.
    chain: u32,
}

const NO_CHAIN: u32 = u32::MAX;

/// A scope gets a hash index once it holds this many bindings. Smaller scopes
/// (every `%for` iteration, every macro call) are searched linearly and never
/// allocate a table.
const INDEX_FROM: usize = 16;

/// Fixed-key hash of a name: only used to find a chain, never iterated, so the
/// output does not depend on it.
fn name_hash(name: &[u8]) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write(name);
    h.finish()
}

#[derive(Debug)]
struct MacroDef {
    name: Span,
    params: Rc<[Span]>,
    body: Rc<Block>,
    loc: Loc,
    scope: ScopeId,
}

type ScopeId = u32;

#[derive(Debug)]
struct Scope {
    parent: Option<ScopeId>,
    bindings: Vec<Binding>,
    /// Name hash -> the last binding with that hash (see `Binding::chain`).
    /// Holds positions only, so a name is stored once, in the source.
    /// Boxed so that the many small scopes a deferred item keeps alive pay
    /// one pointer, not a table header.
    #[allow(clippy::box_collection)]
    index: Option<Box<HashMap<u64, u32>>>,
    macros: Vec<MacroDef>,
    /// Referenced by a deferred item; must outlive its pop.
    pinned: bool,
}

#[derive(Debug, Clone)]
struct Deferred {
    expr: Rc<Expr>,
    loc: Loc,
    scope: ScopeId,
}

#[derive(Debug)]
struct DeferredOperand {
    addr: usize,
    item: Deferred,
}

#[derive(Debug)]
struct DeferredEntry {
    name: Span,
    loc: Loc,
    scope: ScopeId,
}

#[derive(Debug)]
struct Inst {
    op: Op,
    operand: Word,
    loc: Loc,
    operand_type: Type,
}

/// The result of a successful translation.
#[derive(Debug)]
pub struct Assembled {
    pub program: Program,
    /// Source line of each instruction.
    pub locations: Vec<Loc>,
    /// Type of each instruction's operand (`Any` where it has none).
    pub operand_types: Vec<Type>,
    /// Where the entry point was set.
    pub entry_location: Loc,
    /// Instruction addresses named by global bindings, in declaration order
    /// (an address may appear several times).
    pub labels: Vec<(u64, Box<[u8]>)>,
}

#[derive(Debug)]
pub struct Assembler<'s> {
    sources: &'s mut Sources,
    include_paths: Vec<PathBuf>,
    loaded: HashMap<PathBuf, FileId>,
    scopes: Vec<Scope>,
    current: Option<ScopeId>,
    program: Vec<Inst>,
    operands: Vec<DeferredOperand>,
    asserts: Vec<Deferred>,
    entry_request: Option<DeferredEntry>,
    entry: Option<u64>,
    entry_loc: Option<Loc>,
    memory: Vec<u8>,
    /// Length of the data most recently placed at each address (first wins).
    lengths: HashMap<u64, u64>,
    externals: Vec<ExternalName>,
    include_level: u32,
    depth: u32,
    macro_depth: u32,
    translate_depth: u32,
}

type Result<T> = std::result::Result<T, Error>;

/// Position of the binding called `name` in `scope`, by the index when the
/// scope has one.
fn find_binding(sources: &Sources, scope: &Scope, name: &[u8]) -> Option<usize> {
    let Some(index) = &scope.index else {
        return scope
            .bindings
            .iter()
            .position(|b| text(sources, b.loc, b.name) == name);
    };
    let mut i = *index.get(&name_hash(name))?;
    while i != NO_CHAIN {
        let b = &scope.bindings[i as usize];
        if text(sources, b.loc, b.name) == name {
            return Some(i as usize);
        }
        i = b.chain;
    }
    None
}

fn text(sources: &Sources, loc: Loc, span: Span) -> &[u8] {
    span.of(sources.text(loc.file))
}

impl<'s> Assembler<'s> {
    pub fn new(sources: &'s mut Sources, include_paths: Vec<PathBuf>) -> Self {
        Assembler {
            sources,
            include_paths,
            loaded: HashMap::new(),
            scopes: Vec::new(),
            current: None,
            program: Vec::new(),
            operands: Vec::new(),
            asserts: Vec::new(),
            entry_request: None,
            entry_loc: None,
            entry: None,
            memory: Vec::new(),
            lengths: HashMap::new(),
            externals: Vec::new(),
            include_level: 0,
            depth: 0,
            macro_depth: 0,
            translate_depth: 0,
        }
    }

    /// Translates the already loaded root source and resolves everything that
    /// was deferred: assertions, then operands, then the entry point.
    pub fn assemble(mut self, root: FileId) -> Result<Assembled> {
        let global = self.push_scope(self.current);
        self.translate_file(root)?;
        // The global scope stays: native backends name instructions by its labels.
        self.pin_current();
        self.pop_scope();
        for i in 0..self.asserts.len() {
            let Deferred { expr, loc, scope } = self.asserts[i].clone();
            self.current = Some(scope);
            if self.eval_resolved(&expr, loc)?.word.as_u64() == 0 {
                return Err(Error::msg(loc, &[b"assertion failed"]));
            }
        }
        for i in 0..self.operands.len() {
            let addr = self.operands[i].addr;
            let Deferred { expr, loc, scope } = self.operands[i].item.clone();
            self.current = Some(scope);
            let value = self.eval_resolved(&expr, loc)?;
            let op = self.program[addr].op;
            let want = op
                .def()
                .operand
                .expect("only operand instructions are deferred");
            if !value.ty.is_subtype_of(want) {
                return Err(Error::msg(
                    loc,
                    &[
                        b"TYPE CHECK ERROR! `",
                        op.def().name.as_bytes(),
                        b"` instruction expects an operand of the type `",
                        want.name().as_bytes(),
                        b"`. But the value of type `",
                        value.ty.name().as_bytes(),
                        b"` was found.",
                    ],
                ));
            }
            self.program[addr].operand = value.word;
            self.program[addr].operand_type = value.ty;
        }
        self.resolve_entry()?;
        let Some(entry) = self.entry else {
            return Err(Error::new(
                Loc {
                    file: root,
                    line: 0,
                },
                ErrorKind::NoEntry,
            ));
        };
        let program = Program {
            entry,
            insts: self
                .program
                .iter()
                .map(|i| RawInst {
                    op: i.op as u32,
                    operand: i.operand.as_u64(),
                })
                .collect(),
            memory_capacity: self.memory.len() as u64,
            memory: self.memory,
            externals: self.externals,
        };
        let labels = self.scopes[global as usize]
            .bindings
            .iter()
            .filter_map(|b| match &b.state {
                State::Evaluated(v) if v.ty == Type::InstAddr => {
                    Some((v.word.as_u64(), text(self.sources, b.loc, b.name).into()))
                }
                _ => None,
            })
            .collect();
        Ok(Assembled {
            labels,
            locations: self.program.iter().map(|i| i.loc).collect(),
            operand_types: self.program.iter().map(|i| i.operand_type).collect(),
            program,
            entry_location: self.entry_loc.expect("set with the entry"),
        })
    }

    fn resolve_entry(&mut self) -> Result<()> {
        let Some(request) = self.entry_request.take() else {
            return Ok(());
        };
        self.current = Some(request.scope);
        let loc = request.loc;
        let name = text(self.sources, loc, request.name).to_vec();
        let Some(id) = self.resolve(&name) else {
            return Err(Error::msg(loc, &[b"unknown binding `", &name, b"`"]));
        };
        let ty = self.binding_type(id);
        if ty != Type::InstAddr {
            return Err(Error::msg(
                loc,
                &[
                    b"Type check error. Trying to set `",
                    &name,
                    b"` that has the type of ",
                    ty.name().as_bytes(),
                    b" as an entry point. Entry point has to be ",
                    Type::InstAddr.name().as_bytes(),
                    b".",
                ],
            ));
        }
        let Outcome::Value(v) = self.eval_binding(id)? else {
            return Err(Error::msg(loc, &[b"entry point is not resolved"]));
        };
        self.entry = Some(v.word.as_u64());
        self.entry_loc = Some(loc);
        Ok(())
    }

    fn eval_resolved(&mut self, expr: &Expr, loc: Loc) -> Result<Value> {
        match self.eval(expr, loc)? {
            Outcome::Value(v) => Ok(v),
            Outcome::Pending(p) => Err(self.unresolved(loc, p)),
        }
    }

    fn unresolved(&self, loc: Loc, p: Pending) -> Error {
        let name = text(self.sources, p.loc, p.name);
        Error::msg(loc, &[b"label `", name, b"` is still ambiguous"])
    }

    // scopes

    fn push_scope(&mut self, parent: Option<ScopeId>) -> ScopeId {
        self.scopes.push(Scope {
            parent,
            bindings: Vec::new(),
            index: None,
            macros: Vec::new(),
            pinned: false,
        });
        let id = (self.scopes.len() - 1) as ScopeId;
        self.current = Some(id);
        id
    }

    /// Leaves the current scope; it is dropped unless a deferred item (or a
    /// scope created after it) still needs it.
    fn pop_scope(&mut self) {
        let id = self.current.expect("a scope is open");
        self.current = self.scopes[id as usize].parent;
        self.release(id);
    }

    fn release(&mut self, id: ScopeId) {
        if id as usize == self.scopes.len() - 1 && !self.scopes[id as usize].pinned {
            self.scopes.pop();
        }
    }

    fn pin_current(&mut self) -> ScopeId {
        let id = self.current.expect("a scope is open");
        self.scopes[id as usize].pinned = true;
        id
    }

    fn resolve(&self, name: &[u8]) -> Option<(ScopeId, usize)> {
        let mut scope = self.current;
        while let Some(id) = scope {
            let s = &self.scopes[id as usize];
            if let Some(i) = find_binding(self.sources, s, name) {
                return Some((id, i));
            }
            scope = s.parent;
        }
        None
    }

    fn binding_type(&self, (s, i): (ScopeId, usize)) -> Type {
        match &self.scopes[s as usize].bindings[i].state {
            State::Evaluated(v) => v.ty,
            State::Deferred => Type::InstAddr,
            _ => Type::Any,
        }
    }

    fn bind(&mut self, scope: ScopeId, name: Span, loc: Loc, state: State) -> Result<()> {
        let bytes = text(self.sources, loc, name);
        let target = &mut self.scopes[scope as usize];
        if let Some(i) = find_binding(self.sources, target, bytes) {
            let mut e = Error::msg(loc, &[b"name `", bytes, b"` is already bound"]);
            e.note = Some((target.bindings[i].loc, crate::source::Note::FirstBinding));
            return Err(e);
        }
        let at = target.bindings.len() as u32;
        let chain = target
            .index
            .as_mut()
            .and_then(|ix| ix.insert(name_hash(bytes), at))
            .unwrap_or(NO_CHAIN);
        target.bindings.push(Binding {
            name,
            loc,
            state,
            chain,
        });
        if target.index.is_none() && target.bindings.len() == INDEX_FROM {
            let mut index = HashMap::with_capacity(INDEX_FROM * 2);
            for (i, b) in target.bindings.iter_mut().enumerate() {
                let h = name_hash(text(self.sources, b.loc, b.name));
                b.chain = index.insert(h, i as u32).unwrap_or(NO_CHAIN);
            }
            target.index = Some(Box::new(index));
        }
        Ok(())
    }

    fn bind_current(&mut self, name: Span, loc: Loc, state: State) -> Result<()> {
        let scope = self.current.expect("a scope is open");
        self.bind(scope, name, loc, state)
    }

    fn resolve_macro(&self, name: &[u8]) -> Option<(ScopeId, usize)> {
        let mut scope = self.current;
        while let Some(id) = scope {
            let s = &self.scopes[id as usize];
            if let Some(i) = s
                .macros
                .iter()
                .position(|m| text(self.sources, m.loc, m.name) == name)
            {
                return Some((id, i));
            }
            scope = s.parent;
        }
        None
    }

    // memory image

    fn place(&mut self, len: u64, fill: impl FnOnce(&mut Vec<u8>), loc: Loc) -> Result<Word> {
        let addr = self.memory.len() as u64;
        if addr
            .checked_add(len)
            .is_none_or(|end| end > format::MEMORY_CAPACITY)
        {
            return Err(Error::msg(
                loc,
                &[
                    b"exceeded the capacity of the memory image (",
                    format::MEMORY_CAPACITY.to_string().as_bytes(),
                    b" bytes)",
                ],
            ));
        }
        fill(&mut self.memory);
        self.lengths.entry(addr).or_insert(len);
        Ok(Word::from_u64(addr))
    }

    // evaluation

    fn eval(&mut self, expr: &Expr, loc: Loc) -> Result<Outcome> {
        if self.depth >= MAX_EVAL_DEPTH {
            return Err(Error::new(loc, ErrorKind::TooDeep));
        }
        self.depth += 1;
        let result = self.eval_node(expr, loc);
        self.depth -= 1;
        result
    }

    /// Evaluates a chain of binary operators along its left spine in a loop,
    /// so a long sum costs heap, not stack. Order is the reference's: the
    /// left operand, then the right, a pending label stopping everything.
    #[inline(never)] // stack frame per evaluator hop: see `MAX_EVAL_DEPTH`
    fn eval_binary(&mut self, top: &crate::expr::Binary, loc: Loc) -> Result<Outcome> {
        let mut spine = vec![top];
        let mut leftmost = &top.left;
        while let Expr::Binary(b) = leftmost {
            spine.push(b);
            leftmost = &b.left;
        }
        let mut acc = match self.eval(leftmost, loc)? {
            Outcome::Value(v) => v,
            pending => return Ok(pending),
        };
        for b in spine.iter().rev() {
            let right = match self.eval(&b.right, loc)? {
                Outcome::Value(v) => v,
                pending => return Ok(pending),
            };
            acc = Self::apply(b.op, acc, right, loc)?;
        }
        Ok(Outcome::Value(acc))
    }

    fn apply(op: BinaryOp, left: Value, right: Value, loc: Loc) -> Result<Value> {
        let value = |word, ty| Ok(Value { word, ty });
        let (mut lt, mut rt) = (left.ty, right.ty);
        if lt.is_subtype_of(rt) {
            lt = rt;
        }
        if rt.is_subtype_of(lt) {
            rt = lt;
        }
        if lt != rt {
            return Err(Error::msg(
                loc,
                &[
                    b"TYPE CHECK ERROR! left operand has type `",
                    lt.name().as_bytes(),
                    b"` but the right operand has the type `",
                    rt.name().as_bytes(),
                    b"`.",
                ],
            ));
        }
        let (op, ty) = match op {
            BinaryOp::Plus => (Arith::Plus, lt),
            BinaryOp::Minus => (Arith::Minus, lt),
            BinaryOp::Mult => (Arith::Mult, lt),
            BinaryOp::Div => (Arith::Div, lt),
            BinaryOp::Mod => (Arith::Mod, lt),
            BinaryOp::Gt => (Arith::Gt, Type::Bool),
            BinaryOp::Lt => (Arith::Lt, Type::Bool),
            BinaryOp::Equals => (Arith::Eq, Type::Bool),
        };
        match left.word.arith(op, right.word, lt.repr()) {
            Ok(word) => value(word, ty),
            Err(e) => Err(Error::msg(
                loc,
                &[match e {
                    ArithError::DivByZero => b"division by zero".as_slice(),
                    ArithError::Overflow => b"arithmetic overflow",
                    ArithError::Vague => {
                        b"the operands have the type `Any`, which has no arithmetic"
                    }
                }],
            )),
        }
    }

    #[inline(never)] // stack frame per evaluator hop: see `MAX_EVAL_DEPTH`
    fn eval_node(&mut self, expr: &Expr, loc: Loc) -> Result<Outcome> {
        let value = |word, ty| Ok(Outcome::Value(Value { word, ty }));
        match expr {
            Expr::Int(x) => value(Word::from_u64(*x), Type::UnsignedInt),
            Expr::Float(x) => value(Word::from_f64(*x), Type::Float),
            Expr::Char(c) => value(Word::from_u64(c.value()), Type::UnsignedInt),
            Expr::Str(s) => {
                let word = self.place(s.len() as u64, |m| m.extend_from_slice(s), loc)?;
                value(word, Type::MemAddr)
            }
            Expr::Binding(name) => {
                let bytes = text(self.sources, loc, *name).to_vec();
                match self.resolve(&bytes) {
                    Some(id) => self.eval_binding(id),
                    None => Err(Error::msg(loc, &[b"could find binding `", &bytes, b"`."])),
                }
            }
            Expr::Binary(b) => self.eval_binary(b, loc),
            Expr::Funcall(call) => self.eval_call(call, loc),
        }
    }

    #[inline(never)] // stack frame per evaluator hop: see `MAX_EVAL_DEPTH`
    fn eval_args(
        &mut self,
        args: &[Expr],
        loc: Loc,
    ) -> Result<std::result::Result<Vec<Value>, Pending>> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            match self.eval(arg, loc)? {
                Outcome::Value(v) => out.push(v),
                Outcome::Pending(p) => return Ok(Err(p)),
            }
        }
        Ok(Ok(out))
    }

    #[inline(never)] // stack frame per evaluator hop: see `MAX_EVAL_DEPTH`
    fn eval_call(&mut self, call: &crate::expr::Funcall, loc: Loc) -> Result<Outcome> {
        let name = text(self.sources, loc, call.name).to_vec();
        let arity = |want: usize| -> Result<()> {
            if call.args.len() == want {
                return Ok(());
            }
            // The reference prints this one without a newline.
            let mut e = Error::msg(
                loc,
                &[
                    &name,
                    b"() expects ",
                    want.to_string().as_bytes(),
                    b" but got ",
                    call.args.len().to_string().as_bytes(),
                ],
            );
            e.kind = match e.kind {
                ErrorKind::Custom(t) => ErrorKind::CustomNoNewline(t),
                k => k,
            };
            Err(e)
        };
        let mem = |word| {
            Ok(Outcome::Value(Value {
                word,
                ty: Type::MemAddr,
            }))
        };
        match name.as_slice() {
            b"len" => {
                arity(1)?;
                let args = match self.eval_args(&call.args, loc)? {
                    Ok(a) => a,
                    Err(p) => return Ok(Outcome::Pending(p)),
                };
                let addr = args[0].word.as_u64();
                match self.lengths.get(&addr) {
                    Some(&len) => Ok(Outcome::Value(Value {
                        word: Word::from_u64(len),
                        ty: Type::UnsignedInt,
                    })),
                    None => Err(Error::msg(
                        loc,
                        &[
                            b"Could not compute the length of string at address ",
                            addr.to_string().as_bytes(),
                        ],
                    )),
                }
            }
            b"byte_array" => {
                arity(2)?;
                let args = match self.eval_args(&call.args, loc)? {
                    Ok(a) => a,
                    Err(p) => return Ok(Outcome::Pending(p)),
                };
                let (size, byte) = (args[0].word.as_u64(), args[1].word.as_u64() as u8);
                mem(self.place(size, |m| m.resize(m.len() + size as usize, byte), loc)?)
            }
            b"int32" => {
                arity(1)?;
                let args = match self.eval_args(&call.args, loc)? {
                    Ok(a) => a,
                    Err(p) => return Ok(Outcome::Pending(p)),
                };
                let bytes = (args[0].word.as_u64() as u32).to_le_bytes();
                mem(self.place(4, |m| m.extend_from_slice(&bytes), loc)?)
            }
            b"file" => {
                arity(1)?;
                let Expr::Str(path) = &call.args[0] else {
                    return Err(Error::msg(
                        loc,
                        &[b"the first argument of file() is expected to be a string"],
                    ));
                };
                use std::os::unix::ffi::OsStrExt;
                let content = std::fs::read(std::ffi::OsStr::from_bytes(path)).map_err(|e| {
                    Error::msg(
                        loc,
                        &[
                            b"could not read the file `",
                            path,
                            b"`: ",
                            os_reason(&e).as_bytes(),
                        ],
                    )
                })?;
                mem(self.place(content.len() as u64, |m| m.extend_from_slice(&content), loc)?)
            }
            _ => {
                let target = std::str::from_utf8(&name).ok().and_then(Type::from_name);
                let Some(target) = target else {
                    return Err(Error::msg(
                        loc,
                        &[b"Unknown translation time function `", &name, b"`"],
                    ));
                };
                arity(1)?;
                let args = match self.eval_args(&call.args, loc)? {
                    Ok(a) => a,
                    Err(p) => return Ok(Outcome::Pending(p)),
                };
                let word = args[0].word.convert(args[0].ty.repr(), target.repr());
                Ok(Outcome::Value(Value { word, ty: target }))
            }
        }
    }

    #[inline(never)] // stack frame per evaluator hop: see `MAX_EVAL_DEPTH`
    fn eval_binding(&mut self, (s, i): (ScopeId, usize)) -> Result<Outcome> {
        let (loc, name) = {
            let b = &self.scopes[s as usize].bindings[i];
            (b.loc, b.name)
        };
        let state = std::mem::replace(
            &mut self.scopes[s as usize].bindings[i].state,
            State::Evaluating,
        );
        match state {
            State::Unevaluated(expr) => {
                let result = self.eval(&expr, loc);
                let b = &mut self.scopes[s as usize].bindings[i];
                b.state = match &result {
                    Ok(Outcome::Value(v)) => State::Evaluated(*v),
                    _ => State::Unevaluated(expr),
                };
                result
            }
            State::Evaluating => Err(Error::msg(loc, &[b"cycling binding definition."])),
            State::Evaluated(v) => {
                self.scopes[s as usize].bindings[i].state = State::Evaluated(v);
                Ok(Outcome::Value(v))
            }
            State::Deferred => {
                self.scopes[s as usize].bindings[i].state = State::Deferred;
                Ok(Outcome::Pending(Pending { name, loc }))
            }
        }
    }

    // translation

    fn translate_file(&mut self, file: FileId) -> Result<()> {
        let mut lines = Linizer::new(self.sources, file);
        let block = parse_block(self.sources, &mut lines)?;
        expect_no_lines(&mut lines)?;
        self.translate_block(&block)
    }

    /// Two passes: declarations first (labels deferred, constants, natives,
    /// includes, assertions, entry, macros), then code and control flow.
    fn translate_block(&mut self, block: &[Statement]) -> Result<()> {
        let Some(first) = block.first() else {
            return Ok(());
        };
        if self.translate_depth >= MAX_TRANSLATE_DEPTH {
            return Err(Error::new(first.loc, ErrorKind::TranslationTooDeep));
        }
        self.translate_depth += 1;
        let result = self.translate_statements(block);
        self.translate_depth -= 1;
        result
    }

    fn translate_statements(&mut self, block: &[Statement]) -> Result<()> {
        for s in block {
            self.declare(s)?;
        }
        for s in block {
            let loc = s.loc;
            match &s.kind {
                StatementKind::If {
                    condition,
                    then,
                    els,
                } => self.if_statement(condition, then, els, loc)?,
                StatementKind::Scope(body) => {
                    self.push_scope(self.current);
                    self.translate_block(body)?;
                    self.pop_scope();
                }
                StatementKind::For {
                    var,
                    from,
                    to,
                    body,
                } => self.for_statement(*var, from, to, body, loc)?,
                StatementKind::MacroCall { name, args } => self.macro_call(*name, args, loc)?,
                _ => self.emit(s)?,
            }
        }
        Ok(())
    }

    // The statement handlers below are kept out of line so that the frames
    // that recurse into nested blocks stay small: `MAX_TRANSLATE_DEPTH` is
    // sized for them.

    /// First pass: names, includes, assertions, entry and macro definitions.
    #[inline(never)]
    fn declare(&mut self, s: &Statement) -> Result<()> {
        let loc = s.loc;
        match &s.kind {
            StatementKind::Label(name) => self.bind_current(*name, loc, State::Deferred)?,
            StatementKind::Const { name, value } => {
                self.bind_current(*name, loc, State::Unevaluated(value.clone()))?;
            }
            StatementKind::Native(name) => self.native(*name, loc)?,
            StatementKind::Include(path) => self.include(path, loc)?,
            StatementKind::Assert(expr) => {
                let scope = self.pin_current();
                self.asserts.push(Deferred {
                    expr: expr.clone(),
                    loc,
                    scope,
                });
            }
            StatementKind::Error(message) => {
                return Err(Error::msg(loc, &[message]));
            }
            StatementKind::Entry(expr) => self.entry_statement(expr, loc)?,
            StatementKind::MacroDef { name, params, body } => {
                let scope = self.current.expect("a scope is open");
                let bytes = text(self.sources, loc, *name);
                let existing = self.scopes[scope as usize]
                    .macros
                    .iter()
                    .find(|m| text(self.sources, m.loc, m.name) == bytes);
                if let Some(first) = existing {
                    let mut e = Error::msg(
                        loc,
                        &[b"macro with the name `", bytes, b"` is already defined"],
                    );
                    e.note = Some((first.loc, crate::source::Note::MacroHere));
                    return Err(e);
                }
                self.scopes[scope as usize].macros.push(MacroDef {
                    name: *name,
                    params: params.clone(),
                    body: body.clone(),
                    loc,
                    scope,
                });
            }
            StatementKind::MacroCall { .. }
            | StatementKind::Func { .. }
            | StatementKind::For { .. }
            | StatementKind::Scope(_)
            | StatementKind::Emit { .. }
            | StatementKind::If { .. } => {}
        }
        Ok(())
    }

    /// Second pass: instructions and labels.
    #[inline(never)]
    fn emit(&mut self, s: &Statement) -> Result<()> {
        let loc = s.loc;
        match &s.kind {
            StatementKind::Emit { op, operand } => {
                if self.program.len() as u64 >= format::PROGRAM_CAPACITY {
                    return Err(Error::msg(
                        loc,
                        &[
                            b"exceeded the capacity of the program (",
                            format::PROGRAM_CAPACITY.to_string().as_bytes(),
                            b" instructions)",
                        ],
                    ));
                }
                let addr = self.program.len();
                self.program.push(Inst {
                    op: *op,
                    operand: Word::from_u64(0),
                    loc,
                    operand_type: Type::Any,
                });
                if let Some(expr) = operand {
                    let scope = self.pin_current();
                    self.operands.push(DeferredOperand {
                        addr,
                        item: Deferred {
                            expr: expr.clone(),
                            loc,
                            scope,
                        },
                    });
                }
            }
            StatementKind::Label(name) => {
                let bytes = text(self.sources, loc, *name).to_vec();
                let (s, i) = self
                    .resolve(&bytes)
                    .expect("the first pass bound the label");
                let value = Value {
                    word: Word::from_u64(self.program.len() as u64),
                    ty: Type::InstAddr,
                };
                self.scopes[s as usize].bindings[i].state = State::Evaluated(value);
            }
            _ => {}
        }
        Ok(())
    }

    fn native(&mut self, name: Span, loc: Loc) -> Result<()> {
        let bytes = text(self.sources, loc, name);
        // One byte is reserved for the terminator, as in the reference.
        let external =
            ExternalName::new(bytes).filter(|_| bytes.len() < format::NATIVE_NAME_CAPACITY - 1);
        let Some(external) = external else {
            return Err(Error::msg(
                loc,
                &[
                    b"exceed maximum size of the name for a native function. The limit is ",
                    (format::NATIVE_NAME_CAPACITY - 1).to_string().as_bytes(),
                    b".",
                ],
            ));
        };
        if self.externals.len() as u64 >= format::EXTERNALS_CAPACITY {
            return Err(Error::msg(
                loc,
                &[
                    b"exceeded the capacity of native functions (",
                    format::EXTERNALS_CAPACITY.to_string().as_bytes(),
                    b")",
                ],
            ));
        }
        let id = self.externals.len() as u64;
        self.externals.push(external);
        let value = Value {
            word: Word::from_u64(id),
            ty: Type::NativeId,
        };
        self.bind_current(name, loc, State::Evaluated(value))
    }

    fn entry_statement(&mut self, expr: &Expr, loc: Loc) -> Result<()> {
        if let Some(first) = &self.entry_request {
            let mut e = Error::msg(
                loc,
                &[b"entry point has been already set within the same scope!"],
            );
            e.note = Some((first.loc, crate::source::Note::FirstEntry));
            return Err(e);
        }
        let Expr::Binding(name) = expr else {
            return Err(Error::msg(
                loc,
                &[b"only bindings are allowed to be set as entry points for now."],
            ));
        };
        let scope = self.pin_current();
        self.entry_request = Some(DeferredEntry {
            name: *name,
            loc,
            scope,
        });
        Ok(())
    }

    fn include(&mut self, path: &[u8], loc: Loc) -> Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let mut resolved = PathBuf::from(std::ffi::OsStr::from_bytes(path));
        for dir in &self.include_paths {
            let mut candidate = dir.as_os_str().as_bytes().to_vec();
            candidate.push(b'/');
            candidate.extend_from_slice(path);
            let candidate = PathBuf::from(std::ffi::OsString::from(std::ffi::OsStr::from_bytes(
                &candidate,
            )));
            if candidate.metadata().is_ok_and(|m| m.is_file()) {
                resolved = candidate;
                break;
            }
        }
        if self.include_level >= MAX_INCLUDE_DEPTH {
            return Err(Error::msg(
                loc,
                &[
                    b"include depth limit of ",
                    MAX_INCLUDE_DEPTH.to_string().as_bytes(),
                    b" exceeded by `",
                    path,
                    b"`",
                ],
            ));
        }
        let file = match self.loaded.get(&resolved) {
            Some(&id) => id,
            None => {
                let id = self.sources.load(&resolved).map_err(|e| {
                    Error::msg(
                        loc,
                        &[
                            b"could not read file `",
                            resolved.as_os_str().as_bytes(),
                            b"`: ",
                            os_reason(&e).as_bytes(),
                        ],
                    )
                })?;
                self.loaded.insert(resolved, id);
                id
            }
        };
        self.include_level += 1;
        let result = self.translate_file(file);
        self.include_level -= 1;
        result
    }

    fn ambiguous(&self, what: &str, loc: Loc, p: Pending, tail: &'static str) -> Error {
        let name = text(self.sources, p.loc, p.name);
        let mut e = Error::msg(
            loc,
            &[
                b"the ",
                what.as_bytes(),
                b" depends on the ambiguous value of a label `",
                name,
                b"` which could be offset by the ",
                what.as_bytes(),
                b" itself.",
            ],
        );
        e.extra.push(Extra::At {
            loc: p.loc,
            level: "ERROR",
            text: [
                b"the value of label `".as_slice(),
                name,
                b"` is ambiguous, because of the ",
                what.as_bytes(),
                b" defined above it.",
            ]
            .concat()
            .into(),
        });
        e.extra.push(Extra::Raw(tail));
        e
    }

    fn if_statement(&mut self, cond: &Expr, then: &Block, els: &Block, loc: Loc) -> Result<()> {
        let v = match self.eval(cond, loc)? {
            Outcome::Value(v) => v,
            Outcome::Pending(p) => {
                return Err(self.ambiguous("%if block", loc, p, "\n    NOTE: To resolve this circular dependency try to define the label before the %if block that depends on it.\n"));
            }
        };
        if v.ty != Type::Bool {
            return Err(Error::msg(
                loc,
                &[
                    b"TYPE CHECK ERROR! Expected type `",
                    Type::Bool.name().as_bytes(),
                    b"`, but got `",
                    v.ty.name().as_bytes(),
                    b"`",
                ],
            ));
        }
        let branch = if v.word.as_u64() != 0 { then } else { els };
        if !branch.is_empty() {
            self.push_scope(self.current);
            self.translate_block(branch)?;
            self.pop_scope();
        }
        Ok(())
    }

    fn for_statement(
        &mut self,
        var: Span,
        from: &Expr,
        to: &Expr,
        body: &Block,
        loc: Loc,
    ) -> Result<()> {
        let tail = "\n    NOTE: To resolve this circular dependency try to define the label before the %for block that depends on it.\n";
        let bound = |this: &mut Self, e: &Expr| match this.eval(e, loc)? {
            Outcome::Value(v) => Ok(v.word.as_i64()),
            Outcome::Pending(p) => Err(this.ambiguous("%for block", loc, p, tail)),
        };
        let from = bound(self, from)?;
        let to = bound(self, to)?;
        for i in from..=to {
            self.push_scope(self.current);
            let value = Value {
                word: Word::from_i64(i),
                ty: Type::UnsignedInt,
            };
            self.bind_current(var, loc, State::Evaluated(value))?;
            self.translate_block(body)?;
            self.pop_scope();
        }
        Ok(())
    }

    fn macro_call(&mut self, name: Span, args: &[Expr], loc: Loc) -> Result<()> {
        let (body, call_scope, saved) = self.enter_macro(name, args, loc)?;
        self.current = Some(call_scope);
        self.macro_depth += 1;
        let result = self.translate_block(&body);
        self.macro_depth -= 1;
        self.current = saved;
        result?;
        self.release(call_scope);
        Ok(())
    }

    /// Binds the arguments of a macro call in a new scope under the macro's
    /// definition scope. Kept out of line so that `macro_call`, which recurses,
    /// has a small frame.
    #[inline(never)]
    fn enter_macro(
        &mut self,
        name: Span,
        args: &[Expr],
        loc: Loc,
    ) -> Result<(Rc<Block>, ScopeId, Option<ScopeId>)> {
        let bytes = text(self.sources, loc, name).to_vec();
        let Some((ms, mi)) = self.resolve_macro(&bytes) else {
            return Err(Error::msg(loc, &[b"macro `", &bytes, b"` is not defined"]));
        };
        let (params, body, def_loc, def_scope, def_name) = {
            let m = &self.scopes[ms as usize].macros[mi];
            (m.params.clone(), m.body.clone(), m.loc, m.scope, m.name)
        };
        let saved = self.current;
        let call_scope = self.push_scope(Some(def_scope));
        self.current = saved;
        for (param, arg) in params.iter().zip(args) {
            let v = match self.eval(arg, loc)? {
                Outcome::Value(v) => v,
                Outcome::Pending(p) => {
                    let label = text(self.sources, p.loc, p.name);
                    let mut e = Error::msg(
                        loc,
                        &[
                            b"the macro call `",
                            &bytes,
                            b"` depends on the ambiguous value of a label `",
                            label,
                            b"` which could be offset by the macro call itself when it's expanded.",
                        ],
                    );
                    e.extra.push(Extra::At {
                        loc: p.loc,
                        level: "ERROR",
                        text: [
                            b"the value of label `".as_slice(),
                            label,
                            b"` is ambiguous, because of the macro call `",
                            &bytes,
                            b"` defined above it.",
                        ]
                        .concat()
                        .into(),
                    });
                    e.extra.push(Extra::Raw("\n    NOTE: To resolve this circular dependency try to define the label before the macro call that depends on it.\n"));
                    return Err(e);
                }
            };
            self.bind(call_scope, *param, def_loc, State::Evaluated(v))?;
        }
        if args.len() != params.len() {
            let mut e = Error::msg(
                loc,
                &[
                    b"provided ",
                    args.len().to_string().as_bytes(),
                    b" arguments to the `",
                    &bytes,
                    b"` macro call",
                ],
            );
            e.extra.push(Extra::At {
                loc: def_loc,
                level: "ERROR",
                text: [
                    b"but the macro definition of `".as_slice(),
                    text(self.sources, def_loc, def_name),
                    b"` expected ",
                    params.len().to_string().as_bytes(),
                    b" arguments",
                ]
                .concat()
                .into(),
            });
            return Err(e);
        }
        if self.macro_depth >= MAX_MACRO_DEPTH {
            self.current = saved;
            return Err(Error::new(loc, ErrorKind::MacroTooDeep));
        }
        Ok((body, call_scope, saved))
    }
}
