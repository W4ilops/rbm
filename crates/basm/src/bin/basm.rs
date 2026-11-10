//! `basm`: assembles a `.basm` file, as upstream.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::exit;

use basm::{Assembler, Sources, Target};

fn usage(program: &[u8]) -> Vec<u8> {
    let program = String::from_utf8_lossy(program);
    format!(
        "Usage: {program} [OPTIONS] <input.basm>\n\
OPTIONS:\n\
\x20   -I <include/path/>    Add include path\n\
\x20   -o <output.bm>        Provide output path\n\
\x20   -t <target>           Output target. Default is `bm`.\n\
\x20                         Provide `list` to get the list of all available targets.\n\
\x20   -verify               Verify the bytecode instructions after the translation.\n\
\x20   -checked              Make native programs fault as the virtual machine does.\n\
\x20   -h                    Print this help to stdout\n"
    )
    .into_bytes()
}

fn die(message: &[&[u8]]) -> ! {
    let mut out = message.concat();
    out.push(b'\n');
    let _ = std::io::stderr().write_all(&out);
    exit(1);
}

fn die_with_usage(program: &[u8], message: &[&[u8]]) -> ! {
    let mut out = usage(program);
    out.extend_from_slice(b"ERROR: ");
    for part in message {
        out.extend_from_slice(part);
    }
    out.push(b'\n');
    let _ = std::io::stderr().write_all(&out);
    exit(1);
}

fn main() {
    let mut args = std::env::args_os().map(OsString::into_vec);
    let program = args.next().unwrap_or_else(|| b"basm".to_vec());
    let mut include_paths = Vec::new();
    let (mut input, mut output): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    let mut target = Target::Bm;
    let mut verify = false;
    let mut checked = false;

    while let Some(flag) = args.next() {
        let value = |args: &mut dyn Iterator<Item = Vec<u8>>| {
            args.next().unwrap_or_else(|| {
                die_with_usage(&program, &[b"no value provided for flag `", &flag, b"`"])
            })
        };
        match flag.as_slice() {
            b"-o" => output = Some(value(&mut args)),
            b"-I" => include_paths.push(PathBuf::from(OsString::from_vec(value(&mut args)))),
            b"-h" => {
                let _ = std::io::stdout().write_all(&usage(&program));
                exit(0);
            }
            b"-t" => {
                let name = value(&mut args);
                if name == b"list" {
                    let mut out = String::from("Available targets:\n");
                    for t in Target::ALL {
                        out += &format!("  {}\n", t.name());
                    }
                    let _ = std::io::stdout().write_all(out.as_bytes());
                    exit(0);
                }
                target = Target::from_name(&name).unwrap_or_else(|| {
                    die_with_usage(&program, &[b"unknown target: `", &name, b"`"])
                });
            }
            b"-verify" => verify = true,
            b"-checked" => checked = true,
            _ => {
                if let Some(first) = &input {
                    die_with_usage(
                        &program,
                        &[
                            b"input file is already provided as `",
                            first,
                            b"`. Only a single input file is not supported",
                        ],
                    );
                }
                input = Some(flag);
            }
        }
    }

    let Some(input) = input else {
        die_with_usage(&program, &[b"no input file is provided"]);
    };
    if checked && matches!(target, Target::Bm) {
        die_with_usage(
            &program,
            &[b"flag `-checked` applies to native targets, not to `bm`"],
        );
    }
    let output = output.unwrap_or_else(|| basm::default_output(&input, target));

    let mut sources = Sources::new();
    let input_path = Path::new(OsStr::from_bytes(&input));
    let root = sources.load(input_path).unwrap_or_else(|e| {
        die(&[
            b"ERROR: could not read file `",
            &input,
            b"`: ",
            basm::os_reason(&e).as_bytes(),
        ])
    });
    let assembled = Assembler::new(&mut sources, include_paths).assemble(root);
    let assembled = assembled.and_then(|a| {
        if verify {
            basm::verify(&a).map(|()| a)
        } else {
            Ok(a)
        }
    });
    let assembled = assembled.unwrap_or_else(|e| {
        let _ = std::io::stderr().write_all(&sources.render(&e));
        exit(1);
    });

    let text = |result: Result<Vec<u8>, basm::Error>| {
        // Unlike the reference, which has opened the output file by then, a
        // failed translation leaves no file behind.
        result.unwrap_or_else(|e| {
            let _ = std::io::stderr().write_all(&sources.render(&e));
            exit(1);
        })
    };
    let bytes = match target {
        Target::Bm => {
            let mut bytes = Vec::new();
            if let Err(e) = assembled.program.write(&mut bytes) {
                die(&[b"ERROR: ", e.to_string().as_bytes()]);
            }
            bytes
        }
        Target::NasmLinuxX86_64 => text(basm::nasm_with(
            &assembled,
            &sources,
            basm::Os::Linux,
            checked,
        )),
        Target::NasmFreebsdX86_64 => text(basm::nasm_with(
            &assembled,
            &sources,
            basm::Os::FreeBsd,
            checked,
        )),
        Target::NasmWindowsX86_64 => text(basm::nasm_with(
            &assembled,
            &sources,
            basm::Os::Windows,
            checked,
        )),
        Target::NasmMacosX86_64 => text(basm::nasm_with(
            &assembled,
            &sources,
            basm::Os::MacOs,
            checked,
        )),
        Target::GasFreebsdArm64 => text(basm::gas_arm64_with(&assembled, checked)),
    };
    let out_path = Path::new(OsStr::from_bytes(&output));
    let written = basm::write_output(out_path, &bytes);
    if let Err((what, e)) = written {
        die(&[
            b"ERROR: Could not ",
            what.as_bytes(),
            b" file `",
            &output,
            b"`: ",
            basm::os_reason(&e).as_bytes(),
        ]);
    }
}
