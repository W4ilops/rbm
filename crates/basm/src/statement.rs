use std::io::{self, Write};
use std::rc::Rc;

use bm::Op;

use crate::expr::{self, Expr, call_args, parameters, string_literal};
use crate::linizer::{Line, LineKind, Linizer};
use crate::source::{
    BindingFor, Block as BlockName, Error, ErrorKind, Loc, Note, Sources, Span, c_prefix,
};
use crate::tokenizer::{TokenKind, Tokenizer};

pub type Block = Vec<Statement>;

/// Deepest nesting of statement blocks (`%scope`, `%if`/`%elif`/`%else`,
/// `%for`, `%macro`) in one source: the body of the 128th nested block is
/// accepted and the 129th is refused. Each `%elif` counts as a nested block,
/// because the parsed tree nests it.
pub const MAX_BLOCK_DEPTH: u32 = 128;

#[derive(Debug, PartialEq)]
pub struct Statement {
    pub loc: Loc,
    pub kind: StatementKind,
}

#[derive(Debug, PartialEq)]
pub enum StatementKind {
    /// The operand is present exactly when the instruction takes one.
    Emit {
        op: Op,
        operand: Option<Rc<Expr>>,
    },
    Label(Span),
    Const {
        name: Span,
        value: Rc<Expr>,
    },
    Native(Span),
    Include(Box<[u8]>),
    Assert(Rc<Expr>),
    Error(Box<[u8]>),
    Entry(Expr),
    /// `els` is empty without `%else`, and one `If` for `%elif`.
    If {
        condition: Expr,
        then: Block,
        els: Block,
    },
    Scope(Block),
    For {
        var: Span,
        from: Expr,
        to: Expr,
        body: Block,
    },
    Func {
        name: Span,
        params: Vec<Span>,
        guard: Option<Expr>,
        body: Expr,
    },
    MacroCall {
        name: Span,
        args: Vec<Expr>,
    },
    MacroDef {
        name: Span,
        params: Rc<[Span]>,
        body: Rc<Block>,
    },
}

fn fail<T>(loc: Loc, kind: ErrorKind) -> Result<T, Error> {
    Err(Error {
        loc,
        kind,
        note: None,
        extra: Vec::new(),
    })
}

fn binding(expr: Expr, loc: Loc, what: BindingFor) -> Result<Span, Error> {
    match expr {
        Expr::Binding(name) => Ok(name),
        _ => fail(loc, ErrorKind::ExpectedBinding(what)),
    }
}

/// Statements up to the first `%end`, `%else` or `%elif` (left unread) or the
/// end of the input.
pub fn parse_block(sources: &Sources, lines: &mut Linizer) -> Result<Block, Error> {
    block_at(sources, lines, 0)
}

/// `depth` is the number of blocks enclosing this one.
fn block_at(sources: &Sources, lines: &mut Linizer, depth: u32) -> Result<Block, Error> {
    let mut block = Vec::new();
    while let Some(line) = lines.peek() {
        let text = sources.text(line.loc.file);
        match line.kind {
            LineKind::Instruction | LineKind::Label => {
                block.push(simple_line(sources, lines, line)?);
            }
            LineKind::Directive => {
                if matches!(line.name.of(text), b"end" | b"else" | b"elif") {
                    return Ok(block);
                }
                directive(sources, lines, &mut block, depth)?;
            }
        }
    }
    Ok(block)
}

/// An instruction or label line. Out of line so that the frame of the
/// recursive `block_at` stays small.
#[inline(never)]
fn simple_line(sources: &Sources, lines: &mut Linizer, line: Line) -> Result<Statement, Error> {
    let text = sources.text(line.loc.file);
    let kind = if line.kind == LineKind::Label {
        let name = expr::parse_all(sources, line.loc, line.name)?;
        StatementKind::Label(binding(name, line.loc, BindingFor::Label)?)
    } else {
        let op = std::str::from_utf8(line.name.of(text))
            .ok()
            .and_then(Op::from_name);
        let Some(op) = op else {
            return fail(line.loc, ErrorKind::UnknownInstruction(line.name));
        };
        let operand = match op.def().operand {
            Some(_) => Some(Rc::new(expr::parse_all(sources, line.loc, line.rest)?)),
            None => None,
        };
        StatementKind::Emit { op, operand }
    };
    lines.next();
    Ok(Statement {
        loc: line.loc,
        kind,
    })
}

