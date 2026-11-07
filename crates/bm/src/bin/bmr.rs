//! `bmr`: runs a `.bm` file with `write` captured, then saves and/or compares
//! the output. Flags, messages and exit codes follow upstream.

use std::io::Write;
use std::process::exit;
use std::sync::{Mutex, PoisonError};

use bm::format::strerror;
use bm::natives;
use bm::vm::NATIVES_CAPACITY;
use bm::{Bm, Native, Program, Vm};

#[path = "../cli_common.rs"]
mod cli_common;

/// What the program's `write` natives produced. The native signature has no
/// user-data argument, so the buffer has to be a static, as upstream's.
static CAPTURED: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// `bmr`'s `write`: appends to [`CAPTURED`] instead of standard output.
unsafe extern "C" fn capture_write(vm: *mut Bm) -> u32 {
    // SAFETY: the machine passes itself, valid and exclusive.
    unsafe {
        natives::write_to(vm, |bytes| {
            CAPTURED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(bytes);
        })
    }
}

fn panic_msg(message: &str) -> ! {
    eprintln!("ERROR: {message}");
    exit(1);
}

fn usage() {
    eprintln!("Usage: ./bmr -p <program.bm> [-ao <actual-output.txt>] [-eo <expected-output.txt>]");
}

/// `sv_chop_by_delim(sv, '\n')`: the text before the first newline; `sv` keeps the rest.
fn chop_line<'a>(sv: &mut &'a [u8]) -> &'a [u8] {
    let end = sv.iter().position(|&b| b == b'\n').unwrap_or(sv.len());
    let line = &sv[..end];
    *sv = &sv[(end + 1).min(sv.len())..];
    line
}

fn compare_outputs(path: &str, mut expected: &[u8], mut actual: &[u8]) {
    let mut line_number = 1;
    while !expected.is_empty() && !actual.is_empty() {
        let (e, a) = (chop_line(&mut expected), chop_line(&mut actual));
        if e != a {
            let mut err = std::io::stderr().lock();
            let _ = writeln!(
                err,
                "{path}:{line_number}: ERROR: Expected output differs from the actual one."
            );
            let _ = write!(err, "    Expected line: `");
            let _ = err.write_all(e);
            let _ = write!(err, "`\n    Actual   line: `");
            let _ = err.write_all(a);
            let _ = writeln!(err, "`");
            exit(1);
        }
        line_number += 1;
    }
    if !expected.is_empty() {
        panic_msg("Expected output is bigger");
    }
    if !actual.is_empty() {
        panic_msg("Actual output is bigger");
    }
}

fn main() {
    cli_common::restore_sigpipe();
    let mut args = std::env::args_os().skip(1);
    let (mut program_path, mut actual_path, mut expected_path) = (None, None, None);

    while let Some(flag) = args.next() {
        let target = if flag == "-p" {
            &mut program_path
        } else if flag == "-ao" {
            &mut actual_path
        } else if flag == "-eo" {
            &mut expected_path
        } else {
            panic_msg(&format!("unknown flag `{}`", flag.to_string_lossy()));
        };
        match args.next() {
            Some(v) => *target = Some(v),
            None => panic_msg(&format!(
                "no value provided for flag `{}`",
                flag.to_string_lossy()
            )),
        }
    }

    let Some(program_path) = program_path else {
        usage();
        panic_msg("program file path is not provided");
    };
    if actual_path.is_none() && expected_path.is_none() {
        usage();
        panic_msg("at least -ao or -eo is expected");
    }

    let shown = program_path.to_string_lossy();
    let loaded = Program::read_file(&program_path).unwrap_or_else(|e| {
        eprintln!("{}", e.display(&shown));
        exit(1);
    });
    let mut vm = Vm::new();
    vm.load(&loaded)
        .unwrap_or_else(|e| panic_msg(&e.to_string()));

    for name in loaded.externals.iter().map(|n| n.as_bytes()) {
        let native: Native = match name {
            b"write" => capture_write,
            b"external" => natives::external,
            _ => panic_msg(&format!(
                "bmr does not provide native function `{}`",
                String::from_utf8_lossy(name)
            )),
        };
        vm.push_native(native)
            .unwrap_or_else(|e| panic_msg(&e.to_string()));
    }
    // Upstream appends one more `write` after the declared externals, so
    // `native <externals_size>` works in a program that declares none. Kept.
    vm.push_native(capture_write).unwrap_or_else(|e| {
        panic_msg(&format!(
            "{e}: {} external names and the extra `write` slot do not fit in {NATIVES_CAPACITY}",
            loaded.externals.len()
        ))
    });

    if let Err(fault) = vm.run(-1) {
        panic_msg(fault.name());
    }
    let actual = std::mem::take(&mut *CAPTURED.lock().unwrap_or_else(PoisonError::into_inner));

    if let Some(path) = &actual_path {
        if let Err(e) = std::fs::write(path, &actual) {
            // Upstream formats a `FILE*` here with `%s`; the path is what was meant.
            panic_msg(&format!(
                "could not save output to file `{}`: {}",
                path.to_string_lossy(),
                strerror(Some(&e))
            ));
        }
    }

    if let Some(path) = &expected_path {
        let expected = std::fs::read(path).unwrap_or_else(|e| {
            // No trailing newline, as upstream.
            eprint!(
                "ERROR: could not read file {}: {}",
                path.to_string_lossy(),
                strerror(Some(&e))
            );
            exit(1);
        });
        compare_outputs(&path.to_string_lossy(), &expected, &actual);
        println!("Expected output");
    }
}
