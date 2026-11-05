//! Syntax tree and parser.
//!
//! Binary operators have four precedence levels, all left-associative:
//! `&&` and `||` bind loosest, then `<`, `>=`, `!=`, `==`, then `+`, `-`,
//! then `*`. There are no unary operators.

use crate::diag::{Diag, Error, Loc, Result};
use crate::lexer::{Kind, Lexer, Token, with_byte};

/// Blocks may nest this deep, and so may parentheses and call arguments, each
/// counted on its own. The reference recurses without a bound and overflows
/// its stack on hostile input.
pub const MAX_NESTING: usize = 128;

/// Height of an expression tree. A long chain such as `a + a + ...` is as
/// deep as it is long, so the tree is bounded as well as the nesting.
pub const MAX_HEIGHT: u32 = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryKind {
    Plus,
    Minus,
    Mult,
    Lt,
    Ge,
    Ne,
    And,
    Or,
    Eq,
}

impl BinaryKind {
    pub fn token(self) -> Kind {
        match self {
            BinaryKind::Plus => Kind::Plus,
            BinaryKind::Minus => Kind::Minus,
            BinaryKind::Mult => Kind::Mult,
            BinaryKind::Lt => Kind::Lt,
            BinaryKind::Ge => Kind::Ge,
            BinaryKind::Ne => Kind::Ne,
            BinaryKind::And => Kind::And,
            BinaryKind::Or => Kind::Or,
            BinaryKind::Eq => Kind::EqEq,
        }
    }

    fn of_token(kind: Kind) -> Option<(BinaryKind, u8)> {
        Some(match kind {
            Kind::And => (BinaryKind::And, 0),
            Kind::Or => (BinaryKind::Or, 0),
            Kind::Lt => (BinaryKind::Lt, 1),
            Kind::Ge => (BinaryKind::Ge, 1),
            Kind::Ne => (BinaryKind::Ne, 1),
            Kind::EqEq => (BinaryKind::Eq, 1),
            Kind::Plus => (BinaryKind::Plus, 2),
            Kind::Minus => (BinaryKind::Minus, 2),
            Kind::Mult => (BinaryKind::Mult, 3),
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Expr<'a> {
    /// A binary operation sits at its operator.
    pub loc: Loc,
    pub kind: ExprKind<'a>,
    height: u32,
}

#[derive(Clone, Debug)]
pub enum ExprKind<'a> {
    Str(Vec<u8>),
    Bool(bool),
    Int(i64),
    Funcall(Funcall<'a>),
    Var(Var<'a>),
    Binary(Box<Binary<'a>>),
}

#[derive(Clone, Debug)]
pub struct Funcall<'a> {
    pub loc: Loc,
    pub name: &'a [u8],
    pub args: Vec<Expr<'a>>,
}

#[derive(Clone, Copy, Debug)]
pub struct Var<'a> {
    pub loc: Loc,
    pub name: &'a [u8],
}

#[derive(Clone, Debug)]
pub struct Binary<'a> {
    pub loc: Loc,
    pub kind: BinaryKind,
    pub lhs: Expr<'a>,
    pub rhs: Expr<'a>,
}

impl<'a> Expr<'a> {
    pub fn new(loc: Loc, kind: ExprKind<'a>) -> Expr<'a> {
        let height = match &kind {
            ExprKind::Binary(b) => 1 + b.lhs.height.max(b.rhs.height),
            ExprKind::Funcall(f) => 1 + f.args.iter().map(|a| a.height).max().unwrap_or(0),
            _ => 1,
        };
        Expr { loc, kind, height }
    }
}

#[derive(Clone, Debug)]
pub enum Stmt<'a> {
    Expr(Expr<'a>),
    If(If<'a>),
    Assign(Assign<'a>),
    VarDef(VarDef<'a>),
    While(While<'a>),
    For(For<'a>),
}

pub type Block<'a> = Vec<Stmt<'a>>;

#[derive(Clone, Debug)]
pub struct If<'a> {
    pub loc: Loc,
    pub condition: Expr<'a>,
    pub then: Block<'a>,
    /// Empty without an `else`.
    pub otherwise: Block<'a>,
}

#[derive(Clone, Debug)]
pub struct Assign<'a> {
    pub loc: Loc,
    pub name: &'a [u8],
    pub value: Expr<'a>,
}

#[derive(Clone, Debug)]
pub struct VarDef<'a> {
    pub loc: Loc,
    pub name: &'a [u8],
    pub type_name: &'a [u8],
    pub init: Option<Expr<'a>>,
}

#[derive(Clone, Debug)]
pub struct While<'a> {
    pub loc: Loc,
    pub condition: Expr<'a>,
    pub body: Block<'a>,
}

#[derive(Clone, Debug)]
pub struct For<'a> {
    pub loc: Loc,
    pub iter_name: &'a [u8],
    pub iter_type_name: &'a [u8],
    pub low: Expr<'a>,
    pub high: Expr<'a>,
    pub body: Block<'a>,
}

#[derive(Clone, Copy, Debug)]
pub struct Param<'a> {
    pub loc: Loc,
    pub name: &'a [u8],
    pub type_name: &'a [u8],
}

#[derive(Clone, Debug)]
pub struct ProcDef<'a> {
    pub loc: Loc,
    pub name: &'a [u8],
    pub params: Vec<Param<'a>>,
    pub body: Block<'a>,
}

#[derive(Clone, Debug)]
pub enum Top<'a> {
    Proc(ProcDef<'a>),
    Var(VarDef<'a>),
}

pub type Module<'a> = Vec<Top<'a>>;

#[derive(Debug)]
struct Parser<'a> {
    lexer: Lexer<'a>,
    blocks: usize,
    parens: usize,
}

/// Parses a whole source text.
pub fn parse(text: &[u8]) -> Result<Module<'_>> {
    Parser {
        lexer: Lexer::new(text),
        blocks: 0,
        parens: 0,
    }
    .module()
}

