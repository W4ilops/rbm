//! `bang`: compiles Bang to BM or to assembly (`build`), or compiles and runs
//! a program (`run`). Flags, messages and exit codes follow upstream.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::process::exit;

use bang::{DEFAULT_STACK_SIZE, Options};
use basm::{Assembled, Sources, Target};
use bm::natives;
use bm::{INST_DEFS, Vm};

fn build_usage(out: &mut dyn Write) {
    let _ = write!(
        out,
        "Usage: bang build [OPTIONS] <input.bang>\n\
         OPTIONS:\n\
         \x20   -o <output>    Provide output path\n\
         \x20   -t <target>    Output target. Default is `bm`.\n\
         \x20                  Provide `list` to get the list of all available targets.\n\
         \x20   -s <bytes>     Local variables stack size in bytes. (default {DEFAULT_STACK_SIZE})\n\
         \x20   -werror        Treat warnings as errors\n\
         \x20   -checked       Make native programs fault as the virtual machine does.\n\
         \x20   -h             Print this help to stdout\n"
    );
}

fn run_usage(out: &mut dyn Write) {
    let _ = write!(
        out,
        "Usage: bang run [OPTIONS] <input.bang>\n\
         OPTIONS:\n\
         \x20   -t             Enable trace mode\n\
         \x20   -s <bytes>     Local variables stack size in bytes. (default {DEFAULT_STACK_SIZE})\n\
         \x20   -werror        Treat warnings as errors\n\
         \x20   -h             Print this help to stdout\n"
    );
}

fn usage(out: &mut dyn Write) {
    let _ = write!(
        out,
        "Usage: bang [SUBCOMMANDS]\n\
         \x20   build   Build the specified source code file.\n\
         \x20   run     Build the specified source code file and run it.\n\
         \x20   help    Print this message to stdout.\n"
    );
}

fn die(parts: &[&[u8]]) -> ! {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(&parts.concat());
    let _ = err.write_all(b"\n");
    exit(1);
}

/// `strtoumax(s, &end, 10)` accepted only if all of `s` is a number: leading
/// white space, an optional sign (a minus wraps), digits; overflow saturates.
fn parse_size(s: &[u8]) -> Option<u64> {
    let s = s.trim_ascii_start();
    let (negative, digits) = match s.first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value = digits.iter().try_fold(0u64, |acc, &d| {
        acc.checked_mul(10)?.checked_add(u64::from(d - b'0'))
    });
    Some(match (value, negative) {
        (None, _) => u64::MAX,
        (Some(v), true) => v.wrapping_neg(),
        (Some(v), false) => v,
    })
}

/// The flags both subcommands share, and the input.
struct Common {
    input: Option<OsString>,
    stack_size: u64,
}

impl Common {
    fn new() -> Common {
        Common {
            input: None,
            stack_size: DEFAULT_STACK_SIZE,
        }
    }

    /// Handles `-s <bytes>`, whose value is the next argument.
    fn stack_size_flag(
        &mut self,
        args: &mut impl Iterator<Item = OsString>,
        usage: fn(&mut dyn Write),
    ) {
        let Some(value) = args.next() else {
            usage(&mut std::io::stderr());
            die(&[b"ERROR: no value is provided for flag `-s`"]);
        };
        match parse_size(value.as_bytes()) {
            Some(size) => self.stack_size = size,
            None => {
                usage(&mut std::io::stderr());
                die(&[
                    b"ERROR: `",
                    value.as_bytes(),
                    b"` is not a valid size of the stack",
                ]);
            }
        }
    }

    fn set_input(&mut self, path: OsString) {
        if let Some(first) = &self.input {
            die(&[
                b"ERROR: input file path is already specified as `",
                first.as_bytes(),
                b"`. Multiple file paths are not supported yet",
            ]);
        }
        self.input = Some(path);
    }
}

fn read_input(path: &OsStr) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| {
        // No line break at the end, as upstream.
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(b"ERROR: could not read file `");
        let _ = err.write_all(path.as_bytes());
        let _ = write!(err, "`: {}", basm::os_reason(&e));
        exit(1);
    })
}

