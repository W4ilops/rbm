//! The `bang` executable against the reference. Every case runs in two fresh
//! directories, once per build, and stdout, stderr, exit status and the output
//! file must be identical, except where the case says why they are not.
//!
//! Sources come from four places: upstream's examples (build for every target
//! and run), a hand-written corpus of valid programs and of each diagnostic,
//! the examples cut at every byte offset, and seeded token mutations and
//! generated programs.

use std::fs;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::check_upstream;
use crate::lex::parallel;
use crate::nasm::{Target as Text, explain_text};
use crate::proc::{Bounded, Captured, Error};

/// Wall-clock limit for one run of a compiled program.
const RUN: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq)]
enum Expect {
    Same,
    /// The port deliberately differs (a nesting limit); the case fails if it
    /// does not.
    Known(&'static str),
    /// The reference crashes (a signal, or an assertion that aborts); the port
    /// must exit 1 with an `ERROR:` line and no output file.
    ReferenceCrash,
    /// Assembly text that may differ in the instructions the port corrects.
    Text(Text),
}

struct Case {
    label: String,
    args: Vec<String>,
    source: Vec<u8>,
    expect: Expect,
}

fn case(label: impl Into<String>, args: &[&str], source: impl AsRef<[u8]>) -> Case {
    Case {
        label: label.into(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        source: source.as_ref().to_vec(),
        expect: Expect::Same,
    }
}

impl Case {
    fn expect(mut self, e: Expect) -> Case {
        self.expect = e;
        self
    }
}

struct Ran {
    out: Captured,
    files: Vec<(PathBuf, Vec<u8>)>,
}

fn run_one(bin: &Path, dir: &Path, c: &Case) -> Result<Ran, Error> {
    let mut cmd = Command::new(bin);
    cmd.arg0("bang").args(&c.args).current_dir(dir);
    let out = match cmd.run_bounded(None, RUN) {
        // Both builds hit the limit on a program that does not end.
        Err(Error::Timeout(_)) => Captured {
            status: std::process::ExitStatus::from_raw(0x7f00),
            stdout: b"<timeout>".to_vec(),
            stderr: Vec::new(),
        },
        other => other?,
    };
    let mut files = Vec::new();
    for e in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let p = e.map_err(|e| e.to_string())?.path();
        if p.file_name().is_some_and(|n| n != "t.bang") {
            files.push((
                p.file_name().map(PathBuf::from).unwrap_or_default(),
                fs::read(&p).map_err(|e| e.to_string())?,
            ));
        }
    }
    files.sort();
    Ok(Ran { out, files })
}

fn describe(r: &Ran) -> String {
    format!(
        "status {:?}/{:?} stdout {:?} stderr {:?} files {:?}",
        r.out.status.code(),
        r.out.status.signal(),
        String::from_utf8_lossy(&r.out.stdout),
        String::from_utf8_lossy(&r.out.stderr),
        r.files
            .iter()
            .map(|(p, b)| (p.display().to_string(), b.len()))
            .collect::<Vec<_>>()
    )
}

fn judge(
    c: &Case,
    tmp: &Path,
    oracle: &Path,
    rust: &Path,
) -> Result<Result<&'static str, String>, Error> {
    let base = tmp.join(&c.label);
    let _ = fs::remove_dir_all(&base);
    let (a, b) = (base.join("oracle"), base.join("rust"));
    for d in [&a, &b] {
        fs::create_dir_all(d).map_err(|e| e.to_string())?;
        fs::write(d.join("t.bang"), &c.source).map_err(|e| e.to_string())?;
    }
    let mut want = run_one(&oracle.join("plain/bang"), &a, c)?;
    // The port's usage text of `build` has one more flag.
    let flag = b"    -werror        Treat warnings as errors\n";
    for stream in [&mut want.out.stdout, &mut want.out.stderr] {
        let text = stream.clone();
        let at = text.windows(flag.len()).position(|w| w == flag);
        if let (Some(at), true) = (at, text.starts_with(b"Usage: bang build")) {
            let end = at + flag.len();
            stream.splice(
                end..end,
                b"    -checked       Make native programs fault as the virtual machine does.\n"
                    .iter()
                    .copied(),
            );
        }
    }
    let got = run_one(rust, &b, c)?;
    let streams = want.out.stdout == got.out.stdout
        && want.out.stderr == got.out.stderr
        && want.out.status.code() == got.out.status.code()
        && want.out.status.signal() == got.out.status.signal();
    let same = streams && want.files == got.files;
    let crashed = want.out.status.code().is_none()
        && want.out.status.signal().is_some_and(|s| s != 9)
        && got.out.status.code() == Some(1)
        && got.out.stdout.is_empty()
        && got.out.stderr.windows(7).any(|w| w == b"ERROR: ")
        && got.files.is_empty();
    let verdict = match c.expect {
        Expect::Same if same => Ok("same"),
        Expect::Same if crashed => Ok("crash"),
        Expect::Known(_) if !same => Ok("known"),
        Expect::Text(_) if !same && crashed => Ok("crash"),
        Expect::Text(kind)
            if streams
                && want.files.len() == got.files.len()
                && want.files.iter().zip(&got.files).all(|(w, g)| {
                    w.0 == g.0
                        && (w.1 == g.1
                            || explain_text(&w.1, &g.1, kind).is_ok_and(|d| !d.is_empty()))
                }) =>
        {
            Ok(if same { "same" } else { "known" })
        }
        Expect::ReferenceCrash
            if want.out.status.code().is_none_or(|c| c == 134)
                && got.out.status.code() == Some(1)
                && got.out.stdout.is_empty()
                && got.out.stderr.windows(7).any(|w| w == b"ERROR: ")
                && got.files.is_empty() =>
        {
            Ok("crash")
        }
        _ => Err(format!(
            "{}: {:?}\n  oracle: {}\n  rust:   {}",
            c.label,
            c.args,
            describe(&want),
            describe(&got)
        )),
    };
    if verdict.is_ok() {
        let _ = fs::remove_dir_all(&base);
    }
    Ok(verdict)
}

