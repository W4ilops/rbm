//! BASM assembler for the BM bytecode.
//!
//! Source text is kept as bytes: the language has no encoding, and diagnostics
//! echo source bytes unchanged. Everything derived from a source is a [`Span`]
//! into it, so nothing is copied while scanning.

#[cfg(not(unix))]
compile_error!(
    "basm reads and writes paths as bytes and needs a Unix host; native targets can still be generated for other systems"
);

mod assembler;
mod expr;
mod gas;
mod linizer;
mod native;
mod output;
mod source;
mod statement;
mod target;
mod tokenizer;
mod verifier;

pub use assembler::{
    Assembled, Assembler, MAX_EVAL_DEPTH, MAX_INCLUDE_DEPTH, MAX_MACRO_DEPTH, MAX_TRANSLATE_DEPTH,
};
pub use expr::{
    Binary, BinaryOp, CharLit, Expr, Funcall, MAX_DEPTH, MAX_NESTING, parse, parse_all,
};
pub use gas::{gas_arm64, gas_arm64_with};
pub use linizer::{Line, LineKind, Linizer};
pub use native::{Os, nasm, nasm_with};
pub use output::write_output;
pub use source::{
    BindingFor, Block as BlockKind, Error, ErrorKind, Extra, FileId, Loc, Note, Sources, Span,
    os_reason,
};
pub use statement::{
    Block, MAX_BLOCK_DEPTH, Statement, StatementKind, expect_no_lines, parse_block, write_dot,
};
pub use target::{Target, default_output, file_stem};
pub use tokenizer::{Token, TokenKind, Tokenizer};
pub use verifier::verify;
