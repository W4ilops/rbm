//! `expr2dot` and the expression parser against the reference: stdout,
//! stderr and exit status of the two executables on one argument, and the
//! indented tree dump (`dump_expr`, not reachable from any reference
//! executable) through the scratch driver.
//!
//! Two classes of difference are intentional and counted separately: a
//! malformed number (the reference prints its error, carries on with a bogus
//! binding and may print more; the port stops at the first error) and
//! nesting deeper than `basm::MAX_NESTING` (the reference has no bound).

use std::path::Path;
use std::process::Command;

use basm::{Loc, Sources, Span};

use crate::check_upstream;
use crate::lex::{build_driver, parallel};
use crate::proc::{self, Bounded, Error};
use crate::vm::Rng;

const HAND: &[&str] = &[
    "a",
    "1",
    "a+b",
    "a+b*c",
    "a*b+c",
    "(a+b)*c",
    "a-b-c",
    "a/b/c",
    "a%b*c",
    "a==b",
    "a<b",
    "a>b",
    "a<b==c",
    "a+b>c-d",
    "a*(b+c)*d",
    "((a))",
    "-1",
    "-1.5",
    "- 1",
    "-a",
    "--1",
    "1--1",
    "1 - -1",
    "-0",
    "-0.0",
    "-0x10",
    "0",
    "007",
    "0x0",
    "0xff",
    "0xFF",
    "0xffffffffffffffff",
    "0x10000000000000000",
    "18446744073709551615",
    "18446744073709551616",
    "99999999999999999999999999",
    "-18446744073709551615",
    "1.5",
    "1.",
    "1.e5",
    "1e5",
    "1E5",
    "1e",
    "1e5e",
    "1.2.3",
    "1..2",
    "3.14159",
    "123456789.123456789",
    "0.1",
    "1e308",
    "1e309",
    "1e999",
    "-1e999",
    "0e0",
    "0X1",
    "0X1F",
    "0X1.8",
    "0X1p3",
    "0X1.8p1",
    "0X.8",
    "0X1p",
    "0X",
    "0Xg",
    "0x",
    "0xg",
    "0x1.5",
    "0b101",
    "1f",
    "1_000",
    "1e-5",
    "1e+5",
    "2e3*2",
    "0X1.fffffffffffffp1023",
    "0X1.00000000000008",
    "0X1.000000000000081",
    "0X1.000000000000080000001",
    "0X1.0000000000000800000000000000000001",
    "0X1000000000000080000001",
    "0X10000000000000800000000000p3",
    "0X1.00000000000018",
    "0X1.000000000000180000001",
    "0X1p1024",
    "0X1p-1022",
    "0X1.8p-1073",
    "0X123456789abcdef01",
    "0X0.0000000000001p1",
    "'a'",
    "'ab'",
    "'abcdefgh'",
    "'abcdefghi'",
    "''",
    "'a;b'",
    "'\"'",
    "'\\n'",
    "\"s\"",
    "\"\"",
    "\"a b\"",
    "\"a;b\"",
    "\"\\n\"",
    "\"\\0\"",
    "\"\\x41\"",
    "\"\\x4\"",
    "\"\\x\"",
    "\"\\xzz\"",
    "\"\\x4g\"",
    "\"\\xFf\"",
    "\"\\t\"",
    "\"\\\\\"",
    "\"\\",
    "\"a\\\"",
    "\"\\q\"",
    "\"a\\0b\"",
    "\"\\x00\"",
    "\"é\"",
    "é",
    "f()",
    "f(1)",
    "f(1,2)",
    "f(1, g(2), 3+4)",
    "f ()",
    "f(",
    "f(1",
    "f(1,",
    "f(1 2)",
    "f(,)",
    "f(1,)",
    "f()()",
    "f(1)(2)",
    "len(\"abc\")",
    "byte_array(1,2,3)",
    "file(\"x\")",
    "(",
    ")",
    "()",
    "(1",
    "1)",
    "1 2",
    "1 +",
    "+ 1",
    "* 1",
    "1 * * 2",
    "a b",
    "a,b",
    "{",
    "}",
    "=",
    "a = b",
    "a === b",
    "a=",
    "to",
    "from",
    "if",
    "proc",
    "a to b",
    "x ; y",
    ";",
    "@",
    "_x",
    ".5",
    "\"abc",
    "'abc",
    "\"",
    "'",
    "a\"",
    "",
    " ",
    "\t",
    "\x0b1\x0c",
    "  a  +  b  ",
    "a\tb",
];

