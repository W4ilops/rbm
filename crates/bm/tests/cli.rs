//! Black-box tests of `bme` and `bmr`: stdout, stderr, exit status and the
//! deadlines that keep a misbehaving binary from hanging the test run.
//! Programs are built in memory with the `.bm` writer; no C toolchain needed.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use bm::{ExternalName, Op, Program, RawInst};

const DEADLINE: Duration = Duration::from_secs(10);

fn program(insts: &[(Op, u64)], memory: &[u8], externals: &[&[u8]]) -> Vec<u8> {
    let p = Program {
        entry: 0,
        insts: insts
            .iter()
            .map(|&(op, operand)| RawInst {
                op: op as u32,
                operand,
            })
            .collect(),
        memory: memory.to_vec(),
        memory_capacity: memory.len() as u64,
        externals: externals
            .iter()
            .map(|n| ExternalName::new(n).unwrap())
            .collect(),
    };
    let mut bytes = Vec::new();
    p.write(&mut bytes).unwrap();
    bytes
}

/// `write` of "hi\n", then halt.
fn hello() -> Vec<u8> {
    use Op::*;
    program(
        &[(Push, 0), (Push, 3), (Native, 0), (Halt, 0)],
        b"hi\n",
        &[b"write"],
    )
}

/// A scratch directory removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let path = std::env::temp_dir().join(format!("bm-cli-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Dir(path)
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Output {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

/// Waits for `child` until the deadline, killing and reaping it on timeout.
fn wait(child: &mut Child, what: &str) -> std::process::ExitStatus {
    let end = Instant::now() + DEADLINE;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{what} did not finish within {DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn run(bin: &str, args: &[&Path]) -> Output {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The outputs here are small, so waiting before reading cannot block the child.
    let status = wait(&mut child, bin);
    let (mut stdout, mut stderr) = (String::new(), String::new());
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    Output {
        stdout,
        stderr,
        code: status.code(),
    }
}

fn bme(args: &[&str]) -> Output {
    let args: Vec<&Path> = args.iter().map(Path::new).collect();
    run(env!("CARGO_BIN_EXE_bme"), &args)
}

fn bmr(args: &[&str]) -> Output {
    let args: Vec<&Path> = args.iter().map(Path::new).collect();
    run(env!("CARGO_BIN_EXE_bmr"), &args)
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn bme_runs_a_program() {
    let dir = Dir::new("bme-hello");
    let file = dir.file("hello.bm", &hello());
    let out = bme(&[path(&file)]);
    assert_eq!(
        (out.stdout.as_str(), out.stderr.as_str(), out.code),
        ("hi\n", "", Some(0))
    );
}

#[test]
fn bme_help_and_usage_errors() {
    let out = bme(&["-h"]);
    assert_eq!(out.code, Some(0));
    assert!(out.stdout.contains("OPTIONS:") && out.stderr.is_empty());

    let out = bme(&[]);
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("Usage:"));
    assert!(out.stderr.ends_with("ERROR: input was not provided\n"));

    let out = bme(&["-l"]);
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr
            .ends_with("ERROR: No argument is provided for flag `-l`\n")
    );

    let out = bme(&["a.bm", "b.bm"]);
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr
            .contains("input file is already provided as `a.bm`")
    );
}

#[test]
fn bme_faults_name_the_error_and_exit_1() {
    use Op::*;
    let dir = Dir::new("bme-faults");
    for (name, insts, fault) in [
        (
            "div0",
            &[(Push, 1), (Push, 0), (DivU, 0)][..],
            "ERR_DIV_BY_ZERO",
        ),
        ("underflow", &[(Drop, 0)][..], "ERR_STACK_UNDERFLOW"),
        ("falloff", &[(Nop, 0)][..], "ERR_ILLEGAL_INST_ACCESS"),
        (
            "badmem",
            &[(Push, 640_000), (Read8U, 0)][..],
            "ERR_ILLEGAL_MEMORY_ACCESS",
        ),
        (
            "shift",
            &[(Push, 1), (Push, 64), (Shl, 0)][..],
            "ERR_INVALID_SHIFT",
        ),
        (
            "overflow",
            &[(Push, i64::MIN as u64), (Push, u64::MAX), (DivI, 0)][..],
            "ERR_ARITHMETIC_OVERFLOW",
        ),
    ] {
        let file = dir.file(name, &program(insts, &[], &[]));
        let out = bme(&[path(&file)]);
        assert_eq!(out.stderr, format!("ERROR: {fault}\n"), "{name}");
        assert_eq!((out.stdout.as_str(), out.code), ("", Some(1)), "{name}");
    }
}

#[test]
fn bme_step_limit() {
    let dir = Dir::new("bme-limit");
    let file = dir.file("hello.bm", &hello());
    // Two steps stop before the native call; running out of steps is a success.
    let out = bme(&["-l", "2", path(&file)]);
    assert_eq!((out.stdout.as_str(), out.code), ("", Some(0)));
    let out = bme(&["-l", "3", path(&file)]);
    assert_eq!((out.stdout.as_str(), out.code), ("hi\n", Some(0)));
    let out = bme(&["-l", "0", path(&file)]);
    assert_eq!((out.stdout.as_str(), out.code), ("", Some(0)));
}

#[test]
fn bme_loader_and_native_errors() {
    use Op::*;
    let dir = Dir::new("bme-errors");
    let out = bme(&["does-not-exist.bm"]);
    assert_eq!(out.code, Some(1));
    assert_eq!(
        out.stderr,
        "ERROR: Could not open file `does-not-exist.bm`: No such file or directory\n"
    );

    let junk = dir.file("junk.bm", &[1, 2, 3]);
    let out = bme(&[path(&junk)]);
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("Could not read meta data from file"));

    let unknown = dir.file("unknown.bm", &program(&[(Halt, 0)], &[], &[b"nope"]));
    let out = bme(&[path(&unknown)]);
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr
            .starts_with("ERROR: could not find external native function `nope`.")
    );

    let external = dir.file(
        "external.bm",
        &program(
            &[(Push, 5), (Native, 0), (Drop, 0), (Halt, 0)],
            b"hi\n",
            &[b"external"],
        ),
    );
    let out = bme(&[path(&external)]);
    assert_eq!(
        (out.stdout.as_str(), out.stderr.as_str(), out.code),
        ("", "", Some(0))
    );

    // A library that cannot be opened ends the run before the program is read;
    // the text after the colon is the system's. `difftest native` compares
    // this and real libraries with the reference.
    let out = bme(&["-n", "/nonexistent/lib.so", path(&external)]);
    assert_eq!((out.stdout.as_str(), out.code), ("", Some(1)));
    assert!(
        out.stderr
            .starts_with("ERROR: could not load object `/nonexistent/lib.so`: "),
        "{}",
        out.stderr
    );
}

