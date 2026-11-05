use crate::linizer::{is_name, is_space};
use crate::source::{Error, ErrorKind, Loc, Sources, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Str,
    Char,
    Plus,
    Minus,
    Mult,
    Div,
    Number,
    Name,
    OpenParen,
    ClosingParen,
    OpenCurly,
    ClosingCurly,
    Comma,
    Gt,
    Eq,
    EqEq,
    Lt,
    Mod,
    From,
    To,
    If,
    Proc,
    Semicolon,
}

impl TokenKind {
    /// The names diagnostics use.
    pub fn name(self) -> &'static str {
        match self {
            TokenKind::Str => "string",
            TokenKind::Char => "character",
            TokenKind::Plus => "plus",
            TokenKind::Minus => "minus",
            TokenKind::Mult => "multiply",
            TokenKind::Div => "div",
            TokenKind::Number => "number",
            TokenKind::Name => "name",
            TokenKind::OpenParen => "(",
            TokenKind::ClosingParen => ")",
            TokenKind::OpenCurly => "{",
            TokenKind::ClosingCurly => "}",
            TokenKind::Comma => "comma",
            TokenKind::Gt => ">",
            TokenKind::Eq => "=",
            TokenKind::EqEq => "==",
            TokenKind::Lt => "<",
            TokenKind::Mod => "%",
            TokenKind::From => "from",
            TokenKind::To => "to",
            TokenKind::If => "if",
            TokenKind::Proc => "proc",
            TokenKind::Semicolon => ";",
        }
    }
}

/// `span` is the token text; for strings and characters it excludes the quotes
/// and is not unescaped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Tokenizes a range of a source (the operand of an instruction or the body of
/// a directive) on demand. Every error carries the `loc` given at creation,
/// the line the range came from.
#[derive(Debug)]
pub struct Tokenizer<'a> {
    text: &'a [u8],
    pos: usize,
    end: usize,
    loc: Loc,
    peeked: Option<Token>,
}

/// Index of the quote closing the literal opened at `open`, if there is one
/// before `end`. A string skips the byte after a backslash, so `\"` does not
/// end it; a character literal ends at the first `'`, so `'\'` is the
/// backslash.
pub(crate) fn literal_end(text: &[u8], open: usize, end: usize) -> Option<usize> {
    let quote = text[open];
    let mut i = open + 1;
    while i < end {
        match text[i] {
            b if b == quote => return Some(i),
            b'\\' if quote == b'"' => i += 1,
            _ => {}
        }
        i += 1;
    }
    None
}

fn is_number(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'.'
}

impl<'a> Tokenizer<'a> {
    /// `range` must lie inside the text of `loc.file`.
    pub fn new(sources: &'a Sources, loc: Loc, range: Span) -> Tokenizer<'a> {
        let text = sources.text(loc.file);
        assert!(range.end as usize <= text.len(), "range outside the source");
        Tokenizer {
            text,
            pos: range.start as usize,
            end: range.end as usize,
            loc,
            peeked: None,
        }
    }

    pub fn loc(&self) -> Loc {
        self.loc
    }

    pub fn text(&self, token: Token) -> &'a [u8] {
        token.span.of(self.text)
    }

    fn error(&self, kind: ErrorKind) -> Error {
        Error {
            loc: self.loc,
            kind,
            note: None,
            extra: Vec::new(),
        }
    }

    /// A failed scan consumes nothing, so asking again repeats the same error.
    pub fn peek(&mut self) -> Result<Option<Token>, Error> {
        if self.peeked.is_none() {
            self.peeked = self.scan()?;
        }
        Ok(self.peeked)
    }

    pub fn advance(&mut self) -> Result<Option<Token>, Error> {
        self.peek()?;
        Ok(self.peeked.take())
    }

    pub fn expect_no_tokens(&mut self) -> Result<(), Error> {
        match self.advance()? {
            Some(t) => Err(self.error(ErrorKind::UnexpectedToken(t.span))),
            None => Ok(()),
        }
    }

    pub fn expect(&mut self, want: TokenKind) -> Result<Token, Error> {
        match self.advance()? {
            None => Err(self.error(ErrorKind::ExpectedToken(want))),
            Some(t) if t.kind != want => {
                Err(self.error(ErrorKind::WrongToken { want, got: t.kind }))
            }
            Some(t) => Ok(t),
        }
    }

    fn scan(&mut self) -> Result<Option<Token>, Error> {
        let text = self.text;
        let mut start = self.pos;
        while start < self.end && is_space(text[start]) {
            start += 1;
        }
        if start == self.end {
            self.pos = start;
            return Ok(None);
        }
        let single = |kind| (kind, start, start + 1);
        let (kind, from, to) = match text[start] {
            b'(' => single(TokenKind::OpenParen),
            b')' => single(TokenKind::ClosingParen),
            b'{' => single(TokenKind::OpenCurly),
            b'}' => single(TokenKind::ClosingCurly),
            b'/' => single(TokenKind::Div),
            b',' => single(TokenKind::Comma),
            b'%' => single(TokenKind::Mod),
            b';' => single(TokenKind::Semicolon),
            b'>' => single(TokenKind::Gt),
            b'<' => single(TokenKind::Lt),
            b'*' => single(TokenKind::Mult),
            b'+' => single(TokenKind::Plus),
            b'-' => single(TokenKind::Minus),
            b'=' if start + 1 < self.end && text[start + 1] == b'=' => {
                (TokenKind::EqEq, start, start + 2)
            }
            b'=' => single(TokenKind::Eq),
            q @ (b'"' | b'\'') => {
                let body = start + 1;
                let Some(close) = literal_end(text, start, self.end) else {
                    return Err(self.error(ErrorKind::UnclosedQuote(q)));
                };
                let kind = if q == b'"' {
                    TokenKind::Str
                } else {
                    TokenKind::Char
                };
                self.pos = close + 1;
                return Ok(Some(Token {
                    kind,
                    span: Span::new(body, close),
                }));
            }
            b if b.is_ascii_alphabetic() => {
                let to = run(text, start, self.end, is_name);
                let kind = match &text[start..to] {
                    b"to" => TokenKind::To,
                    b"from" => TokenKind::From,
                    b"if" => TokenKind::If,
                    b"proc" => TokenKind::Proc,
                    _ => TokenKind::Name,
                };
                (kind, start, to)
            }
            b if b.is_ascii_digit() => (
                TokenKind::Number,
                start,
                run(text, start, self.end, is_number),
            ),
            b => return Err(self.error(ErrorKind::UnknownToken(b))),
        };
        self.pos = to;
        Ok(Some(Token {
            kind,
            span: Span::new(from, to),
        }))
    }
}

fn run(text: &[u8], start: usize, end: usize, pred: fn(u8) -> bool) -> usize {
    start + text[start..end].iter().take_while(|&&b| pred(b)).count()
}
