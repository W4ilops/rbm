//! The Bang language: a small statically typed language compiled to BM.

pub mod compiler;
pub mod diag;
pub mod lexer;
pub mod parser;

pub use compiler::{DEFAULT_STACK_SIZE, Options, Output, compile};
pub use diag::{Diag, Error, Level, Loc};
pub use parser::parse;