/// Linear congruential generator; the seeds are part of the case labels.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const TARGETS: [&str; 6] = [
    "bm",
    "nasm-linux-x86-64",
    "nasm-freebsd-x86-64",
    "nasm-windows-x86-64",
    "nasm-macos-x86-64",
    "gas-freebsd-arm64",
];

fn target_expect(target: &str) -> Expect {
    match target {
        "nasm-windows-x86-64" => Expect::Text(Text::Nasm(true)),
        "gas-freebsd-arm64" => Expect::Text(Text::Gas),
        _ => Expect::Same,
    }
}

/// A valid program for every construct, with its observable output.
fn valid_corpus() -> Vec<(&'static str, &'static str)> {
    vec![
        ("empty-main", "proc main() {}\n"),
        ("write", "proc main() { write(\"hi\\n\"); }\n"),
        ("escapes", "proc main() { write(\"a\\0b\\nc\"); }\n"),
        ("empty-string", "proc main() { write(\"\"); }\n"),
        (
            "comment",
            "# one\nproc main() { # two\n write(\"x\"); # three\n}\n\n",
        ),
        ("crlf", "proc main() {\r\n  write(\"x\");\r\n}\r\n"),
        (
            "arith",
            "var heap_base: ptr;\nproc main() {\n var a: i64 = 7 * 6 - 2 + 1;\n store_ptr(u8, heap_base, cast(u8, a));\n write_ptr(heap_base, 1);\n}\n",
        ),
        (
            "precedence",
            "var heap_base: ptr;\nproc main() {\n store_ptr(u8, heap_base, cast(u8, 2 + 3 * 4 - 1));\n store_ptr(u8, heap_base + cast(ptr, 1), cast(u8, (2 + 3) * 4));\n store_ptr(u8, heap_base + cast(ptr, 2), cast(u8, 10 - 3 - 2));\n write_ptr(heap_base, 3);\n}\n",
        ),
        (
            "bool-ops",
            "proc main() {\n if 1 < 2 && 3 >= 3 { write(\"a\"); }\n if 1 != 2 || false { write(\"b\"); }\n if 1 == 2 { write(\"c\"); } else { write(\"d\"); }\n if true && false || true { write(\"e\"); }\n}\n",
        ),
        (
            "while",
            "proc main() {\n var i: i64 = 0;\n while i < 5 { write(\"x\"); i = i + 1; }\n}\n",
        ),
        (
            "for",
            "proc main() {\n for i: i64 in 0..4 { write(\"y\"); }\n for j: i64 in 3..3 { write(\"never\"); }\n}\n",
        ),
        (
            "for-bound-expression",
            "proc main() {\n var n: i64 = 3;\n for i: i64 in 1..n + 2 { write(\"z\"); }\n}\n",
        ),
        (
            "nested-loops",
            "proc main() {\n for i: i64 in 0..3 { for j: i64 in 0..i { write(\"*\"); } write(\"\\n\"); }\n}\n",
        ),
        (
            "proc-args",
            "proc show(a: i64, b: i64) { if a < b { write(\"lt\"); } else { write(\"ge\"); } }\nproc main() { show(1, 2); show(2, 1); show(3, 3); }\n",
        ),
        (
            "recursion",
            "proc down(n: i64) { if n >= 1 { write(\"-\"); down(n - 1); } }\nproc main() { down(6); }\n",
        ),
        (
            "mutual-order",
            "proc a() { write(\"a\"); }\nproc b() { a(); write(\"b\"); }\nproc main() { b(); }\n",
        ),
        (
            "locals-and-frames",
            "proc f(x: i64) { var y: i64 = x * 2; if y < 10 { f(y + 1); } write(\"o\"); }\nproc main() { f(1); }\n",
        ),
        (
            "u8-ops",
            "var heap_base: ptr;\nproc main() {\n var a: u8 = cast(u8, 200);\n var b: u8 = cast(u8, 100);\n var c: u8 = a + b;\n store_ptr(u8, heap_base, c);\n if a < b { write(\"lt\"); } else { write(\"ge\"); }\n write_ptr(heap_base, 1);\n}\n",
        ),
        (
            "ptr-ops",
            "var heap_base: ptr;\nproc main() {\n var p: ptr = heap_base + cast(ptr, 2);\n store_ptr(u8, p, cast(u8, 65));\n store_ptr(u8, p + cast(ptr, 1), cast(u8, 66));\n write_ptr(p, 2);\n if p >= heap_base { write(\"!\"); }\n}\n",
        ),
        (
            "ptr-of-local",
            "proc main() {\n var x: i64 = 42;\n var p: ptr = ptr(x);\n store_ptr(i64, p, 43);\n if load_ptr(i64, p) == 43 { write(\"ok\"); }\n}\n",
        ),
        (
            "ptr-of-global",
            "var g: i64;\nproc main() { store_ptr(i64, ptr(g), 5); if g == 5 { write(\"g\"); } }\n",
        ),
        (
            "globals",
            "var a: i64;\nvar b: bool;\nvar c: u8;\nvar p: ptr;\nproc main() { a = 3; b = a < 4; c = cast(u8, 66); if b { write(\"y\"); } }\n",
        ),
        (
            "shadow-warning",
            "var x: i64;\nproc main() { var x: i64 = 1; if x == 1 { var x: i64 = 2; write(\"s\"); } }\n",
        ),
        (
            "shadow-param",
            "var n: i64;\nproc f(n: i64) { write(\"p\"); }\nproc main() { f(1); }\n",
        ),
        (
            "scope-reuse",
            "proc main() {\n if true { var a: i64 = 1; write(\"1\"); }\n if true { var b: i64 = 2; write(\"2\"); }\n var c: i64 = 3;\n}\n",
        ),
        (
            "halt",
            "proc main() { write(\"a\"); halt(); write(\"b\"); }\n",
        ),
        (
            "write-ptr-const-string",
            "proc main() { write_ptr(cast(ptr, 0), 0); }\n",
        ),
        (
            "bool-var",
            "proc main() { var b: bool = 1 < 2; var c: bool = b && true; if c { write(\"t\"); } }\n",
        ),
        (
            "heap-base-ok",
            "var heap_base: ptr;\nproc main() { store_ptr(i64, heap_base, 7); if load_ptr(i64, heap_base) == 7 { write(\"h\"); } }\n",
        ),
        (
            "heap-base-late",
            "proc main() { write(\"x\"); }\nvar heap_base: ptr;\n",
        ),
        ("var-self-init", "proc main() { var x: i64 = x; }\n"),
        (
            "int-wrap",
            "proc main() { var x: i64 = 9223372036854775807; var y: i64 = x + 1; if y < 0 { write(\"wrap\"); } }\n",
        ),
        (
            "int-overflow-literal",
            "proc main() { var x: i64 = 18446744073709551616; var y: i64 = 99999999999999999999999; if x == 0 { write(\"zero\"); } }\n",
        ),
        (
            "string-expression-statement",
            "proc main() { \"left over\"; write(\"x\"); }\n",
        ),
        (
            "no-else-block",
            "proc main() { if false { write(\"a\"); } write(\"b\"); }\n",
        ),
        (
            "else-if-chain",
            "proc main() { var x: i64 = 2; if x == 1 { write(\"1\"); } else { if x == 2 { write(\"2\"); } else { write(\"3\"); } } }\n",
        ),
        ("main-with-param", "proc main(a: i64) { write(\"x\"); }\n"),
        (
            "cast-u8-ptr",
            "var heap_base: ptr;\nproc main() { var c: u8 = cast(u8, 5); var p: ptr = cast(ptr, c); write_ptr(p, 0); }\n",
        ),
        (
            "unused-proc",
            "proc unused() { write(\"never\"); }\nproc main() { write(\"m\"); }\n",
        ),
        (
            "long-chain",
            "proc main() { var x: i64 = 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1; if x == 16 { write(\"16\"); } }\n",
        ),
        ("no-trailing-newline", "proc main() { write(\"x\"); }"),
        ("tabs-and-vt", "proc\tmain()\x0b{\x0cwrite(\"x\");\t}\n"),
    ]
}