fn expect_end(
    lines: &mut Linizer,
    sources: &Sources,
    start: Loc,
    block: BlockName,
) -> Result<(), Error> {
    let closed = lines.next().is_some_and(|l| {
        l.kind == LineKind::Directive
            && sources
                .text(l.loc.file)
                .get(l.name.start as usize..l.name.end as usize)
                == Some(b"end")
    });
    if closed {
        return Ok(());
    }
    Err(Error {
        loc: lines.loc(),
        kind: ErrorKind::BlockNotClosed(block),
        note: Some((start, Note::BlockStarts(block))),
        extra: Vec::new(),
    })
}

/// The body of a block opened at `loc` while `depth` blocks enclose it.
fn body_of(sources: &Sources, lines: &mut Linizer, loc: Loc, depth: u32) -> Result<Block, Error> {
    if depth >= MAX_BLOCK_DEPTH {
        return fail(loc, ErrorKind::BlocksTooDeep);
    }
    block_at(sources, lines, depth + 1)
}

#[inline(never)] // keeps the frames of the recursive `directive` and `if_else` small
fn parse_condition(sources: &Sources, loc: Loc, rest: Span) -> Result<Expr, Error> {
    expr::parse_all(sources, loc, rest)
}

fn if_error(lines: &Linizer, kind: ErrorKind, at: Loc, note: Note) -> Error {
    Error {
        loc: lines.loc(),
        kind,
        note: Some((at, note)),
        extra: Vec::new(),
    }
}

fn if_else(
    sources: &Sources,
    lines: &mut Linizer,
    condition: Expr,
    loc: Loc,
    depth: u32,
) -> Result<Statement, Error> {
    let then = body_of(sources, lines, loc, depth)?;
    let line = lines.next().filter(|l| l.kind == LineKind::Directive);
    let Some(line) = line else {
        return Err(if_error(lines, ErrorKind::IfNotClosed, loc, Note::IfHere));
    };
    let els = match line.name.of(sources.text(line.loc.file)) {
        b"else" => {
            let els = body_of(sources, lines, line.loc, depth)?;
            expect_else_end(sources, lines, line.loc)?;
            els
        }
        b"end" => Vec::new(),
        b"elif" => {
            let condition = parse_condition(sources, line.loc, line.rest)?;
            vec![if_else(sources, lines, condition, line.loc, depth + 1)?]
        }
        _ => {
            let kind = ErrorKind::IfGot(line.name);
            return Err(if_error(lines, kind, loc, Note::IfHere));
        }
    };
    Ok(Statement {
        loc,
        kind: StatementKind::If {
            condition,
            then,
            els,
        },
    })
}

#[inline(never)] // keeps the frame of the recursive `if_else` small
fn expect_else_end(sources: &Sources, lines: &mut Linizer, else_loc: Loc) -> Result<(), Error> {
    let end = lines.next().is_some_and(|l| {
        l.kind == LineKind::Directive && l.name.of(sources.text(l.loc.file)) == b"end"
    });
    if end {
        Ok(())
    } else {
        Err(if_error(
            lines,
            ErrorKind::ElseNotClosed,
            else_loc,
            Note::ElseHere,
        ))
    }
}

