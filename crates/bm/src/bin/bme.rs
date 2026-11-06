//! `bme`: runs a `.bm` file. Flags, messages and exit codes follow upstream.

use std::ffi::OsString;
use std::io::Write;
use std::process::exit;

use bm::natives;
use bm::{LoadError, Native, Program, Vm};

#[path = "../cli_common.rs"]
mod cli_common;

fn usage(out: &mut impl Write, program: &str) {
    let _ = write!(
        out,
        "Usage: {program} [OPTIONS] <input.bm>\n\
         OPTIONS:\n\
         \x20   -l <limit>      Limit the amount of steps of the emulation.\n\
         \x20                   -1 means not limitation\n\
         \x20   -n <.so|.DLL>   File path to a dynamic library to load native\n\
         \x20                   functions from. You can provide several of them.\n\
         \x20   -h              Print this help to stdout\n"
    );
}

/// C `atoi` as glibc has it: skip white space, optional sign, digits, stop at
/// anything else; the value saturates as `long` and is then truncated to `int`.
fn atoi(s: &str) -> i32 {
    let s = s.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut v: i64 = 0;
    for b in digits.bytes().take_while(u8::is_ascii_digit) {
        let d = i64::from(b - b'0');
        v = if neg {
            v.saturating_mul(10).saturating_sub(d)
        } else {
            v.saturating_mul(10).saturating_add(d)
        };
    }
    v as i32
}

fn fail(program: &str, show_usage: bool, message: &str) -> ! {
    if show_usage {
        usage(&mut std::io::stderr(), program);
    }
    eprintln!("ERROR: {message}");
    exit(1);
}

fn main() {
    cli_common::restore_sigpipe();
    let mut args = std::env::args_os();
    let program = args
        .next()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut input: Option<OsString> = None;
    let mut limit = -1;
    // Objects are opened while the arguments are read, before the program
    // is, as upstream; the machine is reset by `load` but keeps them.
    let mut vm = Vm::new();
    let mut libraries = false;

    while let Some(flag) = args.next() {
        let value = |args: &mut std::env::ArgsOs, typo: &str| {
            args.next().unwrap_or_else(|| {
                fail(
                    &program,
                    true,
                    &format!(
                        "No argument is provid{typo} for flag `{}`",
                        flag.to_string_lossy()
                    ),
                )
            })
        };
        if flag == "-l" {
            limit = atoi(&value(&mut args, "ed").to_string_lossy());
        } else if flag == "-h" {
            usage(&mut std::io::stdout(), &program);
            exit(0);
        } else if flag == "-n" {
            // Upstream spells this message without the "ed".
            let object = value(&mut args, "e");
            if let Err(e) = vm.load_library(&object) {
                let message = match e {
                    LoadError::Capacity => e.to_string(),
                    LoadError::Open(_) => {
                        format!("could not load object `{}`: {e}", object.to_string_lossy())
                    }
                };
                fail(&program, false, &message);
            }
            libraries = true;
            // Upstream prints this with `printf` as soon as the object is open,
            // after whatever the object's constructors printed with C stdio.
            cli_common::sync_stdout();
            let _ = writeln!(
                std::io::stdout(),
                "INFO: successfully loaded object `{}`",
                object.to_string_lossy()
            );
        } else {
            if let Some(first) = &input {
                fail(
                    &program,
                    true,
                    &format!(
                        "input file is already provided as `{}`. Only a single input file is not supported",
                        first.to_string_lossy()
                    ),
                );
            }
            input = Some(flag);
        }
    }

    let Some(input) = input else {
        fail(&program, true, "input was not provided")
    };
    let loaded = Program::read_file(&input).unwrap_or_else(|e| {
        eprintln!("{}", e.display(&input.to_string_lossy()));
        exit(1);
    });
    vm.load(&loaded)
        .unwrap_or_else(|e| fail(&program, false, &e.to_string()));

    for name in loaded.externals.iter().map(|n| n.as_bytes()) {
        let native: Native = match name {
            b"write" => natives::write_stdout,
            b"external" => natives::external,
            _ => {
                let found = vm
                    .push_library_native(name)
                    .unwrap_or_else(|e| fail(&program, false, &e.to_string()));
                if !found {
                    fail(
                        &program,
                        false,
                        &format!(
                            "could not find external native function `{}`. Make sure you attached all the necessary dynamic libraries via the `-n` flag.",
                            String::from_utf8_lossy(name)
                        ),
                    );
                }
                continue;
            }
        };
        vm.push_native(native)
            .unwrap_or_else(|e| fail(&program, false, &e.to_string()));
    }
    if libraries {
        vm.set_native_boundary(cli_common::sync_stdout);
    }

    let result = vm.run(limit);
    let _ = std::io::stdout().flush();
    if let Err(fault) = result {
        eprintln!("ERROR: {}", fault.name());
        exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::atoi;

    #[test]
    fn atoi_matches_glibc() {
        assert_eq!(atoi("12"), 12);
        assert_eq!(atoi("  -7x"), -7);
        assert_eq!(atoi("+3"), 3);
        assert_eq!(atoi("abc"), 0);
        assert_eq!(atoi(""), 0);
        assert_eq!(atoi("-"), 0);
        assert_eq!(atoi("2147483648"), i32::MIN);
        assert_eq!(atoi("4294967297"), 1);
        assert_eq!(atoi("99999999999999999999999"), -1);
        assert_eq!(atoi("-99999999999999999999999"), 0);
    }
}
