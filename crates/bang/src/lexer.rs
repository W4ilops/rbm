//! Tokens of Bang. The lexer is lazy and keeps two tokens of look-ahead, as
//! the reference does, so a lexical error is reported when the parser looks
//! up to two tokens past the one it is working on.

use crate::diag::{Diag, Loc, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Name,
    Number,
    OpenParen,
    CloseParen,
    OpenCurly,
    CloseCurly,
    Semicolon,
    Colon,
    Comma,
    Eq,
    LitStr,
    Plus,
    Minus,
    Mult,
    Lt,
    Ge,
    Ne,
    And,
    Or,
    EqEq,
    DotDot,
}

impl Kind {
    /// The name diagnostics use.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Name => "name",
            Kind::Number => "number",
            Kind::OpenParen => "(",
            Kind::CloseParen => ")",
            Kind::OpenCurly => "{",
            Kind::CloseCurly => "}",
            Kind::Semicolon => ";",
            Kind::Colon => ":",
            Kind::Comma => ",",
            Kind::Eq => "=",
            Kind::EqEq => "==",
            Kind::Plus => "+",
            Kind::Minus => "-",
            Kind::Mult => "*",
            Kind::Lt => "<",
            Kind::Ge => ">=",
            Kind::Ne => "!=",
            Kind::And => "&&",
            Kind::Or => "||",
            Kind::DotDot => "..",
            Kind::LitStr => "string literal",
        }
    }
}

/// Fixed tokens, longest first so that `==` is not read as two `=`. There is
/// no `>`, `<=`, `!`, `&` or `|` on their own.
const FIXED: [(&[u8], Kind); 18] = [
    (b"..", Kind::DotDot),
    (b"==", Kind::EqEq),
    (b"||", Kind::Or),
    (b"&&", Kind::And),
    (b"!=", Kind::Ne),
    (b">=", Kind::Ge),
    (b"(", Kind::OpenParen),
    (b")", Kind::CloseParen),
    (b"{", Kind::OpenCurly),
    (b"}", Kind::CloseCurly),
    (b";", Kind::Semicolon),
    (b":", Kind::Colon),
    (b",", Kind::Comma),
    (b"=", Kind::Eq),
    (b"+", Kind::Plus),
    (b"-", Kind::Minus),
    (b"*", Kind::Mult),
    (b"<", Kind::Lt),
];

#[derive(Clone, Copy, Debug)]
pub struct Token<'a> {
    pub kind: Kind,
    pub text: &'a [u8],
    pub loc: Loc,
}

#[derive(Debug)]
pub struct Lexer<'a> {
    text: &'a [u8],
    /// Start of the lines not read yet.
    rest: usize,
    /// Start of the current line, and the part of it not tokenized yet.
    line_start: usize,
    pos: usize,
    line_end: usize,
    row: usize,
    ahead: [Option<Token<'a>>; 2],
}

/// C `isspace` in the C locale.
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// A byte of the source in a message, as it is.
pub fn with_byte(before: &str, byte: u8, after: &str) -> Vec<u8> {
    let mut v = before.as_bytes().to_vec();
    v.push(byte);
    v.extend_from_slice(after.as_bytes());
    v
}

impl<'a> Lexer<'a> {
    pub fn new(text: &'a [u8]) -> Lexer<'a> {
        Lexer {
            text,
            rest: 0,
            line_start: 0,
            pos: 0,
            line_end: 0,
            row: 0,
            ahead: [None, None],
        }
    }

    /// The scan position: where the line of the last token read ends up
    /// being at, used for errors at the end of the file.
    pub fn loc(&self) -> Loc {
        Loc {
            row: self.row,
            col: self.pos - self.line_start + 1,
        }
    }

    fn next_line(&mut self) {
        let rest = &self.text[self.rest..];
        let len = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
        self.line_start = self.rest;
        self.pos = self.rest;
        self.line_end = self.rest + len;
        self.rest = (self.rest + len + 1).min(self.text.len());
        self.row += 1;
    }

    fn trim_left(&mut self) {
        while self.pos < self.line_end && is_space(self.text[self.pos]) {
            self.pos += 1;
        }
    }

    fn lex_one(&mut self) -> Result<Option<Token<'a>>> {
        self.trim_left();
        // A `#` comment is skipped only while more text follows, so one on
        // the last line is an unknown token, as in the reference.
        while (self.pos == self.line_end || self.text[self.pos] == b'#')
            && self.rest < self.text.len()
        {
            self.next_line();
            self.trim_left();
        }
        if self.pos == self.line_end {
            return Ok(None);
        }
        let line = &self.text[self.pos..self.line_end];
        let loc = self.loc();
        let spit = |lexer: &mut Self, kind, len: usize| {
            let text = &lexer.text[lexer.pos..lexer.pos + len];
            lexer.pos += len;
            Ok(Some(Token { kind, text, loc }))
        };

        for (text, kind) in FIXED {
            if line.starts_with(text) {
                return spit(self, kind, text.len());
            }
        }
        let n = line.iter().take_while(|&&b| is_name_byte(b)).count();
        if n > 0 {
            let kind = if line[0].is_ascii_digit() {
                Kind::Number
            } else {
                Kind::Name
            };
            return spit(self, kind, n);
        }
        if line[0] == b'"' {
            // No escapes at this level and no line breaks inside a string.
            return match line[1..].iter().position(|&b| b == b'"') {
                Some(close) => spit(self, Kind::LitStr, close + 2),
                None => Err(Diag::error(loc, "unclosed string_literal").into()),
            };
        }
        Err(Diag::error(loc, with_byte("unknown token starts with `", line[0], "`")).into())
    }

    fn refill(&mut self) -> Result<()> {
        while self.ahead[1].is_none() {
            let Some(token) = self.lex_one()? else {
                break;
            };
            if self.ahead[0].is_none() {
                self.ahead[0] = Some(token);
            } else {
                self.ahead[1] = Some(token);
            }
        }
        Ok(())
    }

    /// The token `offset` (0 or 1) places ahead, if the text has one.
    pub fn peek(&mut self, offset: usize) -> Result<Option<Token<'a>>> {
        self.refill()?;
        Ok(self.ahead[offset])
    }

    pub fn advance(&mut self) -> Result<Option<Token<'a>>> {
        let token = self.peek(0)?;
        self.ahead[0] = self.ahead[1].take();
        Ok(token)
    }

    pub fn expect(&mut self, kind: Kind) -> Result<Token<'a>> {
        let Some(token) = self.advance()? else {
            return Err(Diag::error(
                self.loc(),
                format!(
                    "expected token `{}` but reached the end of the file",
                    kind.name()
                ),
            )
            .into());
        };
        if token.kind != kind {
            return Err(Diag::error(
                token.loc,
                format!(
                    "expected token `{}` but got `{}`",
                    kind.name(),
                    token.kind.name()
                ),
            )
            .into());
        }
        Ok(token)
    }

    pub fn expect_keyword(&mut self, keyword: &str) -> Result<Token<'a>> {
        let token = self.expect(Kind::Name)?;
        if token.text != keyword.as_bytes() {
            return Err(Diag::error(
                token.loc,
                format!(
                    "expected keyword `{keyword}` but got `{}`",
                    String::from_utf8_lossy(token.text)
                ),
            )
            .into());
        }
        Ok(token)
    }
}