/// One program per diagnostic the compiler and parser can produce.
fn error_corpus() -> Vec<(&'static str, &'static str)> {
    vec![
        ("empty-file", ""),
        ("only-comment-newline", "# c\n"),
        ("only-comment-no-newline", "# c"),
        ("comment-last-line", "proc main() {}\n# end"),
        ("comment-then-blank", "proc main() {}\n# end\n\n"),
        ("only-spaces", "   \n  \n"),
        ("no-main", "proc other() {}\n"),
        ("main-twice", "proc main() {}\nproc main() {}\n"),
        (
            "proc-twice-note",
            "proc f() {}\nproc g() {}\nproc f() {}\nproc main() {}\n",
        ),
        ("top-level-number", "42\n"),
        ("top-level-paren", "(\n"),
        ("top-level-keyword", "let x = 1;\n"),
        ("top-level-stmt", "write(\"x\");\n"),
        ("unknown-token-at", "proc main() { @ }\n"),
        ("unknown-token-gt", "proc main() { var a: bool = 1 > 2; }\n"),
        (
            "unknown-token-le",
            "proc main() { var a: bool = 1 <= 2; }\n",
        ),
        (
            "unknown-token-not",
            "proc main() { var a: bool = !true; }\n",
        ),
        (
            "unknown-token-amp",
            "proc main() { var a: bool = true & false; }\n",
        ),
        (
            "unknown-token-pipe",
            "proc main() { var a: bool = true | false; }\n",
        ),
        ("unknown-token-dot", "proc main() { var a: i64 = 1.5; }\n"),
        ("unknown-token-nonascii", "proc main() { \u{e9} }\n"),
        ("unknown-token-high-byte", "proc main() { \u{ff} }\n"),
        ("lex-error-ahead-of-parse-error", "proc main( ) ) @\n"),
        ("lex-error-two-ahead", "proc main() { var x: i64 = ; @\n"),
        ("unclosed-string", "proc main() { write(\"abc); }\n"),
        ("unclosed-string-last-line", "proc main() { write(\"abc"),
        (
            "string-with-backslash-quote",
            "proc main() { write(\"a\\\"b\"); }\n",
        ),
        ("unfinished-escape", "proc main() { write(\"abc\\\"); }\n"),
        ("unknown-escape-t", "proc main() { write(\"a\\tb\"); }\n"),
        ("unknown-escape-quote", "proc main() { write(\"\\q\"); }\n"),
        (
            "unknown-escape-high",
            "proc main() { write(\"\\\u{e9}\"); }\n",
        ),
        (
            "number-with-letter",
            "proc main() { var a: i64 = 12abc; }\n",
        ),
        (
            "number-with-underscore",
            "proc main() { var a: i64 = 1_000; }\n",
        ),
        ("number-hex", "proc main() { var a: i64 = 0x10; }\n"),
        (
            "name-starting-underscore",
            "proc _m() {}\nproc main() { _m(); }\n",
        ),
        ("expected-semicolon", "proc main() { write(\"x\") }\n"),
        ("expected-semicolon-eof", "proc main() { write(\"x\")"),
        ("missing-close-brace", "proc main() { write(\"x\");\n"),
        ("missing-close-paren", "proc main() { write(\"x\"; }\n"),
        ("missing-open-paren", "proc main { }\n"),
        ("missing-open-brace", "proc main()\n"),
        ("missing-name", "proc () {}\n"),
        ("proc-keyword-only", "proc"),
        ("var-keyword-only", "var"),
        ("var-no-type", "var x;\n"),
        ("var-no-colon", "var x i64;\n"),
        ("var-no-semicolon", "var x: i64\nproc main() {}\n"),
        ("var-bad-type", "var x: float;\nproc main() {}\n"),
        ("var-void", "var x: void;\nproc main() {}\n"),
        ("var-void-local", "proc main() { var x: void; }\n"),
        ("var-global-init", "var x: i64 = 1;\nproc main() {}\n"),
        (
            "var-global-twice",
            "var x: i64;\nvar x: i64;\nproc main() {}\n",
        ),
        (
            "var-local-twice",
            "proc main() { var x: i64; var x: i64; }\n",
        ),
        ("var-init-mismatch", "proc main() { var x: i64 = true; }\n"),
        (
            "var-init-void",
            "proc main() { var x: i64 = write(\"a\"); }\n",
        ),
        ("param-void", "proc f(a: void) {}\nproc main() {}\n"),
        ("param-bad-type", "proc f(a: str) {}\nproc main() {}\n"),
        ("param-dup", "proc f(a: i64, a: i64) {}\nproc main() {}\n"),
        ("param-missing-type", "proc f(a) {}\nproc main() {}\n"),
        (
            "param-trailing-comma",
            "proc f(a: i64,) {}\nproc main() {}\n",
        ),
        (
            "param-no-comma",
            "proc f(a: i64 b: i64) {}\nproc main() {}\n",
        ),
        ("param-eof", "proc f(a: i64"),
        ("assign-undefined", "proc main() { x = 1; }\n"),
        ("assign-mismatch", "proc main() { var x: i64; x = true; }\n"),
        ("assign-no-semicolon", "proc main() { var x: i64; x = 1 }\n"),
        ("read-undefined", "proc main() { var x: i64 = y; }\n"),
        (
            "read-out-of-scope",
            "proc main() { if true { var a: i64; } var b: i64 = a; }\n",
        ),
        ("call-unknown", "proc main() { nothing(); }\n"),
        (
            "call-later-proc",
            "proc main() { later(); }\nproc later() {}\n",
        ),
        (
            "call-arity-few",
            "proc f(a: i64) {}\nproc main() { f(); }\n",
        ),
        ("call-arity-many", "proc f() {}\nproc main() { f(1, 2); }\n"),
        (
            "call-arg-type",
            "proc f(a: i64) {}\nproc main() { f(true); }\n",
        ),
        (
            "call-arg-bad-param-type",
            "proc f(a: i64) {}\nproc main() { f(1); }\n",
        ),
        (
            "call-trailing-comma",
            "proc f(a: i64) {}\nproc main() { f(1,); }\n",
        ),
        (
            "call-missing-comma",
            "proc f(a: i64, b: i64) {}\nproc main() { f(1 2); }\n",
        ),
        (
            "call-leading-comma",
            "proc f(a: i64) {}\nproc main() { f(,1); }\n",
        ),
        ("call-eof", "proc main() { f("),
        ("write-arity", "proc main() { write(); }\n"),
        ("write-arity-many", "proc main() { write(\"a\", \"b\"); }\n"),
        (
            "write-ptr-arity",
            "proc main() { write_ptr(cast(ptr, 0)); }\n",
        ),
        ("write-ptr-types", "proc main() { write_ptr(1, 1); }\n"),
        (
            "write-ptr-size-type",
            "proc main() { write_ptr(cast(ptr, 0), true); }\n",
        ),
        ("ptr-arity", "proc main() { ptr(); }\n"),
        ("ptr-not-var", "proc main() { var p: ptr = ptr(1); }\n"),
        (
            "ptr-undefined",
            "proc main() { var p: ptr = ptr(nothing); }\n",
        ),
        ("cast-arity", "proc main() { cast(i64); }\n"),
        (
            "cast-not-type",
            "proc main() { var a: i64 = cast(1, 2); }\n",
        ),
        (
            "cast-bad-type",
            "proc main() { var a: i64 = cast(float, 2); }\n",
        ),
        (
            "cast-i64-to-i64",
            "proc main() { var a: i64 = cast(i64, 2); }\n",
        ),
        (
            "cast-bool-to-i64",
            "proc main() { var a: i64 = cast(i64, true); }\n",
        ),
        (
            "cast-ptr-to-u8",
            "proc main() { var a: u8 = cast(u8, cast(ptr, 1)); }\n",
        ),
        (
            "cast-u8-to-i64",
            "proc main() { var a: i64 = cast(i64, cast(u8, 1)); }\n",
        ),
        (
            "store-arity",
            "proc main() { store_ptr(u8, cast(ptr, 0)); }\n",
        ),
        (
            "store-void",
            "proc main() { store_ptr(void, cast(ptr, 0), 1); }\n",
        ),
        (
            "store-not-type",
            "proc main() { store_ptr(1, cast(ptr, 0), 1); }\n",
        ),
        (
            "store-bad-ptr",
            "proc main() { store_ptr(u8, 0, cast(u8, 1)); }\n",
        ),
        (
            "store-bad-value",
            "proc main() { store_ptr(u8, cast(ptr, 0), 1); }\n",
        ),
        ("load-arity", "proc main() { load_ptr(u8); }\n"),
        (
            "load-void",
            "proc main() { var a: i64 = load_ptr(void, cast(ptr, 0)); }\n",
        ),
        (
            "load-bad-ptr",
            "proc main() { var a: u8 = load_ptr(u8, 0); }\n",
        ),
        ("halt-arity", "proc main() { halt(1); }\n"),
        ("if-not-bool", "proc main() { if 1 { } }\n"),
        ("if-no-block", "proc main() { if true write(\"x\"); }\n"),
        ("if-no-condition", "proc main() { if { } }\n"),
        (
            "else-no-block",
            "proc main() { if true { } else write(\"x\"); }\n",
        ),
        ("else-alone", "proc main() { else { } }\n"),
        ("while-not-bool", "proc main() { while 1 { } }\n"),
        ("while-no-block", "proc main() { while true; }\n"),
        ("for-no-colon", "proc main() { for i i64 in 0..1 {} }\n"),
        ("for-no-in", "proc main() { for i: i64 0..1 {} }\n"),
        (
            "for-wrong-keyword",
            "proc main() { for i: i64 of 0..1 {} }\n",
        ),
        ("for-no-range", "proc main() { for i: i64 in 0 {} }\n"),
        ("for-bad-type", "proc main() { for i: str in 0..1 {} }\n"),
        ("for-void", "proc main() { for i: void in 0..1 {} }\n"),
        ("for-low-type", "proc main() { for i: i64 in true..1 {} }\n"),
        (
            "for-high-type",
            "proc main() { for i: i64 in 0..true {} }\n",
        ),
        (
            "for-u8",
            "proc main() { for i: u8 in cast(u8, 0)..cast(u8, 3) {} }\n",
        ),
        (
            "for-ptr",
            "proc main() { for i: ptr in cast(ptr, 0)..cast(ptr, 3) {} }\n",
        ),
        (
            "for-bool",
            "proc main() { for i: bool in false..true {} }\n",
        ),
        (
            "for-shadow",
            "proc main() { var i: i64; for i: i64 in 0..2 {} }\n",
        ),
        (
            "for-dup-in-body",
            "proc main() { for i: i64 in 0..2 { var i: i64; } }\n",
        ),
        (
            "for-range-no-space",
            "proc main() { for i: i64 in 0 .. 2 {} }\n",
        ),
        ("for-three-dots", "proc main() { for i: i64 in 0...2 {} }\n"),
        (
            "binary-mismatch",
            "proc main() { var a: i64 = 1 + true; }\n",
        ),
        (
            "binary-no-op-bool",
            "proc main() { var a: bool = true + true; }\n",
        ),
        (
            "binary-no-op-and-int",
            "proc main() { var a: bool = 1 && 2; }\n",
        ),
        (
            "binary-no-op-void",
            "proc main() { var a: i64 = write(\"a\") + write(\"b\"); }\n",
        ),
        (
            "binary-no-op-bool-eq",
            "proc main() { var a: bool = true == false; }\n",
        ),
        (
            "binary-ptr-mult",
            "proc main() { var a: ptr = cast(ptr, 1) * cast(ptr, 2); }\n",
        ),
        (
            "binary-u8-ok",
            "proc main() { var a: u8 = cast(u8, 1) * cast(u8, 2); }\n",
        ),
        ("binary-trailing", "proc main() { var a: i64 = 1 +; }\n"),
        ("binary-leading", "proc main() { var a: i64 = * 1; }\n"),
        ("unary-minus", "proc main() { var a: i64 = -1; }\n"),
        ("expr-eof", "proc main() { var a: i64 ="),
        ("expr-empty-parens", "proc main() { var a: i64 = (); }\n"),
        (
            "expr-unclosed-paren",
            "proc main() { var a: i64 = (1 + 2; }\n",
        ),
        ("expr-eq-in-expr", "proc main() { var a: bool = 1 = 2; }\n"),
        ("expr-stmt-no-semicolon", "proc main() { 1 + 2 }\n"),
        ("expr-stmt-int", "proc main() { 1; 2; }\n"),
        ("expr-stmt-bool-drop", "proc main() { true; }\n"),
        ("stmt-eof", "proc main() { "),
        ("stmt-stray-semicolon", "proc main() { ; }\n"),
        ("stmt-stray-brace", "proc main() { } }\n"),
        ("stmt-nested-proc", "proc main() { proc f() {} }\n"),
        ("keyword-as-var", "proc main() { var if: i64; }\n"),
        ("keyword-call-if", "proc main() { if(1); }\n"),
        ("true-as-call", "proc main() { true(); }\n"),
        ("true-assign", "proc main() { true = 1; }\n"),
        ("var-named-true", "proc main() { var true: i64; }\n"),
        (
            "heap-base-wrong-type",
            "var heap_base: i64;\nproc main() {}\n",
        ),
        ("heap-base-u8", "var heap_base: u8;\nproc main() {}\n"),
        (
            "heap-base-local-ignored",
            "proc main() { var heap_base: i64; }\n",
        ),
        (
            "heap-base-shadow",
            "var heap_base: ptr;\nproc main() { var heap_base: ptr; }\n",
        ),
        ("werror-irrelevant", "proc main() { var a: i64 = 1; }\n"),
        ("capacity-instructions", ""),
        (
            "deep-parens-ok",
            "proc main() { var a: i64 = ((((((((((1)))))))))); }\n",
        ),
        (
            "redefine-shadow-global-as-param",
            "var a: i64;\nproc f(a: i64) {}\nproc main() {}\n",
        ),
        ("bom", "\u{feff}proc main() {}\n"),
        ("nul-byte", "proc main() {}\0\n"),
        ("form-feed-only-line", "\x0c\nproc main() {}\n"),
        ("cr-only-line-endings", "proc main() {\r write(\"x\");\r}\r"),
    ]
}

