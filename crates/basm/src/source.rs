use std::io;
use std::path::{Path, PathBuf};

use crate::TokenKind;

/// Byte range inside one source file. 32 bits keep tokens small; larger
/// sources are refused by [`Sources::add`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn len(self) -> usize {
        (self.end - self.start) as usize
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }

    pub(crate) fn new(start: usize, end: usize) -> Span {
        debug_assert!(start <= end && end <= u32::MAX as usize);
        Span {
            start: start as u32,
            end: end as u32,
        }
    }

    pub fn of(self, text: &[u8]) -> &[u8] {
        &text[self.start as usize..self.end as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileId(u32);

/// What diagnostics report: the file and the 1-based line number (0 for text
/// that does not come from a file).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loc {
    pub file: FileId,
    pub line: u32,
}

#[derive(Debug)]
struct SourceFile {
    path: PathBuf,
    text: Vec<u8>,
}

/// Owns every source text of one assembly. Files are never removed, so ids and
/// spans stay valid for the life of the value.
#[derive(Debug, Default)]
pub struct Sources {
    files: Vec<SourceFile>,
}

impl Sources {
    pub fn new() -> Sources {
        Sources::default()
    }

    pub fn add(&mut self, path: &Path, text: Vec<u8>) -> io::Result<FileId> {
        if u32::try_from(text.len()).is_err() || self.files.len() >= u32::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "source is larger than 4 GiB",
            ));
        }
        self.files.push(SourceFile {
            path: path.to_owned(),
            text,
        });
        Ok(FileId(self.files.len() as u32 - 1))
    }

    pub fn load(&mut self, path: &Path) -> io::Result<FileId> {
        let text = std::fs::read(path)?;
        self.add(path, text)
    }

    pub fn text(&self, file: FileId) -> &[u8] {
        &self.files[file.0 as usize].text
    }

    pub fn path(&self, file: FileId) -> &Path {
        &self.files[file.0 as usize].path
    }

    /// The diagnostic line, bytes exactly as the reference prints them:
    /// `path:line: ERROR: message\n`.
    pub fn render(&self, error: &Error) -> Vec<u8> {
        use std::os::unix::ffi::OsStrExt;
        let text = self.text(error.loc.file);
        let mut out = Vec::new();
        out.extend_from_slice(self.path(error.loc.file).as_os_str().as_bytes());
        // Two messages of the reference lack a separator; keep them as printed.
        let (before, after) = match error.kind {
            ErrorKind::IncludeNeedsString => ("", ": "),
            ErrorKind::BadHexEscape => (": ", " "),
            _ => (": ", ": "),
        };
        out.extend_from_slice(format!(":{}{before}", error.loc.line).as_bytes());
        out.extend_from_slice(format!("ERROR{after}").as_bytes());
        match error.kind {
            ErrorKind::Custom(ref text) => out.extend_from_slice(text),
            ErrorKind::CustomNoNewline(ref text) => {
                out.extend_from_slice(text);
                return out;
            }
            ErrorKind::NoEntry => {
                out.clear();
                out.extend_from_slice(self.path(error.loc.file).as_os_str().as_bytes());
                out.extend_from_slice(b": ERROR: entry point for a BM program is not provided. Use translation directive %entry to provide the entry point.\n  main:\n     push 69\n     halt\n  %entry main\n\nYou can also mark an existing label as the entry point like so:\n  %entry main:\n     push 69\n     halt\n");
                return out;
            }
            ErrorKind::UnclosedQuote(q) => {
                out.extend_from_slice(b"Could not find closing ");
                out.push(q);
            }
            ErrorKind::UnknownToken(b) => {
                out.extend_from_slice(b"Unknown token starts with ");
                out.push(b);
            }
            ErrorKind::UnexpectedToken(span) => {
                out.extend_from_slice(b"unexpected token `");
                out.extend_from_slice(c_prefix(span.of(text)));
                out.push(b'`');
            }
            ErrorKind::ExpectedToken(want) => {
                out.extend_from_slice(format!("expected token `{}`", want.name()).as_bytes());
            }
            ErrorKind::WrongToken { want, got } => {
                out.extend_from_slice(
                    format!("expected token `{}`, but got `{}`", want.name(), got.name())
                        .as_bytes(),
                );
            }
            ErrorKind::EmptyExpression => out.extend_from_slice(b"Cannot parse empty expression"),
            ErrorKind::ExpectedPrimary(got) => {
                out.extend_from_slice(
                    format!("expected primary expression but found {}", got.name()).as_bytes(),
                );
            }
            ErrorKind::ExpectedCloseOrComma => out.extend_from_slice(b"expected ) or comma"),
            ErrorKind::ExpectedClose => out.extend_from_slice(b"expected )"),
            ErrorKind::NotHexLiteral(span) => {
                out.extend_from_slice(b"`");
                out.extend_from_slice(c_prefix(span.of(text)));
                out.extend_from_slice(b"` is not a hex literal");
            }
            ErrorKind::NotNumberLiteral(span) => {
                out.extend_from_slice(b"`");
                out.extend_from_slice(c_prefix(span.of(text)));
                out.extend_from_slice(b"` is not a number literal");
            }
            ErrorKind::CharLiteralTooLong => out.extend_from_slice(
                b"the length of char literal has to be less or equal to 8 to be able to fit into a 64 bit number",
            ),
            ErrorKind::UnfinishedEscape => {
                out.extend_from_slice(b"unfinished string literal escape sequence");
            }
            ErrorKind::UnfinishedHexEscape => out.extend_from_slice(
                b"unfinished string literal escape sequence. Expected format `\\xhh` where `hh` are 2 hexadecimal digits",
            ),
                        ErrorKind::BadHexEscape => out.extend_from_slice(b"incorrect hexadecimal escape code"),
            // ...and this one without the final newline.
            ErrorKind::UnknownEscape(b) => {
                out.extend_from_slice(b"unknown escape character `");
                out.push(b);
                out.push(b'`');
                return out;
            }
            ErrorKind::TooDeep => out.extend_from_slice(b"expression is nested too deeply"),
            ErrorKind::BlocksTooDeep => out.extend_from_slice(
                b"blocks are nested too deeply (the limit is 128 nested blocks)",
            ),
            ErrorKind::MacroTooDeep => out.extend_from_slice(
                b"macro expansion is nested too deeply (the limit is 128 active expansions)",
            ),
            ErrorKind::TranslationTooDeep => out.extend_from_slice(
                b"blocks, macro expansions and includes are nested too deeply together",
            ),
            ErrorKind::ExpectedBinding(what) => out.extend_from_slice(match what {
                BindingFor::Const => b"expected binding name for %const binding".as_slice(),
                BindingFor::Native => b"expected binding name for %native binding",
                BindingFor::Label => b"expected binding name for a label",
            }),
            ErrorKind::IncludeNeedsString => {
                out.extend_from_slice(b"expected string literal as path for %include directive");
            }
            ErrorKind::UnknownInstruction(span) => {
                out.extend_from_slice(b"unknown instruction `");
                out.extend_from_slice(c_prefix(span.of(text)));
                out.push(b'`');
            }
            ErrorKind::UnknownDirective(span) => {
                out.extend_from_slice(b"unknown directive `");
                out.extend_from_slice(c_prefix(span.of(text)));
                out.push(b'`');
            }
            ErrorKind::IfNotClosed => {
                out.extend_from_slice(b"expected `%end` or `%else` or `%elif` after `%if`");
            }
            ErrorKind::ElseNotClosed => out.extend_from_slice(b"expected `%end` after `%else`"),
            ErrorKind::IfGot(span) => {
                out.extend_from_slice(b"expected `%end` or `%else` after `%if`, but got `");
                out.extend_from_slice(c_prefix(span.of(text)));
                out.push(b'`');
            }
            ErrorKind::BlockNotClosed(block) => out.extend_from_slice(
                format!("expected `%end` directive at the end of the `%{}` block", block.name())
                    .as_bytes(),
            ),
            ErrorKind::ExpectedIfOrEq => {
                out.extend_from_slice(b"expected either `if` or `=`");
                return out;
            }
            ErrorKind::UnexpectedLine(kind) => {
                out.extend_from_slice(format!("unexpected {} line", kind.name()).as_bytes());
            }
        }
        out.push(b'\n');
        if let Some((loc, note)) = error.note {
            out.extend_from_slice(self.path(loc.file).as_os_str().as_bytes());
            out.extend_from_slice(format!(":{}: NOTE: ", loc.line).as_bytes());
            out.extend_from_slice(match note {
                Note::IfHere => b"%if is here".as_slice(),
                Note::ElseHere => b"%else is here",
                Note::BlockStarts(Block::Scope) => b"the %scope block starts here",
                Note::BlockStarts(Block::For) => b"the %for block starts here",
                Note::BlockStarts(Block::Macro) => b"the %macro block starts here",
                Note::FirstBinding => b"first binding is located here",
                Note::MacroHere => b"the macro is defined here",
                Note::FirstEntry => b"the first entry point",
            });
            out.push(b'\n');
        }
        for extra in &error.extra {
            match extra {
                Extra::At { loc, level, text } => {
                    out.extend_from_slice(self.path(loc.file).as_os_str().as_bytes());
                    out.extend_from_slice(format!(":{}: {level}: ", loc.line).as_bytes());
                    out.extend_from_slice(text);
                    out.push(b'\n');
                }
                Extra::Raw(raw) => out.extend_from_slice(raw.as_bytes()),
            }
        }
        out
    }
}