/// Parses and compiles; prints the diagnostics and exits on failure.
fn compile(text: &[u8], path: &OsStr, options: Options) -> bm::Program {
    let report = |diagnostics: &[bang::Diag]| {
        let mut err = std::io::stderr().lock();
        for d in diagnostics {
            let _ = err.write_all(&d.render(path.as_bytes()));
        }
    };
    let module = bang::parse(text).unwrap_or_else(|e| {
        report(&e.0);
        exit(1);
    });
    match bang::compile(&module, options) {
        Ok(output) => {
            report(&output.diagnostics);
            output.program
        }
        Err(e) => {
            report(&e.0);
            exit(1);
        }
    }
}

fn build(mut args: impl Iterator<Item = OsString>) {
    let mut common = Common::new();
    let mut output: Option<OsString> = None;
    let mut target = Target::Bm;
    let mut warnings_as_errors = false;
    let mut checked = false;
    while let Some(flag) = args.next() {
        match flag.as_bytes() {
            b"-o" => {
                let Some(value) = args.next() else {
                    build_usage(&mut std::io::stderr());
                    die(&[b"ERROR: no value is provided for flag `-o`"]);
                };
                output = Some(value);
            }
            b"-t" => {
                let Some(name) = args.next() else {
                    build_usage(&mut std::io::stderr());
                    die(&[b"ERROR: no value is provided for flag `-t`"]);
                };
                if name.as_bytes() == b"list" {
                    let mut out = String::from("Available targets:\n");
                    for t in Target::ALL {
                        out.push_str(&format!("  {}\n", t.name()));
                    }
                    print!("{out}");
                    exit(0);
                }
                match Target::from_name(name.as_bytes()) {
                    Some(t) => target = t,
                    None => {
                        build_usage(&mut std::io::stderr());
                        die(&[b"ERROR: unknown target: `", name.as_bytes(), b"`"]);
                    }
                }
            }
            b"-s" => common.stack_size_flag(&mut args, build_usage),
            b"-h" => {
                build_usage(&mut std::io::stdout());
                exit(0);
            }
            b"-werror" => warnings_as_errors = true,
            b"-checked" => checked = true,
            _ => common.set_input(flag),
        }
    }
    let Some(input) = common.input else {
        build_usage(&mut std::io::stderr());
        die(&[b"ERROR: no input file path was provided"]);
    };
    if checked && target == Target::Bm {
        build_usage(&mut std::io::stderr());
        die(&[b"ERROR: flag `-checked` applies to native targets, not to `bm`"]);
    }
    let output = output
        .unwrap_or_else(|| OsString::from_vec(basm::default_output(input.as_bytes(), target)));
    let text = read_input(&input);
    let options = Options {
        stack_size: common.stack_size,
        warnings_as_errors,
    };
    let program = compile(&text, &input, options);

    let bytes = match target {
        Target::Bm => {
            let mut bytes = Vec::new();
            if let Err(e) = program.write(&mut bytes) {
                die(&[b"ERROR: ", e.to_string().as_bytes()]);
            }
            bytes
        }
        _ => assembly(program, target, checked),
    };
    if let Err((what, e)) = basm::write_output(Path::new(&output), &bytes) {
        die(&[
            b"ERROR: Could not ",
            what.as_bytes(),
            b" file `",
            output.as_bytes(),
            b"`: ",
            basm::os_reason(&e).as_bytes(),
        ]);
    }
}

/// The assembly text of `program` for a native target. Instructions have no
/// source file, so they are all located at line 0 of an unnamed one.
fn assembly(program: bm::Program, target: Target, checked: bool) -> Vec<u8> {
    let mut sources = Sources::new();
    let file = sources
        .add(Path::new(""), Vec::new())
        .unwrap_or_else(|e| die(&[b"ERROR: ", e.to_string().as_bytes()]));
    let loc = basm::Loc { file, line: 0 };
    let n = program.insts.len();
    let assembled = Assembled {
        program,
        locations: vec![loc; n],
        operand_types: vec![bm::Type::Any; n],
        entry_location: loc,
        labels: Vec::new(),
    };
    let text = match target {
        Target::Bm => unreachable!("handled by the caller"),
        Target::NasmLinuxX86_64 => basm::nasm_with(&assembled, &sources, basm::Os::Linux, checked),
        Target::NasmFreebsdX86_64 => {
            basm::nasm_with(&assembled, &sources, basm::Os::FreeBsd, checked)
        }
        Target::NasmWindowsX86_64 => {
            basm::nasm_with(&assembled, &sources, basm::Os::Windows, checked)
        }
        Target::NasmMacosX86_64 => basm::nasm_with(&assembled, &sources, basm::Os::MacOs, checked),
        Target::GasFreebsdArm64 => basm::gas_arm64_with(&assembled, checked),
    };
    text.unwrap_or_else(|e| {
        let _ = std::io::stderr().write_all(&sources.render(&e));
        exit(1);
    })
}

