//! Code generation: a Bang module to a BM program.
//!
//! Globals live in the memory image, locals in a software stack in the same
//! memory (a frame pointer is kept in a global cell), and the BM data stack
//! carries only expression temporaries, call arguments and return addresses.
//! Procedures return nothing. The generated code and the diagnostics follow
//! the reference compiler.

use std::collections::HashMap;

use bm::format::{MEMORY_CAPACITY, PROGRAM_CAPACITY};
use bm::{ExternalName, Op, Program, RawInst};

use crate::diag::{Diag, Error, Level, Loc, Result};
use crate::lexer::Kind;
use crate::parser::{
    Assign, Binary, BinaryKind, Block, Expr, ExprKind, For, Funcall, If, Param, ProcDef, Stmt, Top,
    Var, VarDef,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Void,
    I64,
    U8,
    Bool,
    Ptr,
}

impl Type {
    const ALL: [Type; 5] = [Type::Void, Type::I64, Type::U8, Type::Bool, Type::Ptr];

    pub fn name(self) -> &'static str {
        match self {
            Type::Void => "void",
            Type::I64 => "i64",
            Type::U8 => "u8",
            Type::Bool => "bool",
            Type::Ptr => "ptr",
        }
    }

    /// Size in memory.
    fn size(self) -> u64 {
        match self {
            Type::Void => 0,
            Type::U8 => 1,
            Type::I64 | Type::Bool | Type::Ptr => 8,
        }
    }

    fn read(self) -> Op {
        match self {
            Type::Void => Op::Nop,
            Type::I64 => Op::Read64I,
            Type::U8 => Op::Read8U,
            Type::Bool | Type::Ptr => Op::Read64U,
        }
    }

    fn write(self) -> Op {
        match self {
            Type::Void => Op::Nop,
            Type::U8 => Op::Write8,
            Type::I64 | Type::Bool | Type::Ptr => Op::Write64,
        }
    }

    fn by_name(loc: Loc, name: &[u8]) -> Result<Type> {
        Type::ALL
            .into_iter()
            .find(|t| t.name().as_bytes() == name)
            .ok_or_else(|| {
                Diag::error(
                    loc,
                    format!("`{}` is not a valid type", String::from_utf8_lossy(name)),
                )
                .into()
            })
    }

    /// The instruction and result type of `kind` on two operands of this type.
    fn binary(self, kind: BinaryKind) -> Option<(Op, Type)> {
        use BinaryKind as B;
        let (arith, cmp) = match self {
            Type::Void => return None,
            Type::Bool => {
                return match kind {
                    B::And => Some((Op::AndB, Type::Bool)),
                    B::Or => Some((Op::OrB, Type::Bool)),
                    _ => None,
                };
            }
            Type::I64 => (
                [Op::PlusI, Op::MinusI, Op::MultI],
                [Op::LtI, Op::GeI, Op::NeI, Op::EqI],
            ),
            Type::U8 | Type::Ptr => (
                [Op::PlusI, Op::MinusI, Op::MultU],
                [Op::LtU, Op::GeU, Op::NeU, Op::EqU],
            ),
        };
        Some(match kind {
            B::Plus => (arith[0], self),
            B::Minus => (arith[1], self),
            B::Mult => (arith[2], self),
            B::Lt => (cmp[0], Type::Bool),
            B::Ge => (cmp[1], Type::Bool),
            B::Ne => (cmp[2], Type::Bool),
            B::Eq => (cmp[3], Type::Bool),
            B::And | B::Or => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Storage {
    /// `addr` is an absolute address.
    Static,
    /// `addr` is the distance below the frame pointer.
    Stack,
}

#[derive(Clone, Copy, Debug)]
struct Variable {
    loc: Loc,
    ty: Type,
    storage: Storage,
    addr: u64,
}

#[derive(Debug, Default)]
struct Scope<'a> {
    vars: Vec<Variable>,
    index: HashMap<&'a [u8], usize>,
}

#[derive(Debug)]
struct Proc<'m, 'a> {
    loc: Loc,
    params: &'m [Param<'a>],
    addr: u64,
}

/// The type of an expression, where its code starts, and where it is.
#[derive(Clone, Copy, Debug)]
struct Compiled {
    addr: u64,
    ty: Type,
    loc: Loc,
}

/// A finished compilation.
#[derive(Debug)]
pub struct Output {
    pub program: Program,
    /// Warnings and notes, in the order they were found.
    pub diagnostics: Vec<Diag>,
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Size of the local variable stack in bytes.
    pub stack_size: u64,
    pub warnings_as_errors: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            stack_size: DEFAULT_STACK_SIZE,
            warnings_as_errors: false,
        }
    }
}