const ALPHABET: &[u8] = b"()+-*/%<>=,\"'\\ 0123456789abcxXfpPeE._;{}\xc3\xa9\x7f";

fn mutate(r: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut v = base.to_vec();
    for _ in 0..1 + r.below(3) {
        let at = r.below(v.len() + 1);
        match r.below(5) {
            0 if at < v.len() => {
                v.remove(at);
            }
            1 => v.insert(at, r.pick(ALPHABET)),
            2 if at < v.len() => v[at] = r.pick(ALPHABET),
            3 => v.truncate(at),
            _ if !v.is_empty() => {
                let from = r.below(v.len());
                let to = (from + 1 + r.below(4)).min(v.len());
                let piece = v[from..to].to_vec();
                v.splice(at.min(v.len())..at.min(v.len()), piece);
            }
            _ => {}
        }
    }
    v
}

/// A random well-formed expression.
fn generate(r: &mut Rng, depth: u32, out: &mut Vec<u8>) {
    const LEAVES: &[&str] = &[
        "x",
        "foo_1",
        "0",
        "42",
        "0x2A",
        "1.5",
        "2e3",
        "0X1.8p1",
        "'a'",
        "'ab'",
        "\"s\"",
        "\"a\\nb\\x41\\0\"",
        "-7",
        "-2.5",
        "-0x1",
    ];
    const OPS: &[&str] = &["+", "-", "*", "/", "%", "<", ">", "=="];
    if depth == 0 || r.below(4) == 0 {
        out.extend_from_slice(r.pick(LEAVES).as_bytes());
        return;
    }
    match r.below(4) {
        0 => {
            out.push(b'(');
            generate(r, depth - 1, out);
            out.push(b')');
        }
        1 => {
            out.extend_from_slice(r.pick(&["f", "len", "g2"]).as_bytes());
            out.push(b'(');
            for i in 0..r.below(4) {
                if i > 0 {
                    out.extend_from_slice(b", ");
                }
                generate(r, depth - 1, out);
            }
            out.push(b')');
        }
        _ => {
            generate(r, depth - 1, out);
            out.extend_from_slice(b" ");
            out.extend_from_slice(r.pick(OPS).as_bytes());
            out.extend_from_slice(b" ");
            generate(r, depth - 1, out);
        }
    }
}

fn corpus() -> (Vec<Vec<u8>>, usize, usize) {
    let mut v: Vec<Vec<u8>> = HAND.iter().map(|s| s.as_bytes().to_vec()).collect();
    let hand = v.len();
    let mut r = Rng(0x5eed_0011);
    for base in HAND {
        for _ in 0..30 {
            v.push(mutate(&mut r, base.as_bytes()));
        }
    }
    let mutated = v.len() - hand;
    for _ in 0..3000 {
        let mut e = Vec::new();
        generate(&mut r, 5, &mut e);
        v.push(e.clone());
        v.push(mutate(&mut r, &e));
    }
    for depth in [1usize, 100, 127, 128, 129, 300, 5000] {
        v.push([b"(".repeat(depth), b"1".to_vec(), b")".repeat(depth)].concat());
        v.push([b"f(".repeat(depth), b"1".to_vec(), b")".repeat(depth)].concat());
    }
    v.push(b"1+".repeat(40_000).into_iter().chain(*b"1").collect());
    v.push(b"a*".repeat(30_000).into_iter().chain(*b"a").collect());
    v.retain(|e| !e.contains(&0));
    (v, hand, mutated)
}

pub(crate) enum Verdict {
    Same {
        ok: bool,
    },
    NumberStop,
    TooDeep,
    /// Deliberate difference in literal handling (see `literals`).
    Escape,
    /// Deliberate difference in literal handling (see `literals`).
    Semicolon,
    Differ(String),
}

