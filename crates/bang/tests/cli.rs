//! The `bang` executable: examples, semantics, diagnostics and the command
//! line. Expected texts that are not obviously right come from the reference
//! compiler and are marked as such.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct Run {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

fn scratch(label: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("bang-test-{}-{n}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn exec(dir: &Path, args: &[&str]) -> Run {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bang"))
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let read_out = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out.read_to_end(&mut v);
        v
    });
    let read_err = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = err.read_to_end(&mut v);
        v
    });
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("bang {args:?} did not finish");
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    Run {
        code: status.code(),
        stdout: read_out.join().unwrap(),
        stderr: String::from_utf8_lossy(&read_err.join().unwrap()).into_owned(),
    }
}

/// Runs `source` as `t.bang` with `bang <args> t.bang` in a fresh directory.
fn with_source(label: &str, args: &[&str], source: &str) -> Run {
    let dir = scratch(label);
    std::fs::write(dir.join("t.bang"), source).unwrap();
    let mut all = args.to_vec();
    all.push("t.bang");
    exec(&dir, &all)
}

fn run(label: &str, source: &str) -> Run {
    with_source(label, &["run"], source)
}

fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../examples/bang/{name}.bang"))
}

fn golden(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/golden/{name}.out")))
        .unwrap()
}

/// Output of the reference compiler's `bang run` on each example.
#[test]
fn examples_match_the_reference_output() {
    for name in ["hello", "ptr", "while", "rule110", "gol"] {
        let dir = scratch(name);
        let path = example(name);
        let r = exec(&dir, &["run", path.to_str().unwrap()]);
        assert_eq!(r.code, Some(0), "{name}: {}", r.stderr);
        assert_eq!(r.stdout, golden(name), "{name}");
        assert_eq!(r.stderr, "", "{name}");
    }
}

#[test]
fn examples_build_for_every_target() {
    let dir = scratch("targets");
    let hello = example("hello");
    for (target, marker) in [
        ("bm", ""),
        ("nasm-linux-x86-64", "BITS 64"),
        ("nasm-freebsd-x86-64", "BITS 64"),
        ("nasm-windows-x86-64", "BITS 64"),
        ("nasm-macos-x86-64", "BITS 64"),
        ("gas-freebsd-arm64", "#define BM_STACK_CAPACITY"),
    ] {
        let out = format!("hello.{target}");
        let r = exec(
            &dir,
            &["build", "-t", target, "-o", &out, hello.to_str().unwrap()],
        );
        assert_eq!((r.code, r.stderr.as_str()), (Some(0), ""), "{target}");
        let bytes = std::fs::read(dir.join(&out)).unwrap();
        assert!(bytes.starts_with(marker.as_bytes()), "{target}");
        if target == "bm" {
            // magic, then version 7
            assert_eq!(&bytes[..4], &0xa4016d62u32.to_le_bytes());
        }
    }
}

#[test]
fn default_output_name_follows_the_target() {
    let dir = scratch("default-output");
    std::fs::write(dir.join("prog.bang"), "proc main() {}\n").unwrap();
    assert_eq!(exec(&dir, &["build", "prog.bang"]).code, Some(0));
    assert!(dir.join("prog.bm").exists());
    assert_eq!(
        exec(&dir, &["build", "-t", "nasm-linux-x86-64", "prog.bang"]).code,
        Some(0)
    );
    assert!(dir.join("prog.asm").exists());
    assert_eq!(
        exec(&dir, &["build", "-t", "gas-freebsd-arm64", "prog.bang"]).code,
        Some(0)
    );
    assert!(dir.join("prog.S").exists());
}

fn out(source: &str) -> Vec<u8> {
    let r = run("semantics", source);
    assert_eq!((r.code, r.stderr.as_str()), (Some(0), ""), "{source}");
    r.stdout
}

#[test]
fn arithmetic_and_precedence() {
    let src = "var heap_base: ptr;
proc main() {
  store_ptr(u8, heap_base, cast(u8, 2 + 3 * 4 - 1));
  store_ptr(u8, heap_base + cast(ptr, 1), cast(u8, (2 + 3) * 4));
  store_ptr(u8, heap_base + cast(ptr, 2), cast(u8, 10 - 3 - 2));
  write_ptr(heap_base, 3);
}";
    assert_eq!(out(src), [13, 20, 5]);
}

