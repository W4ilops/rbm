use crate::source::{FileId, Loc, Sources, Span};
use crate::tokenizer::literal_end;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Instruction,
    Label,
    Directive,
}

impl LineKind {
    pub fn name(self) -> &'static str {
        match self {
            LineKind::Instruction => "instruction",
            LineKind::Label => "label",
            LineKind::Directive => "directive",
        }
    }
}

/// One significant source line, split the way the language defines it:
/// - instruction: `name` is the text up to the first space, `rest` the operand;
/// - label: `name` is the text before the first `:`, `rest` is empty;
/// - directive: `name` is the run of letters, digits and `_` after `%`, `rest`
///   the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub kind: LineKind,
    pub loc: Loc,
    pub name: Span,
    pub rest: Span,
}

/// Splits a source into [`Line`]s lazily. A comment starts at the first `;`
/// that is not inside a closed string or character literal; a quote with no
/// closing partner on the line is ordinary text. Lines that are empty after
/// trimming are skipped (but counted).
#[derive(Debug)]
pub struct Linizer<'a> {
    text: &'a [u8],
    file: FileId,
    pos: usize,
    line: u32,
    peeked: Option<Line>,
}

pub(crate) fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t'..=b'\r')
}

pub(crate) fn is_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn trim(text: &[u8], mut start: usize, mut end: usize) -> (usize, usize) {
    while start < end && is_space(text[start]) {
        start += 1;
    }
    while end > start && is_space(text[end - 1]) {
        end -= 1;
    }
    (start, end)
}

/// The first `;` in `start..end` outside a closed quoted literal. A literal
/// can only open after the name of the line (a directive's name or an
/// instruction's first word), so a quote there is ordinary text and a `;`
/// there always starts the comment, as in the reference.
fn comment_start(text: &[u8], start: usize, end: usize) -> Option<usize> {
    if start >= end {
        return None;
    }
    let name_end = if text[start] == b'%' {
        (start + 1..end).find(|&i| !is_name(text[i])).unwrap_or(end)
    } else {
        find(text, start, end, b' ').unwrap_or(end)
    };
    if let Some(i) = find(text, start, name_end, b';') {
        return Some(i);
    }
    let mut i = name_end;
    while i < end {
        match text[i] {
            b';' => return Some(i),
            b'"' | b'\'' => i = literal_end(text, i, end).unwrap_or(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn find(text: &[u8], start: usize, end: usize, byte: u8) -> Option<usize> {
    text[start..end]
        .iter()
        .position(|&b| b == byte)
        .map(|i| start + i)
}

impl<'a> Linizer<'a> {
    pub fn new(sources: &'a Sources, file: FileId) -> Linizer<'a> {
        Linizer {
            text: sources.text(file),
            file,
            pos: 0,
            line: 0,
            peeked: None,
        }
    }

    /// Where the scan has reached: the line most recently read, which may be
    /// one that was only peeked at. Diagnostics about a missing closing
    /// directive report this.
    pub fn loc(&self) -> Loc {
        Loc {
            file: self.file,
            line: self.line,
        }
    }

    pub fn peek(&mut self) -> Option<Line> {
        if self.peeked.is_none() {
            self.peeked = self.scan();
        }
        self.peeked
    }

    fn scan(&mut self) -> Option<Line> {
        let text = self.text;
        let (start, end) = loop {
            let stop = find(text, self.pos, text.len(), b'\n');
            let (s, e) = trim(text, self.pos, stop.unwrap_or(text.len()));
            self.pos = stop.map_or(text.len(), |i| i + 1);
            self.line += 1;
            let e = comment_start(text, s, e).unwrap_or(e);
            let (s, e) = trim(text, s, e);
            if s < e {
                break (s, e);
            }
            if self.pos == text.len() {
                return None;
            }
        };
        let loc = self.loc();
        let (kind, name, rest) = if text[start] == b'%' {
            let name_end = (start + 1..end).find(|&i| !is_name(text[i])).unwrap_or(end);
            let (rs, re) = trim(text, name_end, end);
            (
                LineKind::Directive,
                trim(text, start + 1, name_end),
                (rs, re),
            )
        } else if text[end - 1] == b':' {
            let colon = find(text, start, end, b':').expect("the last byte is a colon");
            (LineKind::Label, trim(text, start, colon), (end, end))
        } else {
            let space = find(text, start, end, b' ').unwrap_or(end);
            let (rs, re) = trim(text, space.min(end), end);
            (LineKind::Instruction, trim(text, start, space), (rs, re))
        };
        Some(Line {
            kind,
            loc,
            name: Span::new(name.0, name.1),
            rest: Span::new(rest.0, rest.1),
        })
    }
}

impl Iterator for Linizer<'_> {
    type Item = Line;

    fn next(&mut self) -> Option<Line> {
        self.peek()?;
        self.peeked.take()
    }
}
