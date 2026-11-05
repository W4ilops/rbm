use std::io::{self, Write};

use crate::source::{Error, ErrorKind, Sources, Span, c_prefix};
use crate::tokenizer::{Token, TokenKind, Tokenizer};

/// Nesting of parentheses and call arguments the parser accepts, and bound on
/// the height of the tree, so that every recursion over an expression is
/// bounded. The reference recurses without a bound and overflows its stack far
/// deeper (tens of thousands of levels).
pub const MAX_NESTING: u32 = 128;
pub const MAX_DEPTH: u32 = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Plus,
    Minus,
    Mult,
    Div,
    Gt,
    Lt,
    Equals,
    Mod,
}

impl BinaryOp {
    fn from_token(kind: TokenKind) -> Option<BinaryOp> {
        Some(match kind {
            TokenKind::Plus => BinaryOp::Plus,
            TokenKind::Minus => BinaryOp::Minus,
            TokenKind::Mult => BinaryOp::Mult,
            TokenKind::Div => BinaryOp::Div,
            TokenKind::Gt => BinaryOp::Gt,
            TokenKind::Lt => BinaryOp::Lt,
            TokenKind::EqEq => BinaryOp::Equals,
            TokenKind::Mod => BinaryOp::Mod,
            _ => return None,
        })
    }

    fn precedence(self) -> u8 {
        match self {
            BinaryOp::Equals | BinaryOp::Gt | BinaryOp::Lt => 0,
            BinaryOp::Plus | BinaryOp::Minus => 1,
            BinaryOp::Mod | BinaryOp::Mult | BinaryOp::Div => 2,
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            BinaryOp::Plus => "+",
            BinaryOp::Minus => "-",
            BinaryOp::Gt => ">",
            BinaryOp::Lt => "<",
            BinaryOp::Mult => "*",
            BinaryOp::Equals => "==",
            BinaryOp::Mod => "%",
            BinaryOp::Div => "/",
        }
    }
}

/// A character literal: at most 8 bytes, which pack into a 64-bit number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CharLit {
    len: u8,
    bytes: [u8; 8],
}

impl CharLit {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }

    /// The bytes read as a big-endian number.
    pub fn value(&self) -> u64 {
        self.as_bytes()
            .iter()
            .fold(0, |acc, &b| (acc << 8) | u64::from(b))
    }
}

#[derive(Debug, PartialEq)]
pub enum Expr {
    /// A name; the span is its text.
    Binding(Span),
    Int(u64),
    Float(f64),
    Char(CharLit),
    /// The unescaped bytes.
    Str(Box<[u8]>),
    Binary(Box<Binary>),
    Funcall(Box<Funcall>),
}

#[derive(Debug, PartialEq)]
pub struct Binary {
    pub op: BinaryOp,
    pub left: Expr,
    pub right: Expr,
    depth: u32,
}

#[derive(Debug, PartialEq)]
pub struct Funcall {
    pub name: Span,
    pub args: Vec<Expr>,
    depth: u32,
}

impl Expr {
    /// Height of the tree; leaves are 0.
    pub fn depth(&self) -> u32 {
        match self {
            Expr::Binary(b) => b.depth,
            Expr::Funcall(f) => f.depth,
            _ => 0,
        }
    }
}

/// Parses all of `range` as one expression.
pub fn parse_all(sources: &Sources, loc: crate::Loc, range: Span) -> Result<Expr, Error> {
    let mut tokens = Tokenizer::new(sources, loc, range);
    let expr = parse(&mut tokens)?;
    tokens.expect_no_tokens()?;
    Ok(expr)
}

/// Parses one expression from the front of `tokens`, leaving what follows.
pub fn parse(tokens: &mut Tokenizer) -> Result<Expr, Error> {
    binary(tokens, 0, 0)
}

fn fail<T>(tokens: &Tokenizer, kind: ErrorKind) -> Result<T, Error> {
    Err(Error {
        loc: tokens.loc(),
        kind,
        note: None,
        extra: Vec::new(),
    })
}

