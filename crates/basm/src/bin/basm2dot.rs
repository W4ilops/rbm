use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use basm::{Linizer, Sources};

fn main() -> ExitCode {
    let Some(arg) = std::env::args_os().nth(1) else {
        eprintln!("Usage: ./basm2dot <input.basm>\nERROR: no input is provided");
        return ExitCode::FAILURE;
    };
    let mut sources = Sources::new();
    let file = match sources.load(Path::new(&arg)) {
        Ok(file) => file,
        Err(e) => {
            // The reference prints the C library's message, with no newline.
            let reason = e.to_string();
            let reason = reason.split(" (os error").next().unwrap_or(&reason);
            eprint!(
                "ERROR: could not read file `{}`: {reason}",
                arg.to_string_lossy()
            );
            return ExitCode::FAILURE;
        }
    };
    let mut lines = Linizer::new(&sources, file);
    let parsed = basm::parse_block(&sources, &mut lines).and_then(|block| {
        basm::expect_no_lines(&mut lines)?;
        Ok(block)
    });
    match parsed {
        Ok(block) => {
            let mut out = Vec::new();
            basm::write_dot(&mut out, &sources, &block).expect("a Vec does not fail");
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