/// A directive that opens a block is handled here, where the frame stays
/// small because blocks recurse through it; everything else is parsed by
/// `leaf_directive`.
fn directive(
    sources: &Sources,
    lines: &mut Linizer,
    out: &mut Block,
    depth: u32,
) -> Result<(), Error> {
    let line: Line = lines.next().expect("peeked a directive");
    let loc = line.loc;
    let kind = match line.name.of(sources.text(loc.file)) {
        b"if" => {
            let condition = parse_condition(sources, loc, line.rest)?;
            out.push(if_else(sources, lines, condition, loc, depth)?);
            return Ok(());
        }
        b"scope" => {
            let body = body_of(sources, lines, loc, depth)?;
            expect_end(lines, sources, loc, BlockName::Scope)?;
            StatementKind::Scope(body)
        }
        b"for" => {
            let (var, from, to) = for_header(sources, line)?;
            let body = body_of(sources, lines, loc, depth)?;
            expect_end(lines, sources, loc, BlockName::For)?;
            StatementKind::For {
                var,
                from,
                to,
                body,
            }
        }
        b"macro" => {
            let (name, params) = macro_header(sources, line)?;
            let body = body_of(sources, lines, loc, depth)?;
            expect_end(lines, sources, loc, BlockName::Macro)?;
            StatementKind::MacroDef {
                name,
                params,
                body: Rc::new(body),
            }
        }
        _ => return leaf_directive(sources, line, out),
    };
    out.push(Statement { loc, kind });
    Ok(())
}

#[inline(never)] // keeps the frame of the recursive `directive` small
fn for_header(sources: &Sources, line: Line) -> Result<(Span, Expr, Expr), Error> {
    let loc = line.loc;
    let mut t = Tokenizer::new(sources, loc, line.rest);
    let var = t.expect(TokenKind::Name)?.span;
    t.expect(TokenKind::From)?;
    let from = expr::parse(&mut t)?;
    t.expect(TokenKind::To)?;
    let to = expr::parse(&mut t)?;
    t.expect_no_tokens()?;
    Ok((var, from, to))
}

#[inline(never)] // keeps the frame of the recursive `directive` small
fn macro_header(sources: &Sources, line: Line) -> Result<(Span, Rc<[Span]>), Error> {
    let mut t = Tokenizer::new(sources, line.loc, line.rest);
    let name = t.expect(TokenKind::Name)?.span;
    let params = parameters(&mut t)?;
    t.expect_no_tokens()?;
    Ok((name, params.into()))
}

fn leaf_directive(sources: &Sources, line: Line, out: &mut Block) -> Result<(), Error> {
    let loc = line.loc;
    let text = sources.text(loc.file);
    let tokens = || Tokenizer::new(sources, loc, line.rest);
    let kind = match line.name.of(text) {
        b"include" => match expr::parse_all(sources, loc, line.rest)? {
            Expr::Str(path) => StatementKind::Include(path),
            _ => return fail(loc, ErrorKind::IncludeNeedsString),
        },
        b"const" => {
            let mut t = tokens();
            let name = binding(expr::parse(&mut t)?, loc, BindingFor::Const)?;
            t.expect(TokenKind::Eq)?;
            let value = expr::parse(&mut t)?;
            t.expect_no_tokens()?;
            StatementKind::Const {
                name,
                value: Rc::new(value),
            }
        }
        b"native" => {
            let mut t = tokens();
            let name = binding(expr::parse(&mut t)?, loc, BindingFor::Native)?;
            t.expect_no_tokens()?;
            StatementKind::Native(name)
        }
        b"assert" => StatementKind::Assert(Rc::new(expr::parse_all(sources, loc, line.rest)?)),
        b"entry" => {
            let inline = line.rest.of(text).ends_with(b":");
            let range = Span {
                start: line.rest.start,
                end: line.rest.end - u32::from(inline),
            };
            let value = expr::parse_all(sources, loc, range)?;
            let label = inline.then(|| binding_of(&value, loc)).transpose()?;
            out.push(Statement {
                loc,
                kind: StatementKind::Entry(value),
            });
            match label {
                Some(name) => StatementKind::Label(name),
                None => return Ok(()),
            }
        }
        b"error" => {
            let mut t = tokens();
            let message = string_literal(&mut t)?;
            t.expect_no_tokens()?;
            StatementKind::Error(message)
        }
        b"func" => {
            let mut t = tokens();
            let name = t.expect(TokenKind::Name)?.span;
            let params = parameters(&mut t)?;
            let mut guard = None;
            if t.peek()?.is_some_and(|x| x.kind == TokenKind::If) {
                t.advance()?;
                guard = Some(expr::parse(&mut t)?);
            }
            if !t.peek()?.is_some_and(|x| x.kind == TokenKind::Eq) {
                return fail(loc, ErrorKind::ExpectedIfOrEq);
            }
            t.advance()?;
            let body = expr::parse(&mut t)?;
            StatementKind::Func {
                name,
                params,
                guard,
                body,
            }
        }
        _ => {
            let mut t = tokens();
            if !t.peek()?.is_some_and(|x| x.kind == TokenKind::OpenParen) {
                return fail(loc, ErrorKind::UnknownDirective(line.name));
            }
            let args = call_args(&mut t, 0)?;
            t.expect_no_tokens()?;
            StatementKind::MacroCall {
                name: line.name,
                args,
            }
        }
    };
    out.push(Statement { loc, kind });
    Ok(())
}