fn binary(tokens: &mut Tokenizer, min_precedence: u8, depth: u32) -> Result<Expr, Error> {
    let mut left = primary(tokens, depth)?;
    while let Some(token) = tokens.peek()? {
        match BinaryOp::from_token(token.kind) {
            Some(op) if op.precedence() >= min_precedence => {
                tokens.advance()?;
                let right = binary(tokens, op.precedence() + 1, depth)?;
                let height = 1 + left.depth().max(right.depth());
                if height > MAX_DEPTH {
                    return fail(tokens, ErrorKind::TooDeep);
                }
                left = Expr::Binary(Box::new(Binary {
                    op,
                    left,
                    right,
                    depth: height,
                }));
            }
            _ => break,
        }
    }
    Ok(left)
}

fn primary(tokens: &mut Tokenizer, depth: u32) -> Result<Expr, Error> {
    let Some(token) = tokens.peek()? else {
        return fail(tokens, ErrorKind::EmptyExpression);
    };
    match token.kind {
        TokenKind::Str | TokenKind::Char => quoted(tokens, token),
        TokenKind::Name => name_or_call(tokens, token, depth),
        TokenKind::Number => number(tokens),
        TokenKind::Minus => negative(tokens),
        TokenKind::OpenParen => {
            tokens.advance()?;
            let inner = nested(tokens, depth)?;
            tokens.expect(TokenKind::ClosingParen)?;
            Ok(inner)
        }
        kind => fail(tokens, ErrorKind::ExpectedPrimary(kind)),
    }
}

#[inline(never)]
fn quoted(tokens: &mut Tokenizer, token: Token) -> Result<Expr, Error> {
    tokens.advance()?;
    if token.kind == TokenKind::Str {
        return Ok(Expr::Str(unescape(tokens, tokens.text(token))?));
    }
    let text = tokens.text(token);
    if text.len() > 8 {
        return fail(tokens, ErrorKind::CharLiteralTooLong);
    }
    let mut bytes = [0; 8];
    bytes[..text.len()].copy_from_slice(text);
    Ok(Expr::Char(CharLit {
        len: text.len() as u8,
        bytes,
    }))
}

#[inline(never)]
fn name_or_call(tokens: &mut Tokenizer, token: Token, depth: u32) -> Result<Expr, Error> {
    tokens.advance()?;
    if tokens
        .peek()?
        .is_some_and(|t| t.kind == TokenKind::OpenParen)
    {
        let args = call_args(tokens, depth)?;
        let height = 1 + args.iter().map(Expr::depth).max().unwrap_or(0);
        Ok(Expr::Funcall(Box::new(Funcall {
            name: token.span,
            args,
            depth: height,
        })))
    } else {
        Ok(Expr::Binding(token.span))
    }
}

#[inline(never)]
fn negative(tokens: &mut Tokenizer) -> Result<Expr, Error> {
    tokens.advance()?;
    Ok(match number(tokens)? {
        Expr::Int(x) => Expr::Int(x.wrapping_neg()),
        Expr::Float(x) => Expr::Float(-x),
        _ => unreachable!("number returns a number"),
    })
}

fn nested(tokens: &mut Tokenizer, depth: u32) -> Result<Expr, Error> {
    if depth >= MAX_NESTING {
        return fail(tokens, ErrorKind::TooDeep);
    }
    binary(tokens, 0, depth + 1)
}

pub(crate) fn call_args(tokens: &mut Tokenizer, depth: u32) -> Result<Vec<Expr>, Error> {
    tokens.expect(TokenKind::OpenParen)?;
    let mut args = Vec::new();
    if tokens
        .peek()?
        .is_some_and(|t| t.kind == TokenKind::ClosingParen)
    {
        tokens.advance()?;
        return Ok(args);
    }
    loop {
        args.push(nested(tokens, depth)?);
        match tokens.advance()? {
            None => return fail(tokens, ErrorKind::ExpectedCloseOrComma),
            Some(t) if t.kind == TokenKind::Comma => {}
            Some(t) if t.kind == TokenKind::ClosingParen => return Ok(args),
            Some(_) => return fail(tokens, ErrorKind::ExpectedClose),
        }
    }
}

