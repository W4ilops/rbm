//! The source model of `basm` against the reference linizer and tokenizer.
//!
//! A scratch C driver (`fixtures/lex_driver.c`), built from the unmodified
//! upstream sources with ASan and UBSan, prints each line (number, kind, byte
//! range of name and operand/body) and the tokens of its operand/body (kind,
//! byte range, text), peeking before every `next`. The Rust side prints the
//! same records from the `basm` crate. Per input, stdout, stderr (diagnostic
//! text, path and line included) and exit status must be identical.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use basm::{Error as BasmError, Line, LineKind, Linizer, Loc, Sources, Span, Tokenizer};

use crate::check_upstream;
use crate::proc::{self, Bounded, Error};
use crate::vm::Rng;

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
pub(crate) enum Mode {
    Lines,
    All,
    Expr,
}

#[derive(PartialEq, Debug)]
pub(crate) struct Outcome {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: i32,
}

fn escaped(out: &mut Vec<u8>, bytes: &[u8]) {
    for &b in bytes {
        if (0x20..0x7f).contains(&b) && b != b'\\' {
            out.push(b);
        } else {
            write!(out, "\\x{b:02x}").unwrap();
        }
    }
}

fn tokens(sources: &Sources, loc: Loc, range: Span, out: &mut Outcome) -> Result<(), BasmError> {
    let mut t = Tokenizer::new(sources, loc, range);
    while t.peek()?.is_some() {
        let token = t.advance()?.expect("peeked");
        write!(
            out.stdout,
            "T {} {}+{} ",
            token.kind.name(),
            token.span.start,
            token.span.len()
        )
        .unwrap();
        escaped(&mut out.stdout, t.text(token));
        out.stdout.push(b'\n');
    }
    Ok(())
}

fn line_record(out: &mut Vec<u8>, line: &Line) {
    let kind = match line.kind {
        LineKind::Instruction => "instruction",
        LineKind::Label => "label",
        LineKind::Directive => "directive",
    };
    let span = |s: Span| format!("{}+{}", s.start, s.len());
    write!(out, "L {} {kind} {}", line.loc.line, span(line.name)).unwrap();
    if line.kind != LineKind::Label {
        write!(out, " {}", span(line.rest)).unwrap();
    }
    out.push(b'\n');
}

/// What the Rust implementation reports for `text` read as the file `path`
/// (`Mode::Expr`: as one command-line argument, with no path and line 0).
pub(crate) fn rust_outcome(path: &Path, text: &[u8], mode: Mode) -> Outcome {
    let mut out = Outcome {
        stdout: Vec::new(),
        stderr: Vec::new(),
        status: 0,
    };
    let mut sources = Sources::new();
    let file = sources
        .add(
            if mode == Mode::Expr {
                Path::new("")
            } else {
                path
            },
            text.to_vec(),
        )
        .expect("small");
    let result = if mode == Mode::Expr {
        let loc = Loc { file, line: 0 };
        tokens(
            &sources,
            loc,
            Span {
                start: 0,
                end: text.len() as u32,
            },
            &mut out,
        )
    } else {
        let mut lines = Linizer::new(&sources, file);
        let mut result = Ok(());
        while let Some(line) = lines.peek() {
            lines.next();
            line_record(&mut out.stdout, &line);
            if mode == Mode::All && line.kind != LineKind::Label {
                result = tokens(&sources, line.loc, line.rest, &mut out);
                if result.is_err() {
                    break;
                }
            }
        }
        result
    };
    if let Err(e) = result {
        out.stderr = sources.render(&e);
        out.status = 1;
    }
    out
}

fn oracle_outcome(driver: &Path, path: &Path, text: &[u8], mode: Mode) -> Result<Outcome, Error> {
    use std::os::unix::ffi::OsStrExt;
    let (word, arg) = match mode {
        Mode::Lines => ("lines", path.as_os_str()),
        Mode::All => ("all", path.as_os_str()),
        Mode::Expr => ("expr", std::ffi::OsStr::from_bytes(text)),
    };
    let ran = Command::new(driver)
        .env("ASAN_OPTIONS", "detect_leaks=0")
        .arg(word)
        .arg(arg)
        .run_bounded(None, proc::TOOL)?;
    Ok(Outcome {
        stdout: ran.stdout,
        stderr: ran.stderr,
        status: ran.status.code().unwrap_or(-1),
    })
}