#[test]
fn bme_accepts_the_maximum_number_of_externals() {
    let dir = Dir::new("bme-1024");
    let file = dir.file(
        "ext.bm",
        &program(&[(Op::Halt, 0)], &[], &vec![&b"write"[..]; 1024]),
    );
    let out = bme(&[path(&file)]);
    assert_eq!((out.stderr.as_str(), out.code), ("", Some(0)));
}

/// Regression: with stdout closed by the reader, upstream dies of SIGPIPE
/// while the Rust runtime used to ignore the error and keep looping.
#[test]
fn bme_terminates_when_stdout_closes() {
    use Op::*;
    let dir = Dir::new("bme-pipe");
    let file = dir.file(
        "spam.bm",
        &program(
            &[(Push, 0), (Push, 3), (Native, 0), (Jmp, 0)],
            b"hi\n",
            &[b"write"],
        ),
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_bme"))
        .arg(&file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut first = [0u8; 6];
    stdout.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"hi\nhi\n");
    drop(stdout);
    let started = Instant::now();
    let end = started + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("bme kept running after its stdout was closed");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(!status.success());
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(13), "upstream is killed by SIGPIPE");
    }
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn bmr_compares_and_saves_output() {
    let dir = Dir::new("bmr");
    let prog = dir.file("hello.bm", &hello());
    let same = dir.file("same.txt", b"hi\n");
    let out = bmr(&["-p", path(&prog), "-eo", path(&same)]);
    assert_eq!(
        (out.stdout.as_str(), out.code),
        ("Expected output\n", Some(0))
    );

    let differs = dir.file("differs.txt", b"ho\n");
    let out = bmr(&["-p", path(&prog), "-eo", path(&differs)]);
    assert_eq!(out.code, Some(1));
    assert_eq!(
        out.stderr,
        format!(
            "{}:1: ERROR: Expected output differs from the actual one.\n    Expected line: `ho`\n    Actual   line: `hi`\n",
            path(&differs)
        )
    );

    let longer = dir.file("longer.txt", b"hi\nmore\n");
    let out = bmr(&["-p", path(&prog), "-eo", path(&longer)]);
    assert_eq!(
        (out.stderr.as_str(), out.code),
        ("ERROR: Expected output is bigger\n", Some(1))
    );

    let saved = dir.0.join("actual.txt");
    let out = bmr(&["-p", path(&prog), "-ao", path(&saved)]);
    assert_eq!((out.stdout.as_str(), out.code), ("", Some(0)));
    assert_eq!(std::fs::read(&saved).unwrap(), b"hi\n");
}