pub const DEFAULT_STACK_SIZE: u64 = 4096;

/// The `write` native is declared first, so its id is 0.
const WRITE_ID: u64 = 0;

struct Compiler<'m, 'a> {
    insts: Vec<RawInst>,
    memory: Vec<u8>,
    scopes: Vec<Scope<'a>>,
    /// Bytes of locals live in the current procedure.
    frame_size: u64,
    procs: Vec<Proc<'m, 'a>>,
    proc_index: HashMap<&'a [u8], usize>,
    /// Address of the cell that holds the frame pointer.
    frame_cell: u64,
    warnings_as_errors: bool,
    diagnostics: Vec<Diag>,
    /// Where a capacity error is reported: the construct compiled last.
    at: Option<Loc>,
    entry: u64,
}

/// Compiles a module. On failure the error holds every diagnostic, the
/// warnings found before it first.
pub fn compile<'a>(module: &[Top<'a>], options: Options) -> std::result::Result<Output, Error> {
    let mut compiler = Compiler {
        insts: Vec::new(),
        memory: Vec::new(),
        scopes: Vec::new(),
        frame_size: 0,
        procs: Vec::new(),
        proc_index: HashMap::new(),
        frame_cell: 0,
        warnings_as_errors: options.warnings_as_errors,
        diagnostics: Vec::new(),
        at: None,
        entry: 0,
    };
    match compiler.run(module, options.stack_size) {
        Ok(()) => {
            let memory_capacity = compiler.memory.len() as u64;
            let name = ExternalName::new(b"write").expect("a short name fits");
            Ok(Output {
                program: Program {
                    entry: compiler.entry,
                    insts: compiler.insts,
                    memory: compiler.memory,
                    memory_capacity,
                    externals: vec![name],
                },
                diagnostics: compiler.diagnostics,
            })
        }
        Err(Error(fatal)) => {
            let mut all = compiler.diagnostics;
            all.extend(fatal);
            Err(Error(all))
        }
    }
}

/// Little-endian bytes of `value`, for the memory image.
fn word(value: u64) -> [u8; 8] {
    value.to_le_bytes()
}