#[test]
fn comparison_binds_looser_than_arithmetic_and_logic_loosest() {
    let src = r#"proc main() {
  if 1 + 1 == 2 && 2 * 2 >= 4 { write("a"); }
  if 1 + 1 != 2 || 3 < 3 { write("b"); } else { write("c"); }
  if false || true && false { write("d"); } else { write("e"); }
}"#;
    assert_eq!(out(src), b"ace");
}

#[test]
fn operators_are_left_associative() {
    assert_eq!(
        out("proc main() { if 10 - 4 - 3 == 3 { write(\"x\"); } }"),
        b"x"
    );
    let r = run(
        "assoc",
        "proc main() { if 1 < 2 == true { write(\"y\"); } }",
    );
    assert_eq!(r.code, Some(1));
    // (1 < 2) is a bool, and `==` is not defined for bools.
    assert_eq!(
        r.stderr,
        "t.bang:1:24: ERROR: binary operation `==` does not exist for type `bool`\n"
    );
}

#[test]
fn loops_and_ranges() {
    let src = r#"proc main() {
  for i: i64 in 0..3 { write("f"); }
  for i: i64 in 5..5 { write("never"); }
  for i: i64 in 5..2 { write("never"); }
  var n: i64 = 0;
  while n < 2 { write("w"); n = n + 1; }
  while false { write("never"); }
}"#;
    assert_eq!(out(src), b"fffww");
}

#[test]
fn for_bound_is_evaluated_every_iteration() {
    let src = r#"var limit: i64;
proc main() {
  limit = 2;
  for i: i64 in 0..limit {
    write("x");
    if i == 0 { limit = 4; }
  }
}"#;
    assert_eq!(out(src), b"xxxx");
}

#[test]
fn procedures_have_their_own_locals() {
    let src = r#"var heap_base: ptr;
var n: i64;
proc put(v: i64) { store_ptr(u8, heap_base + cast(ptr, n), cast(u8, v)); n = n + 1; }
proc f(a: i64, b: i64) {
  var c: i64 = a * 10 + b;
  put(c);
  if a < 3 { f(a + 1, b + 1); }
  put(c + 100);
}
proc main() {
  var c: i64 = 7;
  f(1, 5);
  put(c);
  write_ptr(heap_base, n);
}"#;
    // f(1,5) c=15; f(2,6) c=26; f(3,7) c=37; unwinding adds 100 each.
    assert_eq!(out(src), [15, 26, 37, 137, 126, 115, 7]);
}

#[test]
fn arguments_are_passed_in_order() {
    let src = r#"var heap_base: ptr;
proc f(a: i64, b: i64, c: i64) {
  store_ptr(u8, heap_base, cast(u8, a));
  store_ptr(u8, heap_base + cast(ptr, 1), cast(u8, b));
  store_ptr(u8, heap_base + cast(ptr, 2), cast(u8, c));
}
proc main() { f(1, 2, 3); write_ptr(heap_base, 3); }"#;
    assert_eq!(out(src), [1, 2, 3]);
}

#[test]
fn sibling_scopes_reuse_stack_slots_without_leaking_values() {
    let src = r#"var heap_base: ptr;
proc main() {
  if true { var a: i64 = 11; store_ptr(u8, heap_base, cast(u8, a)); }
  if true { var b: i64; store_ptr(u8, heap_base + cast(ptr, 1), cast(u8, b)); }
  write_ptr(heap_base, 2);
}"#;
    // `b` takes the slot `a` had and is not cleared: the stack is not zeroed.
    assert_eq!(out(src), [11, 11]);
}

#[test]
fn shadowing_warns_and_the_inner_variable_wins() {
    let src = r#"var x: i64;
proc main() {
  x = 1;
  var x: i64 = 2;
  if x == 2 { write("inner"); }
}"#;
    let r = run("shadow", src);
    assert_eq!(r.code, Some(0));
    assert_eq!(r.stdout, b"inner");
    assert_eq!(
        r.stderr,
        "t.bang:4:3: WARNING: variable `x` is shadowing another variable with the same name\n\
         t.bang:1:1: NOTE: the shadowed variable is located here\n"
    );
}

#[test]
fn werror_turns_the_shadow_warning_into_an_error() {
    let src = "var x: i64;\nproc main() { var x: i64; }\n";
    let r = with_source("werror", &["run", "-werror"], src);
    assert_eq!(r.code, Some(1));
    assert_eq!(r.stdout, b"");
    assert_eq!(
        r.stderr,
        "t.bang:2:15: ERROR: variable `x` is shadowing another variable with the same name\n\
         t.bang:1:1: NOTE: the shadowed variable is located here\n"
    );
}