pub(crate) fn classify(input: &[u8], oracle: &proc::Captured, rust: &proc::Captured) -> Verdict {
    let (os, rs) = (oracle.status.code(), rust.status.code());
    if (&oracle.stdout, &oracle.stderr, os) == (&rust.stdout, &rust.stderr, rs) {
        return Verdict::Same { ok: os == Some(0) };
    }
    let err = String::from_utf8_lossy(&rust.stderr);
    if rs == Some(1)
        && rust.stdout.is_empty()
        && (err.ends_with("is not a number literal\n") || err.ends_with("is not a hex literal\n"))
        && oracle.stderr.starts_with(&rust.stderr)
    {
        return Verdict::NumberStop;
    }
    if rs == Some(1) && rust.stdout.is_empty() && err.ends_with("expression is nested too deeply\n")
    {
        return Verdict::TooDeep;
    }
    if crate::literals::has_escape_pair(input) {
        return Verdict::Escape;
    }
    let tail = |b: &[u8]| String::from_utf8_lossy(&b[b.len().saturating_sub(160)..]).into_owned();
    Verdict::Differ(format!(
        "oracle status {os:?} stdout …{:?} stderr {:?}; rust status {rs:?} stdout …{:?} stderr {:?}",
        tail(&oracle.stdout),
        tail(&oracle.stderr),
        tail(&rust.stdout),
        tail(&rust.stderr)
    ))
}

fn dump_matches(driver: &Path, text: &[u8]) -> Result<Option<String>, Error> {
    if crate::literals::has_escape_pair(text) {
        return Ok(None);
    }
    use std::os::unix::ffi::OsStrExt;
    let mut sources = Sources::new();
    let file = sources
        .add(Path::new(""), text.to_vec())
        .map_err(|e| e.to_string())?;
    let loc = Loc { file, line: 0 };
    let Ok(expr) = basm::parse_all(
        &sources,
        loc,
        Span {
            start: 0,
            end: text.len() as u32,
        },
    ) else {
        return Ok(None);
    };
    let want = Command::new(driver)
        .env("ASAN_OPTIONS", "detect_leaks=0")
        .arg("dump")
        .arg(std::ffi::OsStr::from_bytes(text))
        .run_bounded(None, proc::TOOL)?;
    let mut got = Vec::new();
    expr.dump(&mut got, text, 0).map_err(|e| e.to_string())?;
    Ok(
        (want.stdout != got || want.status.code() != Some(0)).then(|| {
            format!(
                "dump of {:?}: oracle {:?} rust {:?}",
                String::from_utf8_lossy(text),
                String::from_utf8_lossy(&want.stdout),
                String::from_utf8_lossy(&got)
            )
        }),
    )
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let rust_bin = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("expr2dot");
    if !rust_bin.exists() {
        return Err(format!(
            "{} not found; run `cargo build --workspace` with the same profile first",
            rust_bin.display()
        )
        .into());
    }
    let tmp = oracle.join("tmp-expr");
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let driver = build_driver(up, &tmp)?;
    let reference = oracle.join("plain/expr2dot");
    let (exprs, hand, mutated) = corpus();
    use std::os::unix::ffi::OsStrExt;
    let results = parallel(&exprs, |e| -> Result<(Verdict, Option<String>), Error> {
        let arg = std::ffi::OsStr::from_bytes(e);
        let want = Command::new(&reference)
            .arg(arg)
            .run_bounded(None, proc::TOOL)?;
        let got = Command::new(&rust_bin)
            .arg(arg)
            .run_bounded(None, proc::TOOL)?;
        let verdict = classify(e, &want, &got);
        let dump = dump_matches(&driver, e)?;
        Ok((verdict, dump))
    });

    let (mut ok, mut errors, mut number_stop, mut too_deep, mut escapes) = (0, 0, 0, 0, 0);
    let mut failures = Vec::new();
    for (e, r) in exprs.iter().zip(results) {
        let (verdict, dump) = r?;
        failures.extend(dump);
        match verdict {
            Verdict::Same { ok: true } => ok += 1,
            Verdict::Same { ok: false } => errors += 1,
            Verdict::NumberStop => number_stop += 1,
            Verdict::Escape => escapes += 1,
            Verdict::Semicolon => unreachable!("expression arguments are not lines"),
            Verdict::TooDeep => too_deep += 1,
            Verdict::Differ(d) => {
                let shown: String = String::from_utf8_lossy(e).chars().take(60).collect();
                failures.push(format!("{shown:?}: {d}"));
            }
        }
    }
    for f in failures.iter().take(20) {
        println!("FAIL {f}");
    }
    println!(
        "{} arguments ({hand} hand-written, {mutated} mutations of them, the rest generated or boundary): {ok} identical dot output, {errors} identical diagnostics (stdout, stderr, status), {number_stop} intentional number-stop differences, {too_deep} intentional depth-limit differences, {escapes} intentional escape differences; {} disagreements",
        exprs.len(),
        failures.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}
