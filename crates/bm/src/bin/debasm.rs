//! `debasm`: prints the assembly text of a `.bm` file, as upstream.

use std::io::Write;
use std::process::exit;

use bm::Program;
use bm::disasm::disassemble;

#[path = "../cli_common.rs"]
mod cli_common;

fn main() {
    cli_common::restore_sigpipe();
    let Some(input) = std::env::args_os().nth(1) else {
        // Upstream prints this name whatever the program is called.
        eprintln!("Usage: ./debasm <input.bm>\nERROR: no input is provided");
        exit(1);
    };
    let program = Program::read_file(&input).unwrap_or_else(|e| {
        eprintln!("{}", e.display(&input.to_string_lossy()));
        exit(1);
    });
    match disassemble(&program) {
        Ok(text) => {
            let _ = std::io::stdout().lock().write_all(&text);
        }
        Err(e) => {
            eprintln!("ERROR: {e}");
            exit(1);
        }
    }
}