fn is_keyword(token: Token<'_>, keyword: &str) -> bool {
    token.kind == Kind::Name && token.text == keyword.as_bytes()
}

fn too_high(loc: Loc) -> Error {
    Diag::error(
        loc,
        format!("expression is nested too deeply (the limit is {MAX_HEIGHT})"),
    )
    .into()
}

fn no_primary(token: Token<'_>) -> Error {
    Diag::error(
        token.loc,
        format!("no primary expression starts with `{}`", token.kind.name()),
    )
    .into()
}

/// The value of a number token. The reference wraps on overflow.
fn int_literal<'a>(token: Token<'a>) -> Result<Expr<'a>> {
    let mut value: i64 = 0;
    for (i, &ch) in token.text.iter().enumerate() {
        if !ch.is_ascii_digit() {
            let loc = Loc {
                col: token.loc.col + i,
                ..token.loc
            };
            return Err(Diag::error(
                loc,
                with_byte(
                    "incorrect character `",
                    ch,
                    "` inside of the integer literal",
                ),
            )
            .into());
        }
        value = value.wrapping_mul(10).wrapping_add(i64::from(ch - b'0'));
    }
    Ok(Expr::new(token.loc, ExprKind::Int(value)))
}

impl<'a> Parser<'a> {
    fn too_deep(loc: Loc, what: &str) -> Error {
        Diag::error(
            loc,
            format!("{what} are nested too deeply (the limit is {MAX_NESTING})"),
        )
        .into()
    }