fn binding_of(expr: &Expr, loc: Loc) -> Result<Span, Error> {
    match expr {
        Expr::Binding(name) => Ok(*name),
        _ => fail(loc, ErrorKind::ExpectedBinding(BindingFor::Label)),
    }
}

/// Fails with the reference's `unexpected <kind> line` if lines remain.
pub fn expect_no_lines(lines: &mut Linizer) -> Result<(), Error> {
    match lines.next() {
        Some(line) => fail(line.loc, ErrorKind::UnexpectedLine(line.kind)),
        None => Ok(()),
    }
}

/// `digraph AST { ... }` for a parsed file, as `basm2dot` prints it.
pub fn write_dot(out: &mut impl Write, sources: &Sources, block: &[Statement]) -> io::Result<()> {
    out.write_all(b"digraph AST {\n")?;
    let mut counter = 0;
    block_dot(out, sources, block, &mut counter)?;
    out.write_all(b"}\n")
}

fn node(out: &mut impl Write, counter: &mut u32, shape: &str, label: &[u8]) -> io::Result<u32> {
    let id = *counter;
    *counter += 1;
    write!(out, "Expr_{id} [shape={shape} label=\"")?;
    out.write_all(c_prefix(label))?;
    out.write_all(b"\"]\n")?;
    Ok(id)
}

fn edge(out: &mut impl Write, from: u32, to: u32, dotted: bool) -> io::Result<()> {
    writeln!(
        out,
        "Expr_{from} -> Expr_{to}{}",
        if dotted { " [style=dotted]" } else { "" }
    )
}

/// A block is a chain: the node, then each statement after the previous one.
fn block_dot(
    out: &mut impl Write,
    sources: &Sources,
    block: &[Statement],
    counter: &mut u32,
) -> io::Result<u32> {
    let id = node(out, counter, "box", b"Block")?;
    let mut previous = id;
    for statement in block {
        let next = statement_dot(out, sources, statement, counter)?;
        edge(out, previous, next, false)?;
        previous = next;
    }
    Ok(id)
}

/// A labelled box with `block` hanging under it.
fn labelled_block(
    out: &mut impl Write,
    sources: &Sources,
    parent: u32,
    label: &str,
    block: &[Statement],
    counter: &mut u32,
) -> io::Result<()> {
    let id = node(out, counter, "box", label.as_bytes())?;
    edge(out, parent, id, false)?;
    let child = block_dot(out, sources, block, counter)?;
    edge(out, id, child, false)
}

fn labelled_expr(
    out: &mut impl Write,
    text: &[u8],
    parent: u32,
    label: &str,
    expr: &Expr,
    counter: &mut u32,
) -> io::Result<()> {
    let id = node(out, counter, "box", label.as_bytes())?;
    edge(out, parent, id, false)?;
    let child = expr.dot_edges(out, text, counter)?;
    edge(out, id, child, false)
}