const WERROR: &str = "`build` accepts -werror, which its usage text lists; the reference takes it for the input path";

const LIMIT: &str = "nesting limit of 128 blocks and of 128 parentheses; the reference has none";

fn big_cases() -> Vec<Case> {
    let mut v = Vec::new();
    let many_pushes = format!("proc main() {{ {} }}\n", "write(\"x\"); ".repeat(400));
    v.push(
        case(
            "capacity-program",
            &["build", "-o", "out.bm", "t.bang"],
            many_pushes,
        )
        .expect(Expect::ReferenceCrash),
    );
    let many_globals = (0..50)
        .map(|i| format!("var g{i}: i64;\n"))
        .collect::<String>()
        + "proc main() {}\n";
    v.push(case(
        "many-globals",
        &["build", "-o", "out.bm", "t.bang"],
        many_globals,
    ));
    v.push(
        case(
            "capacity-memory-globals",
            &["build", "-o", "out.bm", "-s", "639950", "t.bang"],
            (0..10)
                .map(|i| format!("var g{i}: i64;\n"))
                .collect::<String>()
                + "proc main() {}\n",
        )
        .expect(Expect::ReferenceCrash),
    );
    let deep = |open: &str, close: &str, n: usize| {
        format!(
            "proc main() {{ var a: i64 = {}1{}; }}\n",
            open.repeat(n),
            close.repeat(n)
        )
    };
    v.push(case(
        "parens-127",
        &["build", "-o", "out.bm", "t.bang"],
        deep("(", ")", 127),
    ));
    v.push(case(
        "parens-128",
        &["build", "-o", "out.bm", "t.bang"],
        deep("(", ")", 128),
    ));
    v.push(
        case(
            "parens-129",
            &["build", "-o", "out.bm", "t.bang"],
            deep("(", ")", 129),
        )
        .expect(Expect::Known(LIMIT)),
    );
    v.push(
        case(
            "parens-200000",
            &["build", "-o", "out.bm", "t.bang"],
            deep("(", ")", 200_000),
        )
        .expect(Expect::ReferenceCrash),
    );
    v.push(
        case(
            "parens-unclosed-200000",
            &["build", "-o", "out.bm", "t.bang"],
            "proc main() { var a: i64 = ".to_owned() + &"(".repeat(200_000),
        )
        .expect(Expect::ReferenceCrash),
    );
    let blocks = |n: usize| {
        format!(
            "proc main() {{ {}{}}}\n",
            "if true { ".repeat(n),
            "} ".repeat(n)
        )
    };
    v.push(case(
        "blocks-127",
        &["build", "-o", "out.bm", "t.bang"],
        blocks(127),
    ));
    v.push(
        case(
            "blocks-128",
            &["build", "-o", "out.bm", "t.bang"],
            blocks(128),
        )
        .expect(Expect::Known(LIMIT)),
    );
    v.push(
        case(
            "blocks-200000",
            &["build", "-o", "out.bm", "t.bang"],
            blocks(200_000),
        )
        .expect(Expect::ReferenceCrash),
    );
    let chain = |n: usize| format!("proc main() {{ var a: i64 = 0{}; }}\n", " + 1".repeat(n));
    v.push(case(
        "chain-100",
        &["build", "-o", "out.bm", "t.bang"],
        chain(100),
    ));
    v.push(
        case(
            "chain-300000",
            &["build", "-o", "out.bm", "t.bang"],
            chain(300_000),
        )
        .expect(Expect::ReferenceCrash),
    );
    let args = |n: usize| {
        format!(
            "proc f(a: i64) {{}} proc main() {{ {}1{}; }}\n",
            "f(".repeat(n),
            ")".repeat(n)
        )
    };
    v.push(
        case(
            "call-nest-100000",
            &["build", "-o", "out.bm", "t.bang"],
            args(100_000),
        )
        .expect(Expect::ReferenceCrash),
    );
    v.push(case(
        "stack-size-0",
        &["build", "-o", "out.bm", "-s", "0", "t.bang"],
        "proc main() { var a: i64 = 1; }\n",
    ));
    v.push(case(
        "stack-size-small-run",
        &["run", "-s", "8", "t.bang"],
        "proc f(a: i64) { var b: i64 = a; } proc main() { f(1); write(\"ok\"); }\n",
    ));
    v.push(case(
        "stack-size-too-small-run",
        &["run", "-s", "8", "t.bang"],
        "proc main() { var a: i64 = 1; var b: i64 = 2; write(\"?\"); }\n",
    ));
    v
}