#[test]
fn bmr_errors() {
    use Op::*;
    let dir = Dir::new("bmr-errors");
    let out = bmr(&[]);
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr
            .ends_with("ERROR: program file path is not provided\n")
    );

    let out = bmr(&["-x"]);
    assert_eq!(
        (out.stderr.as_str(), out.code),
        ("ERROR: unknown flag `-x`\n", Some(1))
    );

    let prog = dir.file("hello.bm", &hello());
    let out = bmr(&["-p", path(&prog)]);
    assert!(
        out.stderr
            .ends_with("ERROR: at least -ao or -eo is expected\n")
    );

    let fault = dir.file("underflow.bm", &program(&[(Drop, 0)], &[], &[]));
    let ao = dir.0.join("x.txt");
    let out = bmr(&["-p", path(&fault), "-ao", path(&ao)]);
    assert_eq!(
        (out.stderr.as_str(), out.code),
        ("ERROR: ERR_STACK_UNDERFLOW\n", Some(1))
    );

    let unknown = dir.file("unknown.bm", &program(&[(Halt, 0)], &[], &[b"nope"]));
    let out = bmr(&["-p", path(&unknown), "-ao", path(&ao)]);
    assert_eq!(
        (out.stderr.as_str(), out.code),
        (
            "ERROR: bmr does not provide native function `nope`\n",
            Some(1)
        )
    );
}

/// `bmr` appends one `write` after the declared externals, so `native N` works
/// in a program that declares none.
#[test]
fn bmr_extra_write_slot() {
    use Op::*;
    let dir = Dir::new("bmr-extra");
    let file = dir.file(
        "extra.bm",
        &program(
            &[(Push, 0), (Push, 3), (Native, 0), (Halt, 0)],
            b"hi\n",
            &[],
        ),
    );
    let expected = dir.file("expected.txt", b"hi\n");
    let out = bmr(&["-p", path(&file), "-eo", path(&expected)]);
    assert_eq!(
        (out.stdout.as_str(), out.code),
        ("Expected output\n", Some(0))
    );
}

/// Regression: 1024 declared externals plus the extra slot used to panic.
#[test]
fn bmr_external_capacity_boundary() {
    let dir = Dir::new("bmr-capacity");
    let ao = dir.0.join("x.txt");
    let ok = dir.file(
        "e1023.bm",
        &program(&[(Op::Halt, 0)], &[], &vec![&b"write"[..]; 1023]),
    );
    let out = bmr(&["-p", path(&ok), "-ao", path(&ao)]);
    assert_eq!((out.stderr.as_str(), out.code), ("", Some(0)));

    let full = dir.file(
        "e1024.bm",
        &program(&[(Op::Halt, 0)], &[], &vec![&b"write"[..]; 1024]),
    );
    let out = bmr(&["-p", path(&full), "-ao", path(&ao)]);
    assert_eq!(out.code, Some(1), "stderr: {}", out.stderr);
    assert!(!out.stderr.contains("panicked"), "stderr: {}", out.stderr);
    assert!(out.stderr.starts_with("ERROR: "), "stderr: {}", out.stderr);
}