impl<'m, 'a> Compiler<'m, 'a> {
    fn run(&mut self, module: &'m [Top<'a>], stack_size: u64) -> Result<()> {
        self.zeroes(stack_size)?;
        // The frame pointer starts at the top of the local stack, which grows down.
        self.frame_cell = self.push_data(&word(stack_size))?;
        self.scopes.push(Scope::default());
        for top in module {
            match top {
                Top::Proc(def) => self.proc_def(def)?,
                Top::Var(def) => self.var_def(def, Storage::Static)?,
            }
        }
        self.entry = self.here();
        self.entry_point()?;
        self.heap_base()?;
        self.scopes.pop();
        Ok(())
    }

    fn capacity_error(&self, message: String) -> Error {
        match self.at {
            Some(loc) => Diag::error(loc, message).into(),
            None => Diag::bare(message).into(),
        }
    }

    fn push(&mut self, op: Op, operand: u64) -> Result<u64> {
        if self.insts.len() as u64 >= PROGRAM_CAPACITY {
            return Err(self.capacity_error(format!(
                "exceeded the capacity of the program ({PROGRAM_CAPACITY} instructions)"
            )));
        }
        self.insts.push(RawInst {
            op: op as u32,
            operand,
        });
        Ok(self.insts.len() as u64 - 1)
    }

    /// Appends `bytes` to the memory image and returns their address.
    fn push_data(&mut self, bytes: &[u8]) -> Result<u64> {
        let addr = self.memory.len() as u64;
        if (bytes.len() as u64).saturating_add(addr) > MEMORY_CAPACITY {
            return Err(self.capacity_error(format!(
                "exceeded the capacity of the memory image ({MEMORY_CAPACITY} bytes)"
            )));
        }
        self.memory.extend_from_slice(bytes);
        Ok(addr)
    }

    fn zeroes(&mut self, size: u64) -> Result<u64> {
        let addr = self.push_data(&[])?;
        if size > MEMORY_CAPACITY - addr {
            return Err(self.capacity_error(format!(
                "exceeded the capacity of the memory image ({MEMORY_CAPACITY} bytes)"
            )));
        }
        self.memory.resize(self.memory.len() + size as usize, 0);
        Ok(addr)
    }

    fn patch(&mut self, inst: u64, operand: u64) {
        self.insts[inst as usize].operand = operand;
    }

    fn here(&self) -> u64 {
        self.insts.len() as u64
    }

    fn lookup(&self, name: &[u8]) -> Option<Variable> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.index.get(name).map(|&i| s.vars[i]))
    }

    fn push_scope(&mut self) {
        self.scopes.push(Scope::default());
    }

    /// Leaves a scope, releasing its locals.
    fn pop_scope(&mut self) {
        let scope = self.scopes.pop().expect("scopes are balanced");
        let released: u64 = scope
            .vars
            .iter()
            .filter(|v| v.storage == Storage::Stack)
            .map(|v| v.ty.size())
            .sum();
        self.frame_size -= released;
    }

    fn typed_read(&mut self, ty: Type) -> Result<()> {
        self.push(ty.read(), 0).map(drop)
    }

    fn typed_write(&mut self, ty: Type) -> Result<()> {
        self.push(ty.write(), 0).map(drop)
    }

    /// Leaves the address of `var` on the stack.
    fn var_addr(&mut self, var: Variable) -> Result<()> {
        match var.storage {
            Storage::Static => {
                self.push(Op::Push, var.addr)?;
            }
            Storage::Stack => {
                self.read_frame()?;
                self.push(Op::Push, var.addr)?;
                self.push(Op::MinusI, 0)?;
            }
        }
        Ok(())
    }

    fn read_frame(&mut self) -> Result<()> {
        self.push(Op::Push, self.frame_cell)?;
        self.push(Op::Read64U, 0).map(drop)
    }

    /// Stores the value on top of the stack as the frame pointer.
    fn write_frame(&mut self) -> Result<()> {
        self.push(Op::Push, self.frame_cell)?;
        self.push(Op::Swap, 1)?;
        self.push(Op::Write64, 0).map(drop)
    }

    fn new_frame(&mut self) -> Result<()> {
        // The new frame starts below the live locals, and its first cell
        // holds the caller's frame pointer.
        self.read_frame()?;
        self.push(Op::Push, self.frame_size)?;
        self.push(Op::MinusI, 0)?;
        self.push(Op::Push, Type::Ptr.size())?;
        self.push(Op::MinusI, 0)?;
        self.push(Op::Dup, 0)?;
        self.read_frame()?;
        self.push(Op::Write64, 0)?;
        self.write_frame()
    }

    fn pop_frame(&mut self) -> Result<()> {
        self.read_frame()?;
        self.push(Op::Read64U, 0)?;
        self.write_frame()
    }

    /// Defines a variable in the current scope; stack variables get their
    /// slot, static ones their memory.
    fn define(&mut self, loc: Loc, name: &'a [u8], ty: Type, storage: Storage) -> Result<Variable> {
        let shown = String::from_utf8_lossy(name);
        if ty == Type::Void {
            return Err(Diag::error(
                loc,
                format!("defining variables with type {} is not allowed", ty.name()),
            )
            .into());
        }
        let scope = self.scopes.last().expect("a scope is open");
        if let Some(&i) = scope.index.get(name) {
            return Err(Error(vec![
                Diag::error(loc, format!("variable `{shown}` is already defined")),
                Diag::error(scope.vars[i].loc, "the first definition is located here"),
            ]));
        }
        if let Some(shadowed) = self.lookup(name) {
            let level = if self.warnings_as_errors {
                Level::Error
            } else {
                Level::Warning
            };
            let warning = Diag::new(
                loc,
                level,
                format!("variable `{shown}` is shadowing another variable with the same name"),
            );
            let note = Diag::new(
                shadowed.loc,
                Level::Note,
                "the shadowed variable is located here",
            );
            if self.warnings_as_errors {
                return Err(Error(vec![warning, note]));
            }
            self.diagnostics.extend([warning, note]);
        }
        let addr = match storage {
            Storage::Static => self.zeroes(ty.size())?,
            Storage::Stack => {
                self.frame_size += ty.size();
                self.frame_size
            }
        };
        let var = Variable {
            loc,
            ty,
            storage,
            addr,
        };
        let scope = self.scopes.last_mut().expect("a scope is open");
        scope.index.insert(name, scope.vars.len());
        scope.vars.push(var);
        Ok(var)
    }

    fn var_def(&mut self, def: &VarDef<'a>, storage: Storage) -> Result<()> {
        self.at = Some(def.loc);
        let ty = Type::by_name(def.loc, def.type_name)?;
        let var = self.define(def.loc, def.name, ty, storage)?;
        match storage {
            Storage::Static => {
                if def.init.is_some() {
                    return Err(Diag::error(
                        def.loc,
                        "global variables cannot be initialized at the moment",
                    )
                    .into());
                }
            }
            Storage::Stack => {
                if let Some(init) = &def.init {
                    self.var_addr(var)?;
                    let value = self.expr(init)?;
                    if value.ty != var.ty {
                        return Err(assign_mismatch(def.loc, value.ty, var.ty));
                    }
                    self.typed_write(value.ty)?;
                }
            }
        }
        Ok(())
    }

    fn proc_def(&mut self, def: &'m ProcDef<'a>) -> Result<()> {
        self.at = Some(def.loc);
        if let Some(&i) = self.proc_index.get(def.name) {
            return Err(Error(vec![
                Diag::error(
                    def.loc,
                    format!(
                        "procedure `{}` is already defined",
                        String::from_utf8_lossy(def.name)
                    ),
                ),
                Diag::new(
                    self.procs[i].loc,
                    Level::Note,
                    "the first definition is located here",
                ),
            ]));
        }
        self.proc_index.insert(def.name, self.procs.len());
        self.procs.push(Proc {
            loc: def.loc,
            params: &def.params,
            addr: self.here(),
        });

        self.push_scope();
        // The caller left the arguments on the stack, last on top.
        for param in def.params.iter().rev() {
            let ty = Type::by_name(param.loc, param.type_name)?;
            let var = self.define(param.loc, param.name, ty, Storage::Stack)?;
            self.push(Op::Swap, 1)?;
            self.var_addr(var)?;
            self.push(Op::Swap, 1)?;
            self.typed_write(var.ty)?;
        }
        self.block(&def.body)?;
        self.pop_scope();
        self.push(Op::Ret, 0).map(drop)
    }

    fn entry_point(&mut self) -> Result<()> {
        let Some(&i) = self.proc_index.get(b"main".as_slice()) else {
            return Err(Diag::bare(
                "could not find the entry point procedure `main`. Please make sure it is defined.",
            )
            .into());
        };
        let addr = self.procs[i].addr;
        self.push(Op::Call, addr)?;
        self.push(Op::Halt, 0).map(drop)
    }

    /// Points the special global `heap_base` at the end of the memory image.
    fn heap_base(&mut self) -> Result<()> {
        let Some(var) = self.lookup(b"heap_base") else {
            return Ok(());
        };
        if var.ty != Type::Ptr {
            return Err(Diag::error(
                var.loc,
                format!(
                    "the special `heap_base` variable is expected to be of type `{}` but it was defined as type `{}`",
                    Type::Ptr.name(),
                    var.ty.name()
                ),
            )
            .into());
        }
        let base = word(self.memory.len() as u64);
        let at = var.addr as usize;
        self.memory[at..at + base.len()].copy_from_slice(&base);
        Ok(())
    }

    fn block(&mut self, block: &Block<'a>) -> Result<()> {
        block.iter().try_for_each(|s| self.stmt(s))
    }

    fn scoped_block(&mut self, block: &Block<'a>) -> Result<()> {
        self.push_scope();
        self.block(block)?;
        self.pop_scope();
        Ok(())
    }

    fn stmt(&mut self, stmt: &Stmt<'a>) -> Result<()> {
        match stmt {
            Stmt::Expr(expr) => {
                if self.expr(expr)?.ty != Type::Void {
                    self.push(Op::Drop, 0)?;
                }
                Ok(())
            }
            Stmt::If(s) => self.if_stmt(s),
            Stmt::Assign(s) => self.assign(s),
            Stmt::While(s) => self.while_loop(s.loc, &s.condition, &s.body, None),
            Stmt::VarDef(def) => self.var_def(def, Storage::Stack),
            Stmt::For(s) => self.for_loop(s),
        }
    }

    fn condition(&mut self, loc: Loc, condition: &Expr<'a>) -> Result<Compiled> {
        let compiled = self.expr(condition)?;
        if compiled.ty != Type::Bool {
            return Err(Diag::error(
                loc,
                format!(
                    "expected type `{}` but got `{}`",
                    Type::Bool.name(),
                    compiled.ty.name()
                ),
            )
            .into());
        }
        Ok(compiled)
    }

    fn if_stmt(&mut self, s: &If<'a>) -> Result<()> {
        self.at = Some(s.loc);
        self.condition(s.loc, &s.condition)?;
        self.push(Op::Not, 0)?;
        let to_else = self.push(Op::JmpIf, 0)?;
        self.scoped_block(&s.then)?;
        let to_end = self.push(Op::Jmp, 0)?;
        let else_addr = self.here();
        self.scoped_block(&s.otherwise)?;
        let end = self.here();
        self.patch(to_else, else_addr);
        self.patch(to_end, end);
        Ok(())
    }

    /// `extra` runs at the end of every iteration, in the body's scope.
    fn while_loop(
        &mut self,
        loc: Loc,
        condition: &Expr<'a>,
        body: &Block<'a>,
        extra: Option<&Stmt<'a>>,
    ) -> Result<()> {
        self.at = Some(loc);
        let condition = self.condition(loc, condition)?;
        self.push(Op::Not, 0)?;
        let to_end = self.push(Op::JmpIf, 0)?;
        self.push_scope();
        self.block(body)?;
        if let Some(extra) = extra {
            self.stmt(extra)?;
        }
        self.pop_scope();
        self.push(Op::Jmp, condition.addr)?;
        let end = self.here();
        self.patch(to_end, end);
        Ok(())
    }

    /// `for i: T in low..high { body }` is `i = low; while i < high { body; i = i + 1 }`
    /// with every part located at the `for`.
    fn for_loop(&mut self, f: &For<'a>) -> Result<()> {
        self.at = Some(f.loc);
        self.push_scope();
        let ty = Type::by_name(f.loc, f.iter_type_name)?;
        let iter = self.define(f.loc, f.iter_name, ty, Storage::Stack)?;
        let low = self.expr(&f.low)?;
        check(low, ty)?;
        self.var_addr(iter)?;
        self.push(Op::Swap, 1)?;
        self.typed_write(ty)?;

        let read_iter = || {
            Expr::new(
                f.loc,
                ExprKind::Var(Var {
                    loc: f.loc,
                    name: f.iter_name,
                }),
            )
        };
        let binary = |kind, lhs, rhs| {
            Expr::new(
                f.loc,
                ExprKind::Binary(Box::new(Binary {
                    loc: f.loc,
                    kind,
                    lhs,
                    rhs,
                })),
            )
        };
        let condition = binary(BinaryKind::Lt, read_iter(), f.high.clone());
        let one = Expr::new(f.loc, ExprKind::Int(1));
        let increment = Stmt::Assign(Assign {
            loc: f.loc,
            name: f.iter_name,
            value: binary(BinaryKind::Plus, read_iter(), one),
        });
        self.while_loop(f.loc, &condition, &f.body, Some(&increment))?;
        self.pop_scope();
        Ok(())
    }

    fn assign(&mut self, s: &Assign<'a>) -> Result<()> {
        self.at = Some(s.loc);
        let Some(var) = self.lookup(s.name) else {
            return Err(Diag::error(
                s.loc,
                format!(
                    "cannot assign non-existing variable `{}`",
                    String::from_utf8_lossy(s.name)
                ),
            )
            .into());
        };
        self.var_addr(var)?;
        let value = self.expr(&s.value)?;
        if value.ty != var.ty {
            return Err(assign_mismatch(s.loc, value.ty, var.ty));
        }
        self.typed_write(value.ty)
    }

    fn expr(&mut self, expr: &Expr<'a>) -> Result<Compiled> {
        self.at = Some(expr.loc);
        let addr = self.here();
        let ty = match &expr.kind {
            ExprKind::Str(text) => {
                let at = self.push_data(text)?;
                self.push(Op::Push, at)?;
                self.push(Op::Push, text.len() as u64)?;
                // Strings have no type of their own.
                Type::I64
            }
            ExprKind::Funcall(call) => self.funcall(call)?,
            ExprKind::Bool(value) => {
                self.push(Op::Push, u64::from(*value))?;
                Type::Bool
            }
            ExprKind::Int(value) => {
                self.push(Op::Push, *value as u64)?;
                Type::I64
            }
            ExprKind::Var(var) => {
                let Some(found) = self.lookup(var.name) else {
                    return Err(Diag::error(
                        var.loc,
                        format!(
                            "could not read non-existing variable `{}`",
                            String::from_utf8_lossy(var.name)
                        ),
                    )
                    .into());
                };
                self.var_addr(found)?;
                self.typed_read(found.ty)?;
                found.ty
            }
            ExprKind::Binary(binary) => self.binary(binary)?,
        };
        Ok(Compiled {
            addr,
            ty,
            loc: expr.loc,
        })
    }

    /// A chain `a + b + c` nests to the left. It is compiled from the
    /// innermost operand outwards, in the order the recursion would take,
    /// so that its length does not use the stack.
    fn binary(&mut self, outer: &Binary<'a>) -> Result<Type> {
        let mut spine = vec![outer];
        let mut innermost = &outer.lhs;
        while let ExprKind::Binary(b) = &innermost.kind {
            spine.push(b);
            innermost = &b.lhs;
        }
        let mut lhs = self.expr(innermost)?;
        for b in spine.into_iter().rev() {
            let rhs = self.expr(&b.rhs)?;
            lhs.ty = self.apply(b, lhs.ty, rhs.ty)?;
        }
        Ok(lhs.ty)
    }

    /// The instruction of `b` on operands of the given types.
    fn apply(&mut self, b: &Binary<'a>, lhs: Type, rhs: Type) -> Result<Type> {
        let op = Kind::name(b.kind.token());
        if lhs != rhs {
            return Err(Diag::error(
                b.loc,
                format!(
                    "LHS of `{op}` has type `{}` but RHS has type `{}`",
                    lhs.name(),
                    rhs.name()
                ),
            )
            .into());
        }
        let Some((inst, result)) = lhs.binary(b.kind) else {
            return Err(Diag::error(
                b.loc,
                format!(
                    "binary operation `{op}` does not exist for type `{}`",
                    lhs.name()
                ),
            )
            .into());
        };
        self.at = Some(b.loc);
        self.push(inst, 0)?;
        Ok(result)
    }

    fn funcall(&mut self, call: &Funcall<'a>) -> Result<Type> {
        match call.name {
            b"write" => {
                expect_arity(call, 1)?;
                self.expr(&call.args[0])?;
                self.push(Op::Native, WRITE_ID)?;
                Ok(Type::Void)
            }
            b"ptr" => self.builtin_ptr(call),
            b"write_ptr" => {
                expect_arity(call, 2)?;
                let buffer = self.expr(&call.args[0])?;
                check(buffer, Type::Ptr)?;
                let size = self.expr(&call.args[1])?;
                check(size, Type::I64)?;
                self.push(Op::Native, WRITE_ID)?;
                Ok(Type::Void)
            }
            b"cast" => self.builtin_cast(call),
            b"store_ptr" => self.builtin_store(call),
            b"load_ptr" => self.builtin_load(call),
            b"halt" => {
                expect_arity(call, 0)?;
                self.push(Op::Halt, 0)?;
                Ok(Type::Void)
            }
            _ => {
                self.user_call(call)?;
                Ok(Type::Void)
            }
        }
    }

    fn builtin_ptr(&mut self, call: &Funcall<'a>) -> Result<Type> {
        expect_arity(call, 1)?;
        let ExprKind::Var(arg) = &call.args[0].kind else {
            return Err(Diag::error(
                call.loc,
                "expected variable name as the argument of `ptr` function",
            )
            .into());
        };
        // The reference dereferences a null pointer here.
        let Some(var) = self.lookup(arg.name) else {
            return Err(missing_address(arg));
        };
        self.var_addr(var)?;
        Ok(Type::Ptr)
    }

    /// `cast(type, value)` changes the type only: no instruction is emitted.
    fn builtin_cast(&mut self, call: &Funcall<'a>) -> Result<Type> {
        expect_arity(call, 2)?;
        let ty = type_argument(&call.args[0])?;
        let value = self.expr(&call.args[1])?;
        match (value.ty, ty) {
            (Type::I64, Type::Ptr | Type::U8) | (Type::U8, Type::Ptr) => Ok(ty),
            _ => Err(bad_cast(call.loc, value.ty, ty)),
        }
    }

    fn builtin_store(&mut self, call: &Funcall<'a>) -> Result<Type> {
        expect_arity(call, 3)?;
        let ty = type_argument(&call.args[0])?;
        if ty == Type::Void {
            return Err(void_access(call.loc, "store"));
        }
        let ptr = self.expr(&call.args[1])?;
        check(ptr, Type::Ptr)?;
        let value = self.expr(&call.args[2])?;
        check(value, ty)?;
        self.typed_write(ty)?;
        Ok(Type::Void)
    }

    fn builtin_load(&mut self, call: &Funcall<'a>) -> Result<Type> {
        expect_arity(call, 2)?;
        let ty = type_argument(&call.args[0])?;
        if ty == Type::Void {
            return Err(void_access(call.loc, "load"));
        }
        let ptr = self.expr(&call.args[1])?;
        check(ptr, Type::Ptr)?;
        self.typed_read(ty)?;
        Ok(ty)
    }

    fn user_call(&mut self, call: &Funcall<'a>) -> Result<()> {
        let Some(&i) = self.proc_index.get(call.name) else {
            return Err(Diag::error(
                call.loc,
                format!("unknown function `{}`", String::from_utf8_lossy(call.name)),
            )
            .into());
        };
        let (params, addr) = (self.procs[i].params, self.procs[i].addr);
        if params.len() != call.args.len() {
            // The reference ends this message with a line break of its own.
            return Err(Diag::error(
                call.loc,
                format!(
                    "Function `{}` expects {} amount of arguments but got {}\n",
                    String::from_utf8_lossy(call.name),
                    params.len(),
                    call.args.len()
                ),
            )
            .into());
        }
        for (param, arg) in params.iter().zip(&call.args) {
            let value = self.expr(arg)?;
            let ty = Type::by_name(param.loc, param.type_name)?;
            check(value, ty)?;
        }
        self.new_frame()?;
        self.push(Op::Call, addr)?;
        self.pop_frame()
    }
}