/// The command lines (as `bang` arguments) every program is run with.
fn arg_cases() -> Vec<Case> {
    let ok = "proc main() { write(\"ok\"); }\n";
    let c = |label: &str, args: &[&str]| case(label, args, ok);
    vec![
        c("no-args", &[]),
        c("help", &["help"]),
        c("help-extra", &["help", "x"]),
        c("unknown-subcommand", &["frobnicate"]),
        c("build-no-args", &["build"]),
        c("build-help", &["build", "-h"]),
        c("build-help-after-input", &["build", "t.bang", "-h"]),
        c("build-list", &["build", "-t", "list"]),
        c(
            "build-list-after-bad",
            &["build", "-t", "nope", "-t", "list"],
        ),
        c("build-bad-target", &["build", "-t", "nope", "t.bang"]),
        c("build-target-missing", &["build", "-t"]),
        c("build-output-missing", &["build", "-o"]),
        c("build-stack-missing", &["build", "-s"]),
        c("build-stack-bad", &["build", "-s", "abc", "t.bang"]),
        c("build-stack-empty", &["build", "-s", "", "t.bang"]),
        c("build-stack-trailing", &["build", "-s", "12x", "t.bang"]),
        c("build-stack-negative", &["build", "-s", "-1", "t.bang"]).expect(Expect::ReferenceCrash),
        c(
            "build-stack-plus",
            &["build", "-s", "+16", "-o", "out.bm", "t.bang"],
        ),
        c(
            "build-stack-space",
            &["build", "-s", " 16", "-o", "out.bm", "t.bang"],
        ),
        c(
            "build-stack-huge",
            &["build", "-s", "99999999999999999999", "t.bang"],
        )
        .expect(Expect::ReferenceCrash),
        c(
            "build-stack-memory",
            &["build", "-s", "640000", "-o", "out.bm", "t.bang"],
        )
        .expect(Expect::ReferenceCrash),
        c(
            "build-stack-just-fits",
            &["build", "-s", "639000", "-o", "out.bm", "t.bang"],
        ),
        c("build-two-inputs", &["build", "t.bang", "u.bang"]),
        c("build-no-input", &["build", "-o", "out.bm"]),
        c("build-missing-input", &["build", "nothing.bang"]),
        c("build-directory-input", &["build", "."]).expect(Expect::ReferenceCrash),
        c("build-default-output", &["build", "t.bang"]),
        c(
            "build-default-output-nasm",
            &["build", "-t", "nasm-linux-x86-64", "t.bang"],
        ),
        c(
            "build-default-output-gas",
            &["build", "-t", "gas-freebsd-arm64", "t.bang"],
        )
        .expect(Expect::Text(Text::Gas)),
        c(
            "build-output-dir-missing",
            &["build", "-o", "nodir/out.bm", "t.bang"],
        ),
        c("build-werror", &["build", "-werror", "t.bang"]).expect(Expect::Known(WERROR)),
        c("build-werror-alone", &["build", "-werror"]).expect(Expect::Known(WERROR)),
        c("build-unknown-flag-is-input", &["build", "-x"]),
        c("run-no-args", &["run"]),
        c("run-help", &["run", "-h"]),
        c("run-stack-missing", &["run", "-s"]),
        c("run-stack-bad", &["run", "-s", "x", "t.bang"]),
        c("run-two-inputs", &["run", "t.bang", "t.bang"]),
        c("run-missing-input", &["run", "nothing.bang"]),
        c("run-trace", &["run", "-t", "t.bang"]),
        c("run-werror", &["run", "-werror", "t.bang"]),
        c(
            "run-all-flags",
            &["run", "-t", "-werror", "-s", "64", "t.bang"],
        ),
        c("run-target-flag-is-input", &["run", "-o", "x", "t.bang"]),
    ]
}