fn statement_dot(
    out: &mut impl Write,
    sources: &Sources,
    s: &Statement,
    counter: &mut u32,
) -> io::Result<u32> {
    let text = sources.text(s.loc.file);
    let named = |prefix: &str, name: &Span| [prefix.as_bytes(), c_prefix(name.of(text))].concat();
    Ok(match &s.kind {
        StatementKind::Emit { op, operand } => {
            let id = node(out, counter, "box", op.def().name.as_bytes())?;
            if let Some(operand) = operand {
                let child = operand.dot_edges(out, text, counter)?;
                edge(out, id, child, true)?;
            }
            id
        }
        StatementKind::Label(name) => node(out, counter, "diamond", &named("Label: ", name))?,
        StatementKind::Const { name, value } => {
            let id = node(out, counter, "diamond", &named("%const ", name))?;
            let child = value.dot_edges(out, text, counter)?;
            edge(out, id, child, true)?;
            id
        }
        StatementKind::Native(name) => node(out, counter, "diamond", &named("%native ", name))?,
        StatementKind::Include(path) => {
            let id = node(out, counter, "diamond", b"%include")?;
            let child = node(out, counter, "box", path)?;
            edge(out, id, child, true)?;
            id
        }
        StatementKind::Assert(condition) => {
            let id = node(out, counter, "diamond", b"%assert")?;
            let child = condition.dot_edges(out, text, counter)?;
            edge(out, id, child, true)?;
            id
        }
        StatementKind::Error(message) => {
            let id = node(out, counter, "diamond", b"%error")?;
            let child = node(
                out,
                counter,
                "box",
                &[b"\\\"", c_prefix(message), b"\\\""].concat(),
            )?;
            edge(out, id, child, true)?;
            id
        }
        StatementKind::Entry(value) => {
            let id = node(out, counter, "diamond", b"%entry")?;
            let child = value.dot_edges(out, text, counter)?;
            edge(out, id, child, true)?;
            id
        }
        StatementKind::If {
            condition,
            then,
            els,
        } => {
            let id = node(out, counter, "box", b"If")?;
            labelled_expr(out, text, id, "Condition", condition, counter)?;
            labelled_block(out, sources, id, "Then", then, counter)?;
            labelled_block(out, sources, id, "Else", els, counter)?;
            id
        }
        StatementKind::Scope(body) => {
            let id = node(out, counter, "box", b"Scope")?;
            let child = block_dot(out, sources, body, counter)?;
            edge(out, id, child, false)?;
            id
        }
        StatementKind::For {
            var,
            from,
            to,
            body,
        } => {
            let id = node(out, counter, "box", b"For")?;
            let v = node(out, counter, "box", &named("Var: ", var))?;
            edge(out, id, v, false)?;
            labelled_expr(out, text, id, "From", from, counter)?;
            labelled_expr(out, text, id, "To", to, counter)?;
            labelled_block(out, sources, id, "Body", body, counter)?;
            id
        }
        StatementKind::Func {
            name,
            params,
            guard,
            body,
        } => {
            let id = node(out, counter, "box", b"Fundef")?;
            let n = node(out, counter, "box", &named("Name: ", name))?;
            edge(out, id, n, false)?;
            for param in params {
                let child = *counter;
                *counter += 1;
                // The reference writes the parameter node without a newline,
                // so its edge shares the line.
                write!(out, "Expr_{child} [shape=box label=\"")?;
                out.write_all(c_prefix(param.of(text)))?;
                out.write_all(b"\"]")?;
                edge(out, n, child, false)?;
            }
            if let Some(guard) = guard {
                labelled_expr(out, text, id, "Guard", guard, counter)?;
            }
            labelled_expr(out, text, id, "Body", body, counter)?;
            id
        }
        StatementKind::MacroCall { name, args } => {
            let id = node(out, counter, "box", &named("Macrocall: ", name))?;
            let args = expr::write_args_dot(out, text, args, counter)?;
            edge(out, id, args, true)?;
            id
        }
        StatementKind::MacroDef { name, params, body } => {
            let id = node(out, counter, "box", &named("Macrodef: ", name))?;
            let list = node(out, counter, "box", b"Args")?;
            for param in params.iter() {
                let child = node(out, counter, "box", c_prefix(param.of(text)))?;
                edge(out, list, child, false)?;
            }
            edge(out, id, list, true)?;
            let child = block_dot(out, sources, body, counter)?;
            edge(out, id, child, true)?;
            id
        }
    })
}