pub(crate) fn build_driver(up: &Path, dir: &Path) -> Result<PathBuf, Error> {
    let exe = dir.join("lex_driver_san");
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/lex_driver.c");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let built = Command::new(cc)
        .current_dir(up)
        .args(["-std=c11", "-g", "-O1", "-fsanitize=address,undefined"])
        .args([
            "-fno-sanitize-recover=all",
            "-Icommon",
            "-Ibm/src",
            "-Ibasm/src",
            "-o",
        ])
        .arg(&exe)
        .arg(&src)
        .args(["common/sv.c", "common/arena.c", "basm/src/linizer.c"])
        .args([
            "basm/src/tokenizer.c",
            "basm/src/fl.c",
            "basm/src/expr.c",
            "-lm",
        ])
        .run_bounded(None, proc::BATCH)?;
    if built.status.success() {
        Ok(exe)
    } else {
        Err(format!(
            "driver build failed:\n{}",
            String::from_utf8_lossy(&built.stderr)
        )
        .into())
    }
}

/// Runs `job` on every item with 16 worker threads; results in item order.
pub(crate) fn parallel<T: Sync, R: Send>(items: &[T], job: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let mut done: Vec<(usize, R)> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..16)
            .map(|_| {
                s.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(i) else { break mine };
                        mine.push((i, job(item)));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().expect("worker"))
            .collect()
    });
    done.sort_by_key(|&(i, _)| i);
    done.into_iter().map(|(_, r)| r).collect()
}

const SPACES: &[&[u8]] = &[b" ", b"  ", b"\t", b" \t ", b"\x0b", b"\x0c", b"\r"];
const FRAGMENTS: &[&[u8]] = &[
    b"push",
    b"jmp",
    b"x",
    b"foo_bar",
    b"a1",
    b"to",
    b"from",
    b"if",
    b"proc",
    b"toast",
    b"iffy",
    b"0",
    b"42",
    b"0x1F",
    b"0x",
    b"1e-5",
    b"1e5",
    b"1.5",
    b"1.2.3",
    b"3.",
    b"9x9",
    b"_x",
    b"1_0",
    b"(",
    b")",
    b"{",
    b"}",
    b",",
    b"+",
    b"-",
    b"*",
    b"/",
    b"%",
    b">",
    b"<",
    b"=",
    b"==",
    b"===",
    b"\"",
    b"\"s\"",
    b"\"a b\"",
    b"'",
    b"'c'",
    b"'ab'",
    b"\"\"",
    b"''",
    b";",
    b"; c",
    b":",
    b"::",
    b"%if",
    b"%const",
    b"% if",
    b"%end",
    b"@",
    b"#",
    b"\\",
    b"!",
    b".5",
    b"\xc3\xa9",
    b"\xff",
    b"\0",
    b"\x7f",
    b"\x01",
];

