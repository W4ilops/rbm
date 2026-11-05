//! Diagnostics in the `file:row:col: LEVEL: message` form.

use std::fmt;

/// A position in the source: 1-based row and byte column. A file with no
/// text reports row 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Loc {
    pub row: usize,
    pub col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Note,
    Warning,
    Error,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Note => "NOTE",
            Level::Warning => "WARNING",
            Level::Error => "ERROR",
        }
    }
}

/// One line of compiler output. The message is bytes because it may echo a
/// source byte that is not UTF-8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diag {
    /// `None` for the few messages that do not belong to a source position.
    pub loc: Option<Loc>,
    pub level: Level,
    pub message: Vec<u8>,
}

impl Diag {
    pub fn new(loc: Loc, level: Level, message: impl Into<Vec<u8>>) -> Diag {
        Diag {
            loc: Some(loc),
            level,
            message: message.into(),
        }
    }

    pub fn error(loc: Loc, message: impl Into<Vec<u8>>) -> Diag {
        Diag::new(loc, Level::Error, message)
    }

    /// An error without a position.
    pub fn bare(message: impl Into<Vec<u8>>) -> Diag {
        Diag {
            loc: None,
            level: Level::Error,
            message: message.into(),
        }
    }

    /// The line as the compiler prints it, with the final newline.
    pub fn render(&self, path: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        if let Some(loc) = self.loc {
            out.extend_from_slice(path);
            out.extend_from_slice(format!(":{}:{}: ", loc.row, loc.col).as_bytes());
        }
        out.extend_from_slice(self.level.label().as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(&self.message);
        out.push(b'\n');
        out
    }
}

/// Why compilation stopped: the diagnostics to print, the last of which is
/// the error. Warnings and notes that were not fatal are reported separately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub Vec<Diag>);

impl From<Diag> for Error {
    fn from(d: Diag) -> Error {
        Error(vec![d])
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, d) in self.0.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(
                f,
                "{}: {}",
                d.level.label(),
                String::from_utf8_lossy(&d.message)
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