/// A string literal token, unescaped.
pub(crate) fn string_literal(tokens: &mut Tokenizer) -> Result<Box<[u8]>, Error> {
    let token = tokens.expect(TokenKind::Str)?;
    unescape(tokens, tokens.text(token))
}

/// `(name, name, ...)`: the parameter names of a function or macro.
pub(crate) fn parameters(tokens: &mut Tokenizer) -> Result<Vec<Span>, Error> {
    tokens.expect(TokenKind::OpenParen)?;
    let mut names = Vec::new();
    if tokens
        .peek()?
        .is_some_and(|t| t.kind == TokenKind::ClosingParen)
    {
        tokens.advance()?;
        return Ok(names);
    }
    loop {
        names.push(tokens.expect(TokenKind::Name)?.span);
        match tokens.advance()? {
            None => return fail(tokens, ErrorKind::ExpectedCloseOrComma),
            Some(t) if t.kind == TokenKind::Comma => {}
            Some(t) if t.kind == TokenKind::ClosingParen => return Ok(names),
            Some(_) => return fail(tokens, ErrorKind::ExpectedClose),
        }
    }
}

/// `strtoull` semantics for a run of digits: overflow saturates.
fn saturating(digits: &[u8], radix: u32) -> u64 {
    digits.iter().fold(0u64, |acc, &d| {
        let d = (d as char).to_digit(radix).expect("validated digit");
        acc.checked_mul(radix.into())
            .and_then(|a| a.checked_add(d.into()))
            .unwrap_or(u64::MAX)
    })
}

/// The reference reads numbers with `strtoull` (`0x` prefix: base 16, else 10)
/// and falls back to `strtod` when the digits do not cover the whole token.
fn number(tokens: &mut Tokenizer) -> Result<Expr, Error> {
    let token = tokens.expect(TokenKind::Number)?;
    let text = tokens.text(token);
    if let Some(hex) = text.strip_prefix(b"0x") {
        if !hex.is_empty() && hex.iter().all(u8::is_ascii_hexdigit) {
            return Ok(Expr::Int(saturating(hex, 16)));
        }
        return fail(tokens, ErrorKind::NotHexLiteral(token.span));
    }
    if text.iter().all(u8::is_ascii_digit) {
        return Ok(Expr::Int(saturating(text, 10)));
    }
    match float(text) {
        Some(x) => Ok(Expr::Float(x)),
        None => fail(tokens, ErrorKind::NotNumberLiteral(token.span)),
    }
}

/// What `strtod` accepts of a token that starts with a digit and holds only
/// letters, digits and dots, if it covers all of it: decimal
/// `d+[.d*][e d+]`, or a hexadecimal float after `0X`.
fn float(text: &[u8]) -> Option<f64> {
    if let Some(hex) = text.strip_prefix(b"0X") {
        return hex_float(hex);
    }
    let digits = |s: &[u8]| s.iter().take_while(|b| b.is_ascii_digit()).count();
    let mut i = digits(text);
    if text.get(i) == Some(&b'.') {
        i += 1 + digits(&text[i + 1..]);
    }
    if matches!(text.get(i), Some(b'e' | b'E')) {
        let e = digits(&text[i + 1..]);
        if e == 0 {
            return None;
        }
        i += 1 + e;
    }
    if i != text.len() {
        return None;
    }
    std::str::from_utf8(text).ok()?.parse().ok()
}