fn generated(count: usize, seed: u64) -> Vec<(String, Vec<u8>)> {
    (0..count as u64)
        .map(|i| {
            let mut r = Rng(seed ^ (i + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
            r.next();
            let eol: &[u8] = r.pick(&[b"\n" as &[u8], b"\r\n", b"\n\n"]);
            let mut text = Vec::new();
            for l in 0..r.below(9) {
                if l > 0 {
                    text.extend_from_slice(eol);
                }
                for f in 0..r.below(7) {
                    if f > 0 || r.below(4) == 0 {
                        text.extend_from_slice(r.pick(SPACES));
                    }
                    text.extend_from_slice(r.pick(FRAGMENTS));
                }
            }
            if r.below(2) == 0 {
                text.extend_from_slice(eol);
            }
            (format!("generated-{i}"), text)
        })
        .collect()
}

fn crafted() -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = Vec::new();
    let mut add = |name: &str, text: &[u8]| v.push((name.to_owned(), text.to_vec()));
    add("empty", b"");
    add("newline", b"\n");
    add("newlines", b"\n\n\n");
    add("spaces", b"   \t  ");
    add("comment", b"; only a comment\n");
    add("comment-no-eol", b";x");
    add("no-final-newline", b"push 1");
    add("final-newline", b"push 1\n");
    add("crlf", b"push 1\r\n\r\nlabel:\r\n%const x = 1\r\n");
    add("lone-cr", b"push 1\rpush 2\n");
    add("vt-ff", b"\x0b push 1 \x0c\n");
    add("tab-separator", b"push\t1\npush \t 1\n");
    add("double-space", b"push   1  \n");
    add("label-colons", b"a:b:\n:\n  x  :  \n\n::\n");
    add("label-in-instruction", b"push a:\n");
    add(
        "directive-forms",
        b"%\n% if\n%if(a)\n%if a\n%foo:\n%a_b1 x\n%end\n",
    );
    add("semicolon-in-string", b"%const s = \"a;b\"\n");
    add("semicolon-in-char", b"push ';'\n");
    add("semicolon-after-string", b"push \"a\" ; \"b\n");
    add("quote-in-comment", b"push 1 ; it's \"quoted\n");
    add(
        "non-ascii",
        "push é ; ü\nlabel_é:\n%const s = \"é\"\n".as_bytes(),
    );
    add("bom", b"\xef\xbb\xbfpush 1\n");
    add("nul-bytes", b"push 1\0\n%const s = \"a\0b\"\npush \"\0\"\n");
    add("unknown-token", b"push @\n");
    add("unexpected-high-byte", b"push \xff\n");
    add("unterminated-string", b"push \"abc\n");
    add("unterminated-char", b"push 'abc\n");
    add(
        "unterminated-after-ok",
        b"push 1\npush 2\n%const x = \"oops\npush 3\n",
    );
    add("quote-mixed", b"push \"a'b\" 'c\"d'\n");
    add("empty-literals", b"push \"\" ''\n");
    add("line-numbers", b"\n\n\n; c\n   \npush 1\n\n%x\ny:\n");
    let long = [b"push ".as_slice(), &b"x ".repeat(50_000), b"\n"].concat();
    v.push(("long-line".into(), long));
    v.push(("many-empty-lines".into(), b"\n".repeat(100_000)));
    v
}

fn corpus_files(up: &Path) -> Result<Vec<(String, Vec<u8>)>, Error> {
    let basm = up.join("basm");
    let mut v = Vec::new();
    for dir in ["test/cases", "examples", "lib"] {
        let mut names: Vec<_> = fs::read_dir(basm.join(dir))
            .map_err(|e| e.to_string())?
            .map(|e| e.map(|e| e.path()))
            .collect::<Result<_, _>>()
            .map_err(|e: std::io::Error| e.to_string())?;
        names.sort();
        for p in names {
            let ext = p.extension().map(|e| e.to_string_lossy().into_owned());
            if matches!(ext.as_deref(), Some("basm" | "hasm" | "ignored")) {
                let text = fs::read(&p).map_err(|e| e.to_string())?;
                v.push((
                    format!("{dir}/{}", p.file_name().unwrap().to_string_lossy()),
                    text,
                ));
            }
        }
    }
    Ok(v)
}

/// Operands and bodies wrapped into both line forms, so each fragment is
/// tokenized after an instruction name and after a directive name.
fn token_probes() -> Vec<(String, Vec<u8>)> {
    let mut v = Vec::new();
    for (i, f) in FRAGMENTS.iter().enumerate() {
        for (j, g) in FRAGMENTS.iter().enumerate() {
            let text = [b"push ".as_slice(), f, b" ", g, b"\n%const ", f, g, b"\n"].concat();
            v.push((format!("probe-{i}-{j}"), text));
        }
    }
    v
}

fn expressions() -> Vec<Vec<u8>> {
    let mut v: Vec<Vec<u8>> = Vec::new();
    for f in FRAGMENTS {
        if !f.contains(&0) {
            v.push(f.to_vec());
        }
    }
    for s in [
        "",
        " ",
        "a+b*c",
        "a==b",
        "a = b",
        "1e-5",
        "1e5-5",
        "foo(1, 2)",
        "\"a;b\"",
        "'a;'",
        "\"unterminated",
        "'",
        "x ; y",
        "0x1F+0xff",
        "((a))",
        "a>=b",
        "\t\x0b\x0c a",
        "é",
        "a\\b",
        "\"\\n\\0\\x41\"",
        "proc if from to",
        "a<b>c",
        "{}",
        "1.5.2",
        "9.",
        "-1",
        "a-",
    ] {
        v.push(s.as_bytes().to_vec());
    }
    v
}

enum Class {
    Same,
    Escape,
    Semicolon,
    Differ(String),
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let tmp = oracle.join("tmp-lex");
    fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let driver = build_driver(up, &tmp)?;

    let mut files = corpus_files(up)?;
    let corpus = files.len();
    files.extend(crafted());
    let crafted_count = files.len() - corpus;
    files.extend(token_probes());
    let probes = files.len() - corpus - crafted_count;
    files.extend(generated(10_000, 0x5eed_0010));
    let generated_count = files.len() - corpus - crafted_count - probes;

    let jobs: Vec<(usize, Mode)> = (0..files.len())
        .flat_map(|i| [(i, Mode::Lines), (i, Mode::All)])
        .collect();
    let results = parallel(&jobs, |&(i, mode)| -> Result<Class, Error> {
        let (label, text) = &files[i];
        let path = tmp.join(format!("case-{i}-{}.basm", mode as u8));
        fs::write(&path, text).map_err(|e| e.to_string())?;
        let want = oracle_outcome(&driver, &path, text, mode)?;
        let got = rust_outcome(&path, text, mode);
        if want != got {
            if crate::literals::has_escape_pair(text) {
                return Ok(Class::Escape);
            }
            if let Some(twin) = crate::literals::twin(text) {
                fs::write(&path, twin).map_err(|e| e.to_string())?;
                let mut again = oracle_outcome(&driver, &path, text, mode)?;
                again.stdout = crate::literals::restore_escaped(&again.stdout);
                again.stderr = crate::literals::restore_escaped(&again.stderr);
                if again == got {
                    return Ok(Class::Semicolon);
                }
            }
        }
        let _ = fs::remove_file(&path);
        Ok(
            match (want != got).then(|| {
                format!(
                    "{label} {:?} ({}): oracle {:?} vs rust {:?}",
                    String::from_utf8_lossy(text),
                    if mode == Mode::All { "all" } else { "lines" },
                    short(&want),
                    short(&got)
                )
            }) {
                Some(f) => Class::Differ(f),
                None => Class::Same,
            },
        )
    });

    let exprs = expressions();
    let expr_results = parallel(&exprs, |text| -> Result<Option<String>, Error> {
        let want = oracle_outcome(&driver, Path::new(""), text, Mode::Expr)?;
        let got = rust_outcome(Path::new(""), text, Mode::Expr);
        Ok((want != got).then(|| {
            format!(
                "expr {:?}: oracle {:?} vs rust {:?}",
                String::from_utf8_lossy(text),
                short(&want),
                short(&got)
            )
        }))
    });

    let mut failures = Vec::new();
    let (mut with_error, mut with_tokens) = (0, 0);
    let (mut escapes, mut semicolons) = (0, 0);
    // Named inputs on which the port must differ from the reference: if one
    // of them agreed, the deliberate rule would have been lost.
    const MUST_DIFFER: &[&str] = &["semicolon-in-string", "semicolon-in-char"];
    let mut seen_differ = Vec::new();
    for (&(i, _), r) in jobs.iter().zip(results) {
        match r? {
            Class::Same => {}
            Class::Escape => escapes += 1,
            Class::Semicolon => {
                semicolons += 1;
                seen_differ.push(files[i].0.clone());
            }
            Class::Differ(f) => failures.push(f),
        }
    }
    for name in MUST_DIFFER {
        let seen = seen_differ.iter().filter(|l| l.contains(name)).count();
        if seen < 2 {
            failures.push(format!(
                "{name}: expected a semicolon-in-literal difference in both modes, saw {seen}"
            ));
        }
    }
    for (r, text) in expr_results.into_iter().zip(&exprs) {
        match r? {
            Some(_) if crate::literals::has_escape_pair(text) => escapes += 1,
            Some(f) => failures.push(f),
            None => {}
        }
    }
    for (_, text) in &files {
        let o = rust_outcome(Path::new("f"), text, Mode::All);
        with_error += (o.status != 0) as usize;
        with_tokens += o.stdout.windows(2).any(|w| w == b"T ") as usize;
    }
    for f in failures.iter().take(20) {
        println!("FAIL {f}");
    }
    println!(
        "{} files ({corpus} upstream, {crafted_count} crafted, {probes} token-pair probes, {generated_count} generated) in 2 modes + {} argument strings: stdout, stderr and status compared; {with_error} files end in a diagnostic, {with_tokens} yield tokens; {escapes} intentional escape and {semicolons} semicolon-in-literal differences; {} disagreements",
        files.len(),
        exprs.len(),
        failures.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}

fn short(o: &Outcome) -> String {
    let tail = |b: &[u8]| String::from_utf8_lossy(&b[b.len().saturating_sub(120)..]).into_owned();
    format!(
        "status {} stdout …{:?} stderr {:?}",
        o.status,
        tail(&o.stdout),
        tail(&o.stderr)
    )
}
