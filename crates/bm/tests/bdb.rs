//! The `bdb` executable driven through standard input. The expected texts
//! were checked against the reference debugger by `difftest bdb`.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use bm::{Op, Program, RawInst};

const BANNER: &str = "BDB - The birtual machine debugger.\nType 'h' and enter for a quick help\nTODO(#467): BDB does not load symbols from a symbol table\n";

fn inst(op: Op, operand: u64) -> RawInst {
    RawInst {
        op: op as u32,
        operand,
    }
}

/// `main: call 3; halt; (padding) f: push 7; drop; ret`
fn program_file() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let program = Program {
        entry: 0,
        insts: vec![
            inst(Op::Call, 3),
            inst(Op::Halt, 0),
            inst(Op::Nop, 0),
            inst(Op::Push, 7),
            inst(Op::Drop, 0),
            inst(Op::Ret, 0),
        ],
        memory: b"ABCDEFGHIJKLMNOPQRSTUVWXYZ".to_vec(),
        memory_capacity: 26,
        externals: vec![],
    };
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("bdb-test-{}-{n}.bm", std::process::id()));
    let mut bytes = Vec::new();
    program.write(&mut bytes).unwrap();
    std::fs::write(&path, bytes).unwrap();
    path
}

struct Session {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn session(args: &[&std::ffi::OsStr], input: &str) -> Session {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bdb"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    Session {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn debug(input: &str) -> Session {
    let path = program_file();
    let s = session(&[path.as_os_str()], input);
    let _ = std::fs::remove_file(path);
    s
}

#[test]
fn quits_and_reaches_end_of_input() {
    for input in ["q\n", ""] {
        let s = debug(input);
        assert_eq!(s.code, Some(0));
        assert_eq!(s.stdout, format!("{BANNER}(bdb) Bye\n"));
        assert_eq!(s.stderr, "");
    }
}

#[test]
fn needs_a_file() {
    let s = session(&[], "");
    assert_eq!(s.code, Some(1));
    assert_eq!(s.stderr, "usage: bdb <executable>\n");
    assert_eq!(s.stdout, "");
}

#[test]
fn steps_and_repeats_the_last_command() {
    let s = debug("r\nr\ny\ns\n\n\n");
    assert_eq!(s.code, Some(0));
    // Restarting loads the program again, which prints the notice again.
    assert!(s.stdout.starts_with(BANNER));
    let steps: Vec<&str> = s.stdout.lines().filter(|l| l.contains("-> ")).collect();
    assert_eq!(steps.len(), 3);
}

#[test]
fn step_before_run_is_refused() {
    let s = debug("s\n");
    assert_eq!(s.stderr, "ERR : Program is not being run\n");
    assert_eq!(s.stdout, format!("{BANNER}(bdb) -> call 3\n(bdb) Bye\n"));
}

#[test]
fn breakpoints_stop_the_run() {
    let s = debug("b 4\nr\nc\n");
    assert_eq!(
        s.stdout,
        format!(
            "{BANNER}(bdb) INFO : Breakpoint set at 4\n(bdb) Hit breakpoint at 4 label ''\n(bdb) Program halted.\n(bdb) Bye\n"
        )
    );
}

#[test]
fn any_breakpoint_can_be_deleted() {
    // The reference stops on an assertion unless the breakpoint is the first.
    let s = debug("b 3\nb 4\nb 5\nd 5\nd 4\nd 3\nd 3\nr\n");
    assert_eq!(s.code, Some(0));
    assert_eq!(s.stderr, "ERR : No such breakpoint\n");
    assert!(s.stdout.contains("INFO : Deleted breakpoint at 5\n"));
    assert!(s.stdout.contains("INFO : Deleted breakpoint at 3\n"));
    assert!(s.stdout.ends_with("(bdb) Program halted.\n(bdb) Bye\n"));
}

#[test]
fn step_over_skips_the_call() {
    // The restart drops the empty label the breakpoint had, with a warning.
    let s = debug("r\nb 1\nr\ny\nn\n");
    assert!(s.stdout.contains("Hit breakpoint at 1\n"), "{}", s.stdout);
    assert_eq!(
        s.stderr,
        "INFO : Program has halted.\nWARNING: label `` got removed\n"
    );
}

#[test]
fn memory_and_stack_dumps() {
    let s = debug("x 0 20\nx 24 8\np\n");
    assert_eq!(
        s.stdout,
        format!(
            "{BANNER}(bdb) 00000000: 41 42 43 44 45 46 47 48 49 4A 4B 4C 4D 4E 4F 50\n00000010: 51 52 53 54\n(bdb) 00000018: 59 5A 00 00 00 00 00 00\n(bdb) Stack:\n  [empty]\n(bdb) Bye\n"
        )
    );
}

#[test]
fn bad_input_is_reported_not_fatal() {
    let s = debug("x zz 1\nb nope\nz\nd 9\n");
    assert_eq!(s.code, Some(0));
    assert_eq!(
        s.stderr,
        "ERR : Cannot parse address, label or constant `zz`\nERR : `nope` is not a number\n?\nERR : No such breakpoint\n"
    );
}

#[test]
fn continuing_a_halted_program_is_refused() {
    let s = debug("r\nc\n");
    assert_eq!(s.code, Some(0));
    assert_eq!(s.stderr, "ERR : Program is not being run\n");
    assert!(
        s.stdout
            .ends_with("(bdb) Program halted.\n(bdb) (bdb) Bye\n")
    );
}

#[test]
fn long_lines_are_read_in_pieces() {
    // 31 bytes per piece: the tail of this line is a second command, `h`.
    let line = format!("w{}h\n", " ".repeat(30));
    let s = debug(&line);
    assert!(s.stdout.contains("ip = 0\n"));
    assert!(s.stdout.contains("q - quit\n"));
}

#[test]
fn unreadable_programs_are_reported() {
    let s = session(&["/nonexistent/program.bm".as_ref()], "");
    assert_eq!(s.code, Some(1));
    assert!(s.stderr.starts_with("ERROR: Could not open file"));
}