/// `m * 2^(shift - 1074)` below the smallest normal, rounded once: `shift`
/// counts the binary places above the least subnormal.
fn subnormal(m: u64, shift: i64) -> f64 {
    let units = if shift >= 0 {
        m << shift
    } else if shift <= -64 {
        0
    } else {
        let down = (-shift) as u32;
        let (q, rem, half) = (m >> down, m & ((1 << down) - 1), 1u64 << (down - 1));
        q + u64::from(rem > half || (rem == half && q & 1 == 1))
    };
    f64::from_bits(units)
}

/// `hhh[.hhh][p ddd]` after `0X`, correctly rounded (nearest, ties to even),
/// including subnormal results, which are rounded once from the exact value.
fn hex_float(text: &[u8]) -> Option<f64> {
    let (mut mantissa, mut sticky, mut exp, mut digits, mut seen_point) =
        (0u64, false, 0i32, 0, false);
    let mut i = 0;
    while let Some(&b) = text.get(i) {
        if b == b'.' && !seen_point {
            seen_point = true;
        } else if let Some(d) = (b as char).to_digit(16) {
            digits += 1;
            if mantissa >> 60 == 0 {
                mantissa = mantissa << 4 | u64::from(d);
                exp -= 4 * i32::from(seen_point);
            } else {
                sticky |= d != 0;
                exp += 4 * i32::from(!seen_point);
            }
        } else {
            break;
        }
        i += 1;
    }
    if digits == 0 {
        return None;
    }
    if matches!(text.get(i), Some(b'p' | b'P')) {
        let p = &text[i + 1..];
        if p.is_empty() || !p.iter().all(u8::is_ascii_digit) {
            return None;
        }
        exp = exp.saturating_add(i32::try_from(saturating(p, 10)).unwrap_or(i32::MAX));
    } else if i != text.len() {
        return None;
    }
    let m = mantissa | u64::from(sticky);
    if m == 0 {
        return Some(0.0);
    }
    let bits = 64 - m.leading_zeros() as i32;
    if i64::from(exp) + i64::from(bits) - 1 < -1022 {
        return Some(subnormal(m, i64::from(exp) + 1074));
    }
    let mut x = m as f64;
    let mut left = exp;
    while left != 0 && x != 0.0 && x.is_finite() {
        let step = left.clamp(-1000, 1000);
        x *= f64::from_bits(((1023 + i64::from(step)) as u64) << 52);
        left -= step;
    }
    Some(x)
}

/// Escapes: `\0`, `\n`, `\"`, `\\` and `\xhh`; anything else is an error.
fn unescape(tokens: &Tokenizer, text: &[u8]) -> Result<Box<[u8]>, Error> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i] != b'\\' {
            out.push(text[i]);
            i += 1;
            continue;
        }
        let Some(&next) = text.get(i + 1) else {
            return fail(tokens, ErrorKind::UnfinishedEscape);
        };
        match next {
            b'0' => out.push(0),
            b'n' => out.push(b'\n'),
            b'"' | b'\\' => out.push(next),
            b'x' => {
                let Some(code) = text.get(i + 2..i + 4) else {
                    return fail(tokens, ErrorKind::UnfinishedHexEscape);
                };
                if !code.iter().all(u8::is_ascii_hexdigit) {
                    return fail(tokens, ErrorKind::BadHexEscape);
                }
                out.push(saturating(code, 16) as u8);
                i += 2;
            }
            other => return fail(tokens, ErrorKind::UnknownEscape(other)),
        }
        i += 2;
    }
    Ok(out.into())
}