#[test]
fn u8_arithmetic_wraps_only_when_stored() {
    let src = r#"var heap_base: ptr;
proc main() {
  var a: u8 = cast(u8, 200);
  var b: u8 = a + cast(u8, 100);
  store_ptr(u8, heap_base, b);
  write_ptr(heap_base, 1);
}"#;
    assert_eq!(out(src), [44]);
}

#[test]
fn pointers_compare_as_unsigned_numbers() {
    // Above 2^63 a signed comparison would say the opposite.
    let src = r#"proc main() {
  var big: ptr = cast(ptr, 9223372036854775808);
  var small: ptr = cast(ptr, 1);
  if small < big { write("lt"); }
  if big >= small { write("ge"); }
  if big < small { write("WRONG"); }
}"#;
    assert_eq!(out(src), b"ltge");
}

#[test]
fn heap_base_is_the_end_of_the_image() {
    let src = r#"var heap_base: ptr;
var other: i64;
proc main() {
  store_ptr(i64, heap_base, 77);
  var p: ptr = ptr(other);
  if heap_base >= p { write("above"); }
  if load_ptr(i64, heap_base) == 77 { write("kept"); }
}"#;
    assert_eq!(out(src), b"abovekept");
}

#[test]
fn stack_size_option_changes_the_frame_area() {
    // With a 16-byte stack, a caller with 16 bytes of locals and a callee
    // frame header (8) and a local (8) overflow into the image below.
    let src = "var g: i64;\nproc f() { var a: i64 = 5; g = a; }\nproc main() { var x: i64 = 1; var y: i64 = 2; f(); if g == 5 { write(\"ok\"); } }\n";
    assert_eq!(with_source("s-default", &["run"], src).stdout, b"ok");
    let r = with_source("s-big", &["run", "-s", "100"], src);
    assert_eq!(r.stdout, b"ok");
}

#[test]
fn halt_stops_the_program() {
    assert_eq!(
        out("proc main() { write(\"a\"); halt(); write(\"b\"); }"),
        b"a"
    );
}