    /// An expression inside parentheses or call arguments.
    fn inner_expr(&mut self) -> Result<Expr<'a>> {
        let loc = self
            .lexer
            .peek(0)?
            .map_or_else(|| self.lexer.loc(), |t| t.loc);
        self.parens += 1;
        if self.parens > MAX_NESTING {
            return Err(Self::too_deep(loc, "parentheses and call arguments"));
        }
        let result = self.expr();
        self.parens -= 1;
        result
    }

    fn lit_str(&mut self) -> Result<Vec<u8>> {
        let token = self.lexer.expect(Kind::LitStr)?;
        let body = &token.text[1..token.text.len() - 1];
        let mut out = Vec::with_capacity(body.len());
        let mut i = 0;
        while i < body.len() {
            if body[i] != b'\\' {
                out.push(body[i]);
                i += 1;
                continue;
            }
            let at = |offset: usize| Loc {
                col: token.loc.col + offset,
                ..token.loc
            };
            let Some(&escape) = body.get(i + 1) else {
                return Err(
                    Diag::error(at(i + 1), "unfinished string literal escape sequence").into(),
                );
            };
            match escape {
                b'0' => out.push(0),
                b'n' => out.push(b'\n'),
                other => {
                    return Err(Diag::error(
                        at(i + 2),
                        with_byte("unknown escape character `", other, "`"),
                    )
                    .into());
                }
            }
            i += 2;
        }
        Ok(out)
    }

    fn funcall(&mut self) -> Result<Funcall<'a>> {
        let name = self.lexer.expect(Kind::Name)?;
        self.lexer.expect(Kind::OpenParen)?;
        let mut args = Vec::new();
        if self
            .lexer
            .peek(0)?
            .is_some_and(|t| t.kind != Kind::CloseParen)
        {
            args.push(self.inner_expr()?);
        }
        while self
            .lexer
            .peek(0)?
            .is_some_and(|t| t.kind != Kind::CloseParen)
        {
            self.lexer.expect(Kind::Comma)?;
            args.push(self.inner_expr()?);
        }
        self.lexer.expect(Kind::CloseParen)?;
        Ok(Funcall {
            loc: name.loc,
            name: name.text,
            args,
        })
    }

    fn primary(&mut self) -> Result<Expr<'a>> {
        let Some(token) = self.lexer.peek(0)? else {
            return Err(Diag::error(
                self.lexer.loc(),
                "expected expression but got end of the file",
            )
            .into());
        };
        match token.kind {
            Kind::Name => self.name_expr(token),
            Kind::Number => {
                self.lexer.advance()?;
                int_literal(token)
            }
            Kind::LitStr => {
                let value = self.lit_str()?;
                Ok(Expr::new(token.loc, ExprKind::Str(value)))
            }
            Kind::OpenParen => {
                self.lexer.advance()?;
                let inner = self.inner_expr()?;
                self.lexer.expect(Kind::CloseParen)?;
                Ok(inner)
            }
            _ => Err(no_primary(token)),
        }
    }

    /// `true`, `false`, a call or a variable.
    fn name_expr(&mut self, token: Token<'a>) -> Result<Expr<'a>> {
        if is_keyword(token, "true") || is_keyword(token, "false") {
            self.lexer.advance()?;
            let value = token.text == b"true";
            return Ok(Expr::new(token.loc, ExprKind::Bool(value)));
        }
        if self
            .lexer
            .peek(1)?
            .is_some_and(|t| t.kind == Kind::OpenParen)
        {
            let funcall = self.funcall()?;
            return Ok(Expr::new(token.loc, ExprKind::Funcall(funcall)));
        }
        self.lexer.advance()?;
        let var = Var {
            loc: token.loc,
            name: token.text,
        };
        Ok(Expr::new(token.loc, ExprKind::Var(var)))
    }

    /// Precedence climbing: the operators of level `min` and above, all
    /// left-associative.
    fn binary(&mut self, min: u8) -> Result<Expr<'a>> {
        let mut lhs = self.primary()?;
        while let Some(token) = self.lexer.peek(0)? {
            let Some((kind, prec)) = BinaryKind::of_token(token.kind) else {
                break;
            };
            if prec < min {
                break;
            }
            self.lexer.advance()?;
            let rhs = self.binary(prec + 1)?;
            let binary = Binary {
                loc: token.loc,
                kind,
                lhs,
                rhs,
            };
            lhs = Expr::new(token.loc, ExprKind::Binary(Box::new(binary)));
            if lhs.height > MAX_HEIGHT {
                return Err(too_high(token.loc));
            }
        }
        Ok(lhs)
    }

    fn expr(&mut self) -> Result<Expr<'a>> {
        self.binary(0)
    }

    fn block(&mut self) -> Result<Block<'a>> {
        let open = self.lexer.expect(Kind::OpenCurly)?;
        self.blocks += 1;
        if self.blocks > MAX_NESTING {
            return Err(Self::too_deep(open.loc, "blocks"));
        }
        let mut block = Vec::new();
        while self
            .lexer
            .peek(0)?
            .is_some_and(|t| t.kind != Kind::CloseCurly)
        {
            block.push(self.stmt()?);
        }
        self.lexer.expect(Kind::CloseCurly)?;
        self.blocks -= 1;
        Ok(block)
    }

    fn if_stmt(&mut self) -> Result<If<'a>> {
        let loc = self.lexer.expect_keyword("if")?.loc;
        let condition = self.expr()?;
        let then = self.block()?;
        let mut otherwise = Vec::new();
        if self.lexer.peek(0)?.is_some_and(|t| is_keyword(t, "else")) {
            self.lexer.advance()?;
            otherwise = self.block()?;
        }
        Ok(If {
            loc,
            condition,
            then,
            otherwise,
        })
    }

    fn while_stmt(&mut self) -> Result<While<'a>> {
        let loc = self.lexer.expect_keyword("while")?.loc;
        let condition = self.expr()?;
        let body = self.block()?;
        Ok(While {
            loc,
            condition,
            body,
        })
    }

    fn for_stmt(&mut self) -> Result<For<'a>> {
        let loc = self.lexer.expect_keyword("for")?.loc;
        let iter_name = self.lexer.expect(Kind::Name)?.text;
        self.lexer.expect(Kind::Colon)?;
        let iter_type_name = self.lexer.expect(Kind::Name)?.text;
        self.lexer.expect_keyword("in")?;
        let low = self.expr()?;
        self.lexer.expect(Kind::DotDot)?;
        let high = self.expr()?;
        let body = self.block()?;
        Ok(For {
            loc,
            iter_name,
            iter_type_name,
            low,
            high,
            body,
        })
    }

    fn var_def(&mut self) -> Result<VarDef<'a>> {
        let loc = self.lexer.expect_keyword("var")?.loc;
        let name = self.lexer.expect(Kind::Name)?.text;
        self.lexer.expect(Kind::Colon)?;
        let type_name = self.lexer.expect(Kind::Name)?.text;
        let mut init = None;
        if self.lexer.peek(0)?.is_some_and(|t| t.kind == Kind::Eq) {
            self.lexer.advance()?;
            init = Some(self.expr()?);
        }
        self.lexer.expect(Kind::Semicolon)?;
        Ok(VarDef {
            loc,
            name,
            type_name,
            init,
        })
    }

    fn stmt(&mut self) -> Result<Stmt<'a>> {
        let Some(token) = self.lexer.peek(0)? else {
            return Err(Diag::error(
                self.lexer.loc(),
                "expected statement but reached the end of the file",
            )
            .into());
        };
        if token.kind == Kind::Name {
            match token.text {
                b"if" => return self.if_stmt().map(Stmt::If),
                b"while" => return self.while_stmt().map(Stmt::While),
                b"for" => return self.for_stmt().map(Stmt::For),
                b"var" => return self.var_def().map(Stmt::VarDef),
                _ => {}
            }
            if self.lexer.peek(1)?.is_some_and(|t| t.kind == Kind::Eq) {
                self.lexer.advance()?;
                self.lexer.advance()?;
                let value = self.expr()?;
                self.lexer.expect(Kind::Semicolon)?;
                return Ok(Stmt::Assign(Assign {
                    loc: token.loc,
                    name: token.text,
                    value,
                }));
            }
        }
        let expr = self.expr()?;
        self.lexer.expect(Kind::Semicolon)?;
        Ok(Stmt::Expr(expr))
    }

    fn params(&mut self) -> Result<Vec<Param<'a>>> {
        self.lexer.expect(Kind::OpenParen)?;
        let mut params = Vec::new();
        if self
            .lexer
            .peek(0)?
            .is_some_and(|t| t.kind == Kind::CloseParen)
        {
            self.lexer.advance()?;
            return Ok(params);
        }
        loop {
            let name = self.lexer.expect(Kind::Name)?;
            self.lexer.expect(Kind::Colon)?;
            let type_name = self.lexer.expect(Kind::Name)?.text;
            params.push(Param {
                loc: name.loc,
                name: name.text,
                type_name,
            });
            if self.lexer.peek(0)?.is_some_and(|t| t.kind == Kind::Comma) {
                self.lexer.advance()?;
            } else {
                break;
            }
        }
        self.lexer.expect(Kind::CloseParen)?;
        Ok(params)
    }

    fn proc_def(&mut self) -> Result<ProcDef<'a>> {
        let loc = self.lexer.expect_keyword("proc")?.loc;
        let name = self.lexer.expect(Kind::Name)?.text;
        let params = self.params()?;
        let body = self.block()?;
        Ok(ProcDef {
            loc,
            name,
            params,
            body,
        })
    }

    fn module(&mut self) -> Result<Module<'a>> {
        let mut module = Vec::new();
        while let Some(token) = self.lexer.peek(0)? {
            if token.kind != Kind::Name {
                return Err(Diag::error(
                    token.loc,
                    format!(
                        "expected token `{}` but got `{}`",
                        Kind::Name.name(),
                        token.kind.name()
                    ),
                )
                .into());
            }
            match token.text {
                b"proc" => module.push(Top::Proc(self.proc_def()?)),
                b"var" => module.push(Top::Var(self.var_def()?)),
                other => {
                    return Err(Diag::error(
                        token.loc,
                        format!(
                            "expected top level module definition (proc or var) but got `{}`",
                            String::from_utf8_lossy(other)
                        ),
                    )
                    .into());
                }
            }
        }
        Ok(module)
    }
}