/// What trace mode prints before an instruction: its name and operand.
fn trace_inst(vm: &Vm) {
    let mut err = std::io::stderr().lock();
    let Some(inst) = vm.program().get(vm.ip() as usize) else {
        // Past the program the reference reads an all-zero slot.
        let _ = writeln!(err, "nop");
        return;
    };
    let def = INST_DEFS.get(inst.op as usize);
    let _ = write!(err, "{}", def.map_or("?", |d| d.name));
    if def.is_some_and(|d| d.operand.is_some()) {
        let _ = write!(err, " {}", inst.operand);
    }
    let _ = writeln!(err);
}

/// The first five 8-byte cells of memory.
fn trace_memory(vm: &Vm) {
    let mut err = std::io::stderr().lock();
    for cell in 0..5usize {
        let start = cell * 8;
        let _ = write!(err, "  {start:04X}:");
        for byte in &vm.memory()[start..start + 8] {
            let _ = write!(err, " {byte:02X}");
        }
        let _ = writeln!(err);
    }
}

fn run(mut args: impl Iterator<Item = OsString>) {
    let mut common = Common::new();
    let mut trace = false;
    let mut warnings_as_errors = false;
    while let Some(flag) = args.next() {
        match flag.as_bytes() {
            b"-t" => trace = true,
            b"-h" => {
                run_usage(&mut std::io::stdout());
                exit(0);
            }
            b"-s" => common.stack_size_flag(&mut args, run_usage),
            b"-werror" => warnings_as_errors = true,
            _ => common.set_input(flag),
        }
    }
    let Some(input) = common.input else {
        run_usage(&mut std::io::stderr());
        die(&[b"ERROR: no input file is provided"]);
    };
    let text = read_input(&input);
    let options = Options {
        stack_size: common.stack_size,
        warnings_as_errors,
    };
    let program = compile(&text, &input, options);

    let mut vm = Vm::new();
    vm.load(&program)
        .unwrap_or_else(|e| die(&[b"ERROR: ", e.to_string().as_bytes()]));
    for name in program.externals.iter().map(|n| n.as_bytes()) {
        // Only `write` is ever declared by the compiler.
        let pushed = match name {
            b"write" => vm.push_native(natives::write_stdout),
            other => {
                eprintln!(
                    "WARNING: unknown native `{}`",
                    String::from_utf8_lossy(other)
                );
                continue;
            }
        };
        pushed.unwrap_or_else(|e| die(&[b"ERROR: ", e.to_string().as_bytes()]));
    }

    if !trace {
        if let Err(fault) = vm.run(-1) {
            die(&[b"ERROR: ", fault.name().as_bytes()]);
        }
        return;
    }
    while !vm.is_halted() {
        if trace {
            trace_inst(&vm);
        }
        let result = vm.step();
        if trace {
            trace_memory(&vm);
        }
        if let Err(fault) = result {
            die(&[b"ERROR: ", fault.name().as_bytes()]);
        }
    }
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let Some(subcommand) = args.next() else {
        usage(&mut std::io::stderr());
        die(&[b"ERROR: subcommands is not specified"]);
    };
    match subcommand.as_bytes() {
        b"build" => build(args),
        b"run" => run(args),
        b"help" => usage(&mut std::io::stdout()),
        other => {
            usage(&mut std::io::stderr());
            die(&[b"ERROR: unknown subcommand `", other, b"`"]);
        }
    }
}