/// The reference prints source text with `%.*s`, which stops at a NUL byte.
pub(crate) fn c_prefix(bytes: &[u8]) -> &[u8] {
    &bytes[..bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len())]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// A string or character literal without its closing quote (`"` or `'`).
    UnclosedQuote(u8),
    UnknownToken(u8),
    UnexpectedToken(Span),
    ExpectedToken(TokenKind),
    WrongToken {
        want: TokenKind,
        got: TokenKind,
    },
    EmptyExpression,
    ExpectedPrimary(TokenKind),
    ExpectedCloseOrComma,
    ExpectedClose,
    NotHexLiteral(Span),
    NotNumberLiteral(Span),
    CharLiteralTooLong,
    UnfinishedEscape,
    UnfinishedHexEscape,
    BadHexEscape,
    UnknownEscape(u8),
    /// Nesting or tree depth beyond `MAX_DEPTH`.
    TooDeep,
    /// More than `MAX_BLOCK_DEPTH` nested statement blocks in one source.
    BlocksTooDeep,
    /// More than `MAX_MACRO_DEPTH` macro expansions active at once.
    MacroTooDeep,
    /// The combined translation depth exceeds `MAX_TRANSLATE_DEPTH`.
    TranslationTooDeep,
    ExpectedBinding(BindingFor),
    /// `%include` without a string literal. The reference prints this one
    /// without the `: ` after the location.
    IncludeNeedsString,
    UnknownInstruction(Span),
    UnknownDirective(Span),
    /// After `%if`: end of input or a line that is not a directive.
    IfNotClosed,
    ElseNotClosed,
    /// After `%if`: a directive other than `end`, `else` and `elif`.
    IfGot(Span),
    BlockNotClosed(Block),
    /// A `%func` with neither a guard nor `=`; printed without a newline.
    ExpectedIfOrEq,
    UnexpectedLine(crate::LineKind),
    /// A message of the assembler proper, printed as is.
    Custom(Box<[u8]>),
    /// Like `Custom`, for the one message the reference prints without a newline.
    CustomNoNewline(Box<[u8]>),
    /// The root source defines no entry point; printed with the file's path
    /// and without a line number.
    NoEntry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingFor {
    Const,
    Native,
    Label,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    Scope,
    For,
    Macro,
}