/// The examples, cut after every `step`-th byte: the lexer and parser meet
/// the end of the text in every possible state.
fn truncations(name: &str, source: &[u8], step: usize) -> Vec<Case> {
    (0..source.len())
        .step_by(step)
        .map(|n| {
            case(
                format!("cut-{name}-{n}"),
                &["build", "-o", "out.bm", "t.bang"],
                &source[..n],
            )
            .expect(Expect::Same)
        })
        .collect()
}

const VOCAB: &[&str] = &[
    "proc",
    "var",
    "if",
    "else",
    "while",
    "for",
    "in",
    "true",
    "false",
    "main",
    "x",
    "y",
    "i64",
    "u8",
    "bool",
    "ptr",
    "void",
    "write",
    "cast",
    "ptr",
    "heap_base",
    "store_ptr",
    "load_ptr",
    "(",
    ")",
    "{",
    "}",
    ";",
    ":",
    ",",
    "=",
    "==",
    "!=",
    ">=",
    "<",
    "+",
    "-",
    "*",
    "&&",
    "||",
    "..",
    "0",
    "1",
    "255",
    "\"s\"",
    "\"\\n\"",
    "\"\\x\"",
    "#c\n",
    "@",
    ">",
    "\"",
];

/// Splits into tokens and separators the way the lexer would, loosely.
fn pieces(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            out.push(std::mem::take(cur));
        }
    };
    for ch in src.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else {
            flush(&mut cur, &mut out);
            out.push(ch.to_string());
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn mutants(seed_sources: &[(String, String)], per_source: usize, base_seed: u64) -> Vec<Case> {
    let mut v = Vec::new();
    for (si, (name, src)) in seed_sources.iter().enumerate() {
        let toks = pieces(src);
        for k in 0..per_source {
            let seed = base_seed + (si * per_source + k) as u64;
            let mut rng = Rng(seed);
            let mut t = toks.clone();
            for _ in 0..1 + rng.below(3) {
                if t.is_empty() {
                    break;
                }
                let at = rng.below(t.len());
                match rng.below(5) {
                    0 => {
                        t.remove(at);
                    }
                    1 => t.insert(at, (*rng.pick(VOCAB)).to_owned()),
                    2 => t[at] = (*rng.pick(VOCAB)).to_owned(),
                    3 => {
                        let other = rng.below(t.len());
                        t.swap(at, other);
                    }
                    _ => {
                        let dup = t[at].clone();
                        t.insert(at, dup);
                    }
                }
            }
            v.push(case(
                format!("mut-{name}-{seed}"),
                &["build", "-o", "out.bm", "t.bang"],
                t.concat(),
            ));
        }
    }
    v
}

/// Valid programs with bounded loops, procedures, shadowing and stores to
/// memory; the program writes what it computed.
fn generate(seed: u64) -> String {
    struct G {
        rng: Rng,
        out: String,
        procs: Vec<usize>,
        next_var: usize,
    }
    impl G {
        fn expr(&mut self, vars: &[String], depth: usize) -> String {
            if depth == 0 || self.rng.below(3) == 0 {
                return if vars.is_empty() || self.rng.below(3) == 0 {
                    format!("{}", self.rng.below(20))
                } else {
                    self.rng.pick(vars).clone()
                };
            }
            let op = *self.rng.pick(&["+", "-", "*"]);
            let (a, b) = (self.expr(vars, depth - 1), self.expr(vars, depth - 1));
            format!("({a} {op} {b})")
        }
        fn cond(&mut self, vars: &[String]) -> String {
            let (a, b) = (self.expr(vars, 1), self.expr(vars, 1));
            let op = *self.rng.pick(&["<", ">=", "!=", "=="]);
            let c = format!("{a} {op} {b}");
            match self.rng.below(4) {
                0 => format!("{c} && {} < 9", self.expr(vars, 1)),
                1 => format!("{c} || false"),
                _ => c,
            }
        }
        fn block(&mut self, vars: &mut Vec<String>, depth: usize, indent: usize) {
            let pad = " ".repeat(indent);
            let mark = vars.len();
            for _ in 0..1 + self.rng.below(4) {
                match self.rng.below(if depth == 0 { 4 } else { 8 }) {
                    0 | 1 => {
                        let name = format!("v{}", self.next_var);
                        self.next_var += 1;
                        let e = self.expr(vars, 2);
                        self.out += &format!("{pad}var {name}: i64 = {e};\n");
                        vars.push(name);
                    }
                    2 if !vars.is_empty() => {
                        let name = self.rng.pick(vars).clone();
                        let e = self.expr(vars, 2);
                        self.out += &format!("{pad}{name} = {e};\n");
                    }
                    3 => {
                        let e = self.expr(vars, 2);
                        self.out += &format!(
                            "{pad}store_ptr(u8, heap_base + cast(ptr, n), cast(u8, {e}));\n{pad}n = n + 1;\n"
                        );
                    }
                    4 => {
                        let c = self.cond(vars);
                        self.out += &format!("{pad}if {c} {{\n");
                        self.block(vars, depth - 1, indent + 2);
                        self.out += &format!("{pad}}} else {{\n");
                        self.block(vars, depth - 1, indent + 2);
                        self.out += &format!("{pad}}}\n");
                    }
                    5 => {
                        let it = format!("i{}", self.next_var);
                        self.next_var += 1;
                        let hi = 1 + self.rng.below(4);
                        self.out += &format!("{pad}for {it}: i64 in 0..{hi} {{\n");
                        vars.push(it);
                        self.block(vars, depth - 1, indent + 2);
                        vars.pop();
                        self.out += &format!("{pad}}}\n");
                    }
                    6 => {
                        let it = format!("w{}", self.next_var);
                        self.next_var += 1;
                        let hi = 1 + self.rng.below(4);
                        self.out +=
                            &format!("{pad}var {it}: i64 = 0;\n{pad}while {it} < {hi} {{\n");
                        vars.push(it.clone());
                        self.block(vars, depth - 1, indent + 2);
                        self.out += &format!("{pad}  {it} = {it} + 1;\n{pad}}}\n");
                        vars.pop();
                    }
                    _ => {
                        if let Some(&p) = self.procs.last() {
                            let args: Vec<String> =
                                (0..p % 3).map(|_| self.expr(vars, 1)).collect();
                            self.out += &format!("{pad}p{p}({});\n", args.join(", "));
                        }
                    }
                }
            }
            vars.truncate(mark);
        }
    }
    let mut g = G {
        rng: Rng(seed),
        out: String::from("var heap_base: ptr;\nvar n: i64;\n\n"),
        procs: Vec::new(),
        next_var: 0,
    };
    for p in 0..1 + g.rng.below(3) {
        let arity = p % 3;
        let mut vars: Vec<String> = (0..arity).map(|i| format!("a{i}")).collect();
        let params: Vec<String> = vars.iter().map(|a| format!("{a}: i64")).collect();
        g.out += &format!("proc p{p}({}) {{\n", params.join(", "));
        g.block(&mut vars, 1, 2);
        g.out += "}\n\n";
        g.procs.push(p);
    }
    g.out += "proc main() {\n";
    let mut vars = Vec::new();
    g.block(&mut vars, 2, 2);
    g.out += "  write_ptr(heap_base, n);\n}\n";
    g.out
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let rust = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("bang");
    if !rust.exists() {
        return Err(format!(
            "{} not found; run `cargo build --workspace` with the same profile first",
            rust.display()
        )
        .into());
    }
    let tmp = oracle.join("tmp-bang");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;

    let examples: Vec<(String, Vec<u8>)> = ["hello", "ptr", "while", "rule110", "gol"]
        .iter()
        .map(|n| {
            let p = up.join(format!("bang/examples/{n}.bang"));
            fs::read(&p)
                .map(|b| ((*n).to_owned(), b))
                .map_err(|e| format!("{}: {e}", p.display()))
        })
        .collect::<Result<_, _>>()?;

    let mut cases: Vec<Case> = Vec::new();
    let mut programs: Vec<(String, Vec<u8>)> = examples.clone();
    programs.extend(
        valid_corpus()
            .into_iter()
            .map(|(n, s)| (format!("v-{n}"), s.as_bytes().to_vec())),
    );
    for seed in 0..60 {
        programs.push((format!("gen-{seed}"), generate(0x5eed + seed).into_bytes()));
    }
    for (name, src) in &programs {
        for t in TARGETS {
            cases.push(
                case(
                    format!("build-{name}-{t}"),
                    &["build", "-t", t, "-o", "out.bin", "t.bang"],
                    src,
                )
                .expect(target_expect(t)),
            );
        }
        cases.push(case(format!("run-{name}"), &["run", "t.bang"], src));
        cases.push(case(
            format!("run-werror-{name}"),
            &["run", "-werror", "t.bang"],
            src,
        ));
    }
    for (name, src) in &examples {
        cases.push(case(format!("trace-{name}"), &["run", "-t", "t.bang"], src));
    }
    cases.push(case(
        "trace-small",
        &["run", "-t", "t.bang"],
        valid_corpus()[6].1,
    ));
    for (name, src) in error_corpus() {
        cases.push(case(
            format!("e-{name}"),
            &["build", "-o", "out.bm", "t.bang"],
            src,
        ));
    }
    cases.push(case(
        "e-werror-run",
        &["run", "-werror", "t.bang"],
        valid_corpus()[23].1,
    ));
    cases.push(case(
        "e-werror-run-shadow-param",
        &["run", "-werror", "t.bang"],
        valid_corpus()[24].1,
    ));
    cases.extend(big_cases());
    cases.extend(arg_cases());
    let n_hand = cases.len();
    for (name, src) in &examples {
        let step = if name == "gol" { 7 } else { 3 };
        cases.extend(truncations(name, src, step));
    }
    let n_cut = cases.len() - n_hand;
    let seeds: Vec<(String, String)> = programs
        .iter()
        .filter(|(n, _)| !n.starts_with("gen-"))
        .chain(
            programs
                .iter()
                .filter(|(n, _)| n.starts_with("gen-"))
                .take(12),
        )
        .map(|(n, s)| (n.clone(), String::from_utf8_lossy(s).into_owned()))
        .collect();
    let before = cases.len();
    cases.extend(mutants(&seeds, 40, 0xb4a6));
    let n_mut = cases.len() - before;

    let results = parallel(&cases, |c| judge(c, &tmp, oracle, &rust));
    let (mut same, mut known, mut crashes) = (0, 0, 0);
    let mut failures = Vec::new();
    for r in results {
        match r? {
            Ok("same") => same += 1,
            Ok("known") => known += 1,
            Ok(_) => crashes += 1,
            Err(f) => failures.push(f),
        }
    }
    for c in &cases {
        if let Expect::Known(why) = c.expect {
            println!("KNOWN {}: {why}", c.label);
        }
    }
    for f in failures.iter().take(25) {
        println!("FAIL {f}");
    }
    println!(
        "{} bang invocations ({n_hand} hand-written and generated, {n_cut} truncations, {n_mut} mutations): {same} identical (stdout, stderr, status, output file), {known} classified differences, {crashes} reference crashes answered by a diagnostic; {} failures",
        cases.len(),
        failures.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}