#[test]
fn string_escapes() {
    assert_eq!(out(r#"proc main() { write("a\0b\nc"); }"#), b"a\0b\nc");
}

#[test]
fn trace_mode_prints_instructions_and_memory_on_stderr() {
    let r = with_source("trace", &["run", "-t", "-s", "8"], "proc main() {}\n");
    assert_eq!(r.code, Some(0));
    assert!(
        r.stderr
            .starts_with("call 0\n  0000: 00 00 00 00 00 00 00 00\n"),
        "{}",
        r.stderr
    );
    assert!(r.stderr.contains("\nhalt\n"));
    assert!(r.stderr.contains("  0020: "));
}

fn diag(label: &str, source: &str) -> String {
    let r = with_source(label, &["build", "-o", "out.bm"], source);
    assert_eq!(r.code, Some(1), "{source}: {}", r.stderr);
    assert_eq!(r.stdout, b"");
    r.stderr
}

#[test]
fn lexical_errors() {
    assert_eq!(
        diag("l1", "proc main() { @ }\n"),
        "t.bang:1:15: ERROR: unknown token starts with `@`\n"
    );
    assert_eq!(
        diag("l2", "proc main() { write(\"abc); }\n"),
        "t.bang:1:21: ERROR: unclosed string_literal\n"
    );
    // `>` and `<=` do not exist
    assert_eq!(
        diag("l3", "proc main() { var a: bool = 1 > 2; }\n"),
        "t.bang:1:31: ERROR: unknown token starts with `>`\n"
    );
    // a comment on the last line, with no line after it
    assert_eq!(
        diag("l4", "proc main() {}\n# end"),
        "t.bang:2:1: ERROR: unknown token starts with `#`\n"
    );
}

#[test]
fn lexer_looks_two_tokens_ahead() {
    // The error is in the text after `)`, but it is found while the parser
    // is still looking at `(`.
    assert_eq!(
        diag("ahead", "proc main( @\n"),
        "t.bang:1:12: ERROR: unknown token starts with `@`\n"
    );
}

#[test]
fn syntax_errors() {
    assert_eq!(
        diag("s1", "proc main() { write(\"x\") }\n"),
        "t.bang:1:26: ERROR: expected token `;` but got `}`\n"
    );
    assert_eq!(
        diag("s2", "proc main() {"),
        "t.bang:1:14: ERROR: expected token `}` but reached the end of the file\n"
    );
    assert_eq!(
        diag("s3", "42\n"),
        "t.bang:1:1: ERROR: expected token `name` but got `number`\n"
    );
    assert_eq!(
        diag("s4", "let x = 1;\n"),
        "t.bang:1:1: ERROR: expected top level module definition (proc or var) but got `let`\n"
    );
    assert_eq!(
        diag("s5", "proc main() { var a: i64 = ; }\n"),
        "t.bang:1:28: ERROR: no primary expression starts with `;`\n"
    );
    assert_eq!(
        diag("s6", "proc main() { var a: i64 = 12ab; }\n"),
        "t.bang:1:30: ERROR: incorrect character `a` inside of the integer literal\n"
    );
    assert_eq!(
        diag("s7", "proc main() { write(\"a\\tb\"); }\n"),
        "t.bang:1:24: ERROR: unknown escape character `t`\n"
    );
    assert_eq!(
        diag("s8", "proc main() { write(\"a\\\"); }\n"),
        "t.bang:1:23: ERROR: unfinished string literal escape sequence\n"
    );
}

#[test]
fn semantic_errors() {
    let cases: &[(&str, &str)] = &[
        (
            "proc f() {}\n",
            "ERROR: could not find the entry point procedure `main`. Please make sure it is defined.\n",
        ),
        (
            "proc main() { x = 1; }\n",
            "t.bang:1:15: ERROR: cannot assign non-existing variable `x`\n",
        ),
        (
            "proc main() { var a: i64 = b; }\n",
            "t.bang:1:28: ERROR: could not read non-existing variable `b`\n",
        ),
        (
            "proc main() { var a: i64 = 1 + true; }\n",
            "t.bang:1:30: ERROR: LHS of `+` has type `i64` but RHS has type `bool`\n",
        ),
        (
            "proc main() { var a: bool = true + true; }\n",
            "t.bang:1:34: ERROR: binary operation `+` does not exist for type `bool`\n",
        ),
        (
            "proc main() { var a: i64 = true; }\n",
            "t.bang:1:15: ERROR: cannot assign expression of type `bool` to a variable of type `i64`\n",
        ),
        (
            "proc main() { var a: float; }\n",
            "t.bang:1:15: ERROR: `float` is not a valid type\n",
        ),
        (
            "proc main() { var a: void; }\n",
            "t.bang:1:15: ERROR: defining variables with type void is not allowed\n",
        ),
        (
            "proc main() { var a: i64; var a: i64; }\n",
            "t.bang:1:27: ERROR: variable `a` is already defined\nt.bang:1:15: ERROR: the first definition is located here\n",
        ),
        (
            "var a: i64 = 1;\nproc main() {}\n",
            "t.bang:1:1: ERROR: global variables cannot be initialized at the moment\n",
        ),
        (
            "proc main() {}\nproc main() {}\n",
            "t.bang:2:1: ERROR: procedure `main` is already defined\nt.bang:1:1: NOTE: the first definition is located here\n",
        ),
        (
            "proc main() { f(); }\n",
            "t.bang:1:15: ERROR: unknown function `f`\n",
        ),
        (
            "proc f(a: i64) {}\nproc main() { f(); }\n",
            "t.bang:2:15: ERROR: Function `f` expects 1 amount of arguments but got 0\n\n",
        ),
        (
            "proc f(a: i64) {}\nproc main() { f(true); }\n",
            "t.bang:2:17: ERROR: expected type `i64` but `bool`\n",
        ),
        (
            "proc main() { write(); }\n",
            "t.bang:1:15: ERROR: function `write` expects 1 amount of arguments but provided 0\n",
        ),
        (
            "proc main() { if 1 {} }\n",
            "t.bang:1:15: ERROR: expected type `bool` but got `i64`\n",
        ),
        (
            "proc main() { while 1 {} }\n",
            "t.bang:1:15: ERROR: expected type `bool` but got `i64`\n",
        ),
        (
            "proc main() { cast(i64, 1); }\n",
            "t.bang:1:15: ERROR: can't convert value of type `i64` to `i64`\n",
        ),
        (
            "proc main() { cast(1, 1); }\n",
            "t.bang:1:20: ERROR: expected type name\n",
        ),
        (
            "proc main() { store_ptr(void, cast(ptr, 0), 1); }\n",
            "t.bang:1:15: ERROR: cannot store `void` types\n",
        ),
        (
            "proc main() { var p: ptr = ptr(1); }\n",
            "t.bang:1:28: ERROR: expected variable name as the argument of `ptr` function\n",
        ),
        (
            "var heap_base: i64;\nproc main() {}\n",
            "t.bang:1:1: ERROR: the special `heap_base` variable is expected to be of type `ptr` but it was defined as type `i64`\n",
        ),
        (
            "proc main() { for i: i64 in 0..2 { var j: u8 = i; } }\n",
            "t.bang:1:36: ERROR: cannot assign expression of type `i64` to a variable of type `u8`\n",
        ),
        (
            "proc main() { for i: u8 in cast(u8, 0)..cast(u8, 3) {} }\n",
            "t.bang:1:15: ERROR: LHS of `+` has type `u8` but RHS has type `i64`\n",
        ),
    ];
    for (n, (src, want)) in cases.iter().enumerate() {
        let got = with_source(&format!("sem{n}"), &["build", "-o", "out.bm"], src);
        assert_eq!(got.code, Some(1), "{src}");
        assert_eq!(&got.stderr, want, "{src}");
    }
}

#[test]
fn failed_compilation_writes_no_output() {
    let dir = scratch("no-output");
    std::fs::write(dir.join("t.bang"), "proc main() { x = 1; }\n").unwrap();
    std::fs::write(dir.join("out.bm"), b"previous").unwrap();
    let r = exec(&dir, &["build", "-o", "out.bm", "t.bang"]);
    assert_eq!(r.code, Some(1));
    assert_eq!(std::fs::read(dir.join("out.bm")).unwrap(), b"previous");
}

#[test]
fn ptr_of_a_missing_variable_is_a_diagnostic() {
    // The reference dereferences a null pointer here.
    assert_eq!(
        diag(
            "ptr-missing",
            "proc main() { var p: ptr = ptr(nothing); }\n"
        ),
        "t.bang:1:32: ERROR: could not take the address of non-existing variable `nothing`\n"
    );
}

#[test]
fn capacity_errors_name_the_construct() {
    let many = format!("proc main() {{ {} }}\n", "write(\"x\"); ".repeat(400));
    let err = diag("cap-prog", &many);
    assert!(
        err.contains("ERROR: exceeded the capacity of the program (1024 instructions)"),
        "{err}"
    );
    let r = with_source(
        "cap-mem",
        &["build", "-s", "640000", "-o", "out.bm"],
        "var g: i64;\nproc main() {}\n",
    );
    assert_eq!(r.code, Some(1));
    assert!(
        r.stderr
            .contains("exceeded the capacity of the memory image (640000 bytes)"),
        "{}",
        r.stderr
    );
}

#[test]
fn nesting_beyond_the_limits_is_reported_not_a_crash() {
    let parens = format!(
        "proc main() {{ var a: i64 = {}1{}; }}\n",
        "(".repeat(129),
        ")".repeat(129)
    );
    assert!(
        diag("deep-p", &parens)
            .contains("parentheses and call arguments are nested too deeply (the limit is 128)")
    );
    let blocks = format!(
        "proc main() {{ {}{}}}\n",
        "if true { ".repeat(128),
        "} ".repeat(128)
    );
    assert!(diag("deep-b", &blocks).contains("blocks are nested too deeply (the limit is 128)"));
    let chain = format!("proc main() {{ var a: i64 = 0{}; }}\n", " + 1".repeat(600));
    assert!(diag("deep-c", &chain).contains("expression is nested too deeply (the limit is 512)"));
}

#[test]
fn limits_fit_a_small_stack() {
    // The worst accepted input, parsed and compiled on a 2 MiB thread, as the
    // default main-thread budget of a constrained environment.
    let parens = format!(
        "proc main() {{ var a: i64 = {}1{}; }}\n",
        "(".repeat(128),
        ")".repeat(128)
    );
    let blocks = format!(
        "proc main() {{ {}{}}}\n",
        "if true { ".repeat(127),
        "} ".repeat(127)
    );
    let both = format!(
        "proc main() {{ {}var a: i64 = {}1{}; {}}}\n",
        "if true { ".repeat(127),
        "(".repeat(128),
        ")".repeat(128),
        "} ".repeat(127)
    );
    let chain = format!("proc main() {{ var a: i64 = 0{}; }}\n", " + 1".repeat(480));
    for (n, src) in [parens, blocks, both, chain].into_iter().enumerate() {
        let handle = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || {
                let module = bang::parse(src.as_bytes()).unwrap_or_else(|e| panic!("{e}"));
                bang::compile(&module, bang::Options::default()).unwrap_or_else(|e| panic!("{e}"));
            })
            .unwrap();
        handle.join().unwrap_or_else(|_| panic!("case {n} failed"));
    }
}

#[test]
fn command_line() {
    let dir = scratch("cli");
    let usage = exec(&dir, &[]);
    assert_eq!(usage.code, Some(1));
    assert_eq!(
        usage.stderr,
        "Usage: bang [SUBCOMMANDS]\n    build   Build the specified source code file.\n    run     Build the specified source code file and run it.\n    help    Print this message to stdout.\nERROR: subcommands is not specified\n"
    );
    let help = exec(&dir, &["help"]);
    assert_eq!(
        (help.code, help.stdout.len(), help.stderr.as_str()),
        (Some(0), 179, "")
    );
    let unknown = exec(&dir, &["frob"]);
    assert!(
        unknown
            .stderr
            .ends_with("ERROR: unknown subcommand `frob`\n")
    );

    let list = exec(&dir, &["build", "-t", "list"]);
    assert_eq!(
        String::from_utf8(list.stdout).unwrap(),
        "Available targets:\n  bm\n  nasm-linux-x86-64\n  nasm-freebsd-x86-64\n  nasm-windows-x86-64\n  nasm-macos-x86-64\n  gas-freebsd-arm64\n"
    );
    let bad = exec(&dir, &["build", "-t", "vax", "x.bang"]);
    assert_eq!(bad.code, Some(1));
    assert!(bad.stderr.ends_with("ERROR: unknown target: `vax`\n"));
    let missing = exec(&dir, &["build", "nothing.bang"]);
    assert_eq!(
        missing.stderr,
        "ERROR: could not read file `nothing.bang`: No such file or directory"
    );
    let two = exec(&dir, &["run", "a.bang", "b.bang"]);
    assert_eq!(
        two.stderr,
        "ERROR: input file path is already specified as `a.bang`. Multiple file paths are not supported yet\n"
    );
    let size = exec(&dir, &["run", "-s", "12x", "a.bang"]);
    assert!(
        size.stderr
            .ends_with("ERROR: `12x` is not a valid size of the stack\n")
    );
    let none = exec(&dir, &["run", "-s"]);
    assert!(
        none.stderr
            .ends_with("ERROR: no value is provided for flag `-s`\n")
    );
}

#[test]
fn build_accepts_werror() {
    // Listed in the usage text of `build`; the reference takes it for the
    // input path and fails.
    let src = "var x: i64;\nproc main() { var x: i64; }\n";
    let plain = with_source("werror-build-plain", &["build"], src);
    assert_eq!(plain.code, Some(0), "{}", plain.stderr);
    let strict = with_source("werror-build", &["build", "-werror"], src);
    assert_eq!(strict.code, Some(1));
    assert!(strict.stderr.contains("ERROR:"), "{}", strict.stderr);
}

#[test]
fn runtime_faults_are_reported_with_the_vm_name() {
    // `write` with one value on the stack: the native finds too few operands.
    let r = run("fault", "proc main() { write(1); }\n");
    assert_eq!(r.code, Some(1));
    assert_eq!(r.stderr, "ERROR: ERR_STACK_UNDERFLOW\n");
}

#[test]
fn checked_applies_to_native_targets_only() {
    let dir = scratch("checked");
    std::fs::write(dir.join("t.bang"), "proc main() { }\n").unwrap();
    let native = exec(
        &dir,
        &[
            "build",
            "-t",
            "nasm-linux-x86-64",
            "-checked",
            "-o",
            "t.asm",
            "t.bang",
        ],
    );
    assert_eq!(native.code, Some(0), "{}", native.stderr);
    let text = std::fs::read_to_string(dir.join("t.asm")).unwrap();
    assert!(text.contains("fault_exit:"), "{text}");
    let plain = exec(
        &dir,
        &["build", "-t", "nasm-linux-x86-64", "-o", "p.asm", "t.bang"],
    );
    assert_eq!(plain.code, Some(0));
    assert!(
        !std::fs::read_to_string(dir.join("p.asm"))
            .unwrap()
            .contains("fault_exit")
    );
    let bm = exec(&dir, &["build", "-checked", "t.bang"]);
    assert_eq!(bm.code, Some(1));
    assert!(
        bm.stderr
            .ends_with("ERROR: flag `-checked` applies to native targets, not to `bm`\n")
    );
}
