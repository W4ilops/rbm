use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::ExitCode;

use basm::{Loc, Sources, Span};

fn main() -> ExitCode {
    let Some(arg) = std::env::args_os().nth(1) else {
        eprintln!("USAGE: expr2dot <expression>\nERROR: expression is not provided");
        return ExitCode::FAILURE;
    };
    let text = arg.as_bytes().to_vec();
    let end = text.len() as u32;
    let mut sources = Sources::new();
    let file = sources.add(Path::new(""), text).expect("an argument fits");
    let loc = Loc { file, line: 0 };
    match basm::parse_all(&sources, loc, Span { start: 0, end }) {
        Ok(expr) => {
            let mut out = Vec::new();
            expr.write_dot(&mut out, sources.text(file))
                .expect("a Vec does not fail");
            if std::io::stdout().write_all(&out).is_err() {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            let _ = std::io::stderr().write_all(&sources.render(&e));
            ExitCode::FAILURE
        }
    }
}