impl Block {
    pub fn name(self) -> &'static str {
        match self {
            Block::Scope => "scope",
            Block::For => "for",
            Block::Macro => "macro",
        }
    }
}

/// The second line of a diagnostic: where the construct being closed began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    IfHere,
    ElseHere,
    BlockStarts(Block),
    FirstBinding,
    MacroHere,
    FirstEntry,
}

/// More text after a diagnostic: another located message, or raw text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Extra {
    At {
        loc: Loc,
        level: &'static str,
        text: Box<[u8]>,
    },
    Raw(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub loc: Loc,
    pub kind: ErrorKind,
    pub note: Option<(Loc, Note)>,
    pub extra: Vec<Extra>,
}

impl Error {
    pub fn new(loc: Loc, kind: ErrorKind) -> Error {
        Error {
            loc,
            kind,
            note: None,
            extra: Vec::new(),
        }
    }

    /// A free-form message, built from parts so names can be spliced in.
    pub fn msg(loc: Loc, parts: &[&[u8]]) -> Error {
        Error::new(loc, ErrorKind::Custom(parts.concat().into()))
    }
}

/// The C library's text for an I/O error (no `(os error N)` suffix).
pub fn os_reason(e: &io::Error) -> String {
    let s = e.to_string();
    s.split(" (os error").next().unwrap_or(&s).to_owned()
}