fn assign_mismatch(loc: Loc, value: Type, var: Type) -> Error {
    Diag::error(
        loc,
        format!(
            "cannot assign expression of type `{}` to a variable of type `{}`",
            value.name(),
            var.name()
        ),
    )
    .into()
}

fn check(value: Compiled, expected: Type) -> Result<()> {
    if value.ty != expected {
        return Err(Diag::error(
            value.loc,
            format!(
                "expected type `{}` but `{}`",
                expected.name(),
                value.ty.name()
            ),
        )
        .into());
    }
    Ok(())
}

fn expect_arity(call: &Funcall<'_>, expected: usize) -> Result<()> {
    if call.args.len() != expected {
        return Err(Diag::error(
            call.loc,
            format!(
                "function `{}` expects {expected} amount of arguments but provided {}",
                String::from_utf8_lossy(call.name),
                call.args.len()
            ),
        )
        .into());
    }
    Ok(())
}

/// An argument that names a type, written as a variable read.
fn type_argument(arg: &Expr<'_>) -> Result<Type> {
    let ExprKind::Var(var) = &arg.kind else {
        return Err(Diag::error(arg.loc, "expected type name").into());
    };
    Type::by_name(arg.loc, var.name)
}

fn missing_address(var: &Var<'_>) -> Error {
    Diag::error(
        var.loc,
        format!(
            "could not take the address of non-existing variable `{}`",
            String::from_utf8_lossy(var.name)
        ),
    )
    .into()
}

fn bad_cast(loc: Loc, from: Type, to: Type) -> Error {
    Diag::error(
        loc,
        format!(
            "can't convert value of type `{}` to `{}`",
            from.name(),
            to.name()
        ),
    )
    .into()
}

fn void_access(loc: Loc, verb: &str) -> Error {
    Diag::error(loc, format!("cannot {verb} `{}` types", Type::Void.name())).into()
}