impl Expr {
    /// The indented tree dump the reference uses for debugging.
    pub fn dump(&self, out: &mut impl Write, text: &[u8], level: usize) -> io::Result<()> {
        write!(out, "{:1$}", "", level * 2)?;
        match self {
            Expr::Binding(name) => {
                out.write_all(b"Binding: ")?;
                out.write_all(c_prefix(name.of(text)))?;
                out.write_all(b"\n")
            }
            Expr::Int(x) => writeln!(out, "Int Literal: {x}"),
            Expr::Float(x) => writeln!(out, "Float Literal: {x:.6}"),
            Expr::Char(c) => {
                out.write_all(b"Char Literal: '")?;
                out.write_all(c_prefix(c.as_bytes()))?;
                out.write_all(b"'\n")
            }
            Expr::Str(s) => {
                out.write_all(b"String Literal: \"")?;
                out.write_all(c_prefix(s))?;
                out.write_all(b"\"\n")
            }
            Expr::Binary(b) => {
                writeln!(out, "Binary Op: {}", b.op.symbol())?;
                writeln!(out, "{:1$}Left:", "", (level + 1) * 2)?;
                b.left.dump(out, text, level + 2)?;
                writeln!(out, "{:1$}Right:", "", (level + 1) * 2)?;
                b.right.dump(out, text, level + 2)
            }
            Expr::Funcall(f) => {
                out.write_all(b"Funcall: ")?;
                out.write_all(c_prefix(f.name.of(text)))?;
                out.write_all(b"\n")?;
                for arg in &f.args {
                    writeln!(out, "{:1$}Arg:", "", (level + 1) * 2)?;
                    arg.dump(out, text, level + 2)?;
                }
                Ok(())
            }
        }
    }

    /// `digraph Expr { ... }` as `expr2dot` prints it.
    pub fn write_dot(&self, out: &mut impl Write, text: &[u8]) -> io::Result<()> {
        out.write_all(b"digraph Expr {\n")?;
        let mut counter = 0;
        self.dot_edges(out, text, &mut counter)?;
        out.write_all(b"}\n")
    }

    pub(crate) fn dot_edges(
        &self,
        out: &mut impl Write,
        text: &[u8],
        counter: &mut u32,
    ) -> io::Result<u32> {
        let id = *counter;
        *counter += 1;
        write!(out, "Expr_{id} ")?;
        match self {
            Expr::Binding(name) => {
                out.write_all(b"[shape=box label=\"")?;
                out.write_all(c_prefix(name.of(text)))?;
                out.write_all(b"\"]\n")?;
            }
            Expr::Int(x) => writeln!(out, "[shape=circle label=\"{x}\"]")?,
            Expr::Float(x) => writeln!(out, "[shape=circle label=\"{x:.6}\"]")?,
            Expr::Char(c) => {
                out.write_all(b"[shape=circle label=\"'")?;
                out.write_all(c_prefix(c.as_bytes()))?;
                out.write_all(b"'\"]\n")?;
            }
            Expr::Str(s) => {
                out.write_all(b"[shape=circle label=\"")?;
                out.write_all(c_prefix(s))?;
                out.write_all(b"\"]\n")?;
            }
            Expr::Binary(b) => {
                writeln!(out, "[shape=diamond label=\"{}\"]", b.op.symbol())?;
                let left = b.left.dot_edges(out, text, counter)?;
                let right = b.right.dot_edges(out, text, counter)?;
                writeln!(out, "Expr_{id} -> Expr_{left}")?;
                writeln!(out, "Expr_{id} -> Expr_{right}")?;
            }
            Expr::Funcall(f) => {
                out.write_all(b"[shape=diamond label=\"")?;
                out.write_all(c_prefix(f.name.of(text)))?;
                out.write_all(b"\"]\n")?;
                let args = write_args_dot(out, text, &f.args, counter)?;
                writeln!(out, "Expr_{id} -> Expr_{args}")?;
            }
        }
        Ok(id)
    }
}

/// The `Args` node of a call or macro call and its children; returns its id.
pub(crate) fn write_args_dot(
    out: &mut impl Write,
    text: &[u8],
    args: &[Expr],
    counter: &mut u32,
) -> io::Result<u32> {
    let id = *counter;
    *counter += 1;
    writeln!(out, "Expr_{id} [shape=box label=\"Args\"]")?;
    for arg in args {
        let child = arg.dot_edges(out, text, counter)?;
        writeln!(out, "Expr_{id} -> Expr_{child}")?;
    }
    Ok(id)
}
