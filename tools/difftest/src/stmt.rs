//! The statement parser and `basm2dot` against the reference: stdout, stderr
//! and exit status of the two executables on source files. The corpus is the
//! upstream cases, examples and library, hand-written files for every
//! directive and block error, line-level and byte-level mutations of all of
//! them, and generated well-nested files. The intentional classes are those of
//! `expr` (malformed numbers stop at the first error; nesting limit).

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::check_upstream;
use crate::expr::{Verdict, classify};
use crate::lex::parallel;
use crate::proc::{self, Bounded, Error};
use crate::vm::Rng;

const CRAFTED: &[&str] = &[
    "",
    "push 1\n",
    "push 1",
    "nop\nhalt\n",
    "nop 123\n",
    "push\n",
    "push 1 2\n",
    "frobnicate 1\n",
    "main:\n",
    "1:\n",
    ":\n",
    "a b:\n",
    "x:\npush x\n",
    "%const x = 1\n",
    "%const x=1+2*3\n",
    "%const x\n",
    "%const x =\n",
    "%const 1 = 2\n",
    "%const x + 1 = 2\n",
    "%const x = 1 2\n",
    "%const x = \"a;b\"\n",
    "%native write\n",
    "%native 1\n",
    "%native a b\n",
    "%assert 1 == 1\n",
    "%assert\n",
    "%include \"std.hasm\"\n",
    "%include std\n",
    "%include\n",
    "%include \"a\" \"b\"\n",
    "%error \"boom\"\n",
    "%error \"bo\\nom\"\n",
    "%error boom\n",
    "%error \"a\" \"b\"\n",
    "%entry main\nmain:\n",
    "%entry main:\npush 1\n",
    "%entry 1:\n",
    "%entry main :\n",
    "%entry\n",
    "%entry a+b\n",
    "%if 1\npush 1\n%end\n",
    "%if 1\npush 1\n%else\npush 2\n%end\n",
    "%if 1\npush 1\n%elif 2\npush 2\n%end\n",
    "%if 1\n%elif 2\n%elif 3\n%else\npush 4\n%end\n",
    "%if 1\npush 1\n",
    "%if 1\npush 1\n%else\npush 2\n",
    "%if 1\npush 1\n%else\n%else\n%end\n",
    "%if 1\npush 1\n%scope\n%end\n",
    "%if 1\nlabel:\n",
    "%if\n",
    "%if 1\n%elif\n%end\n",
    "%else\n",
    "%end\n",
    "%elif 1\n",
    "push 1\n%end\npush 2\n",
    "%scope\npush 1\n%end\n",
    "%scope\npush 1\n",
    "%scope\n%scope\n%end\n",
    "%scope\n%else\n",
    "%for i from 0 to 10\npush i\n%end\n",
    "%for i from 0 to 10\npush i\n",
    "%for i from 0\n%end\n",
    "%for from 0 to 1\n%end\n",
    "%for i 0 to 1\n%end\n",
    "%for i from 0 to 1 2\n%end\n",
    "%for i from 0 to\n%end\n",
    "%for i from (1+2)*3 to f(i, 2)\n%for j from 0 to i\n%end\n%end\n",
    "%func f(a, b) = a + b\n",
    "%func f() = 1\n",
    "%func f(a) if a > 0 = a\n",
    "%func f(a) a\n",
    "%func f(a)\n",
    "%func f(a) = a b\n",
    "%func f(a,) = a\n",
    "%func f(1) = a\n",
    "%func f a = a\n",
    "%func (a) = a\n",
    "%func f(a, b = 1\n",
    "%macro m(a, b)\npush a\npush b\n%end\n",
    "%macro m()\n%end\n",
    "%macro m(a)\npush a\n",
    "%macro m(a) x\n%end\n",
    "%macro m\n%end\n",
    "%macro m(a)\n%if a\n%end\n%end\n",
    "m(1, 2)\n",
    "%m(1, 2)\n",
    "%m()\n",
    "%m(1\n",
    "%m(1) 2\n",
    "%m 1\n",
    "%m\n",
    "% m(1)\n",
    "%(1)\n",
    "%unknown\n",
    "%unknown 1\n",
    "% if 1\n",
    "%if(1)\n%end\n",
    "%IF 1\n",
    "push 1 ; c\n; c\n%const x = 1 ; c\n",
    "%const s = \"a ; b\"\n",
    "push 'a\n",
    "push \"a\n",
    "%const x = 1e\n",
    "%const x = 0xg\n",
    "push -1e\n",
    "push (((((1))))\n",
    "push 1\r\n%const x = 2\r\nlabel:\r\n",
    "\n\n\n%end\n",
    "push 1\n\n\n%else\n",
    "%scope\n\n\n",
    "push \u{e9}\n",
    "%const \u{e9} = 1\n",
    "%if 1\n%if 2\n%if 3\npush 1\n%end\n%else\npush 2\n%end\n%end\n",
    "%if 1\n%scope\n%for i from 0 to 1\n%macro m()\n%end\n%end\n%end\n%end\n",
];

fn mutate(r: &mut Rng, base: &[u8]) -> Vec<u8> {
    let lines: Vec<&[u8]> = base.split_inclusive(|&b| b == b'\n').collect();
    let mut out: Vec<Vec<u8>> = lines.iter().map(|l| l.to_vec()).collect();
    match r.below(6) {
        0 if !out.is_empty() => {
            out.remove(r.below(out.len()));
        }
        1 if !out.is_empty() => {
            let i = r.below(out.len());
            out.insert(i, out[i].clone());
        }
        2 if out.len() > 1 => {
            let (a, b) = (r.below(out.len()), r.below(out.len()));
            out.swap(a, b);
        }
        3 => {
            let at = r.below(out.len() + 1);
            let line = r.pick(&[
                &b"%end\n"[..],
                b"%else\n",
                b"%elif 1\n",
                b"%scope\n",
                b"%if 1\n",
                b"%const x = 1\n",
                b"%for i from 0 to 2\n",
                b"%macro m(a)\n",
                b"push 1\n",
                b"l:\n",
                b"%entry l:\n",
                b"%m(1)\n",
                b"%func f(a) = a\n",
                b"%error \"e\"\n",
                b"%include \"x\"\n",
            ]);
            out.insert(at, line.to_vec());
        }
        4 => {
            let flat: Vec<u8> = out.concat();
            return flat[..r.below(flat.len() + 1)].to_vec();
        }
        _ => {
            let mut flat: Vec<u8> = out.concat();
            if !flat.is_empty() {
                let at = r.below(flat.len());
                flat[at] = r.pick(b"()\"';:%=,+-1x \n\\\xff");
            }
            return flat;
        }
    }
    out.concat()
}

/// Well-nested random files.
fn generate(r: &mut Rng, depth: u32, out: &mut Vec<u8>) {
    for _ in 0..1 + r.below(4) {
        match if depth == 0 { r.below(6) } else { r.below(12) } {
            0 => out.extend_from_slice(b"push 1\n"),
            1 => out.extend_from_slice(b"nop\n"),
            2 => out.extend_from_slice(b"lbl:\n"),
            3 => out.extend_from_slice(b"%const k = 1 + 2 * f(3)\n"),
            4 => out.extend_from_slice(b"jmp lbl\n"),
            5 => out.extend_from_slice(b"%entry lbl:\n"),
            6 => {
                out.extend_from_slice(b"%if a == 1\n");
                generate(r, depth - 1, out);
                match r.below(3) {
                    0 => out.extend_from_slice(b"%else\n"),
                    1 => out.extend_from_slice(b"%elif b\n"),
                    _ => {}
                }
                if out.ends_with(b"%else\n") {
                    generate(r, depth - 1, out);
                }
                if out.ends_with(b"%elif b\n") {
                    generate(r, depth - 1, out);
                    out.extend_from_slice(b"%else\n");
                    generate(r, depth - 1, out);
                }
                out.extend_from_slice(b"%end\n");
            }
            7 => {
                out.extend_from_slice(b"%scope\n");
                generate(r, depth - 1, out);
                out.extend_from_slice(b"%end\n");
            }
            8 => {
                out.extend_from_slice(b"%for i from 0 to n - 1\n");
                generate(r, depth - 1, out);
                out.extend_from_slice(b"%end\n");
            }
            9 => {
                out.extend_from_slice(b"%macro mac(a, b)\n");
                generate(r, depth - 1, out);
                out.extend_from_slice(b"%end\n");
            }
            10 => out.extend_from_slice(b"%mac(1, \"s\", 'c')\n%func g(x) if x > 0 = x * 2\n%assert 1\n%native write\n%error \"m\"\n%include \"i\"\n"),
            _ => out.extend_from_slice(b"%mac()\n"),
        }
    }
}

type Files = Vec<(String, Vec<u8>)>;

fn corpus(up: &Path) -> Result<(Files, usize, usize), Error> {
    let basm = up.join("basm");
    let mut files = Files::new();
    for dir in ["test/cases", "examples", "lib"] {
        let mut paths: Vec<_> = fs::read_dir(basm.join(dir))
            .map_err(|e| e.to_string())?
            .map(|e| e.map(|e| e.path()))
            .collect::<Result<_, _>>()
            .map_err(|e: std::io::Error| e.to_string())?;
        paths.sort();
        for p in paths {
            let ext = p.extension().map(|e| e.to_string_lossy().into_owned());
            if matches!(ext.as_deref(), Some("basm" | "hasm" | "ignored")) {
                files.push((
                    p.display().to_string(),
                    fs::read(&p).map_err(|e| e.to_string())?,
                ));
            }
        }
    }
    let upstream = files.len();
    for (i, c) in CRAFTED.iter().enumerate() {
        files.push((format!("crafted-{i}"), c.as_bytes().to_vec()));
    }
    let crafted = files.len() - upstream;
    let bases: Vec<Vec<u8>> = files.iter().map(|f| f.1.clone()).collect();
    let mut r = Rng(0x5eed_0012);
    for (i, base) in bases.iter().enumerate() {
        for k in 0..40 {
            files.push((format!("mutation-{i}-{k}"), mutate(&mut r, base)));
        }
    }
    for i in 0..3000 {
        let mut text = Vec::new();
        generate(&mut r, 4, &mut text);
        files.push((format!("generated-{i}"), text.clone()));
        files.push((format!("generated-mutated-{i}"), mutate(&mut r, &text)));
    }
    Ok((files, upstream, crafted))
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let rust_bin = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("basm2dot");
    if !rust_bin.exists() {
        return Err(format!(
            "{} not found; run `cargo build --workspace` with the same profile first",
            rust_bin.display()
        )
        .into());
    }
    let tmp = oracle.join("tmp-stmt");
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let reference = oracle.join("plain/basm2dot");
    let (files, upstream, crafted) = corpus(up)?;
    let results = parallel(&files, |(label, text)| -> Result<Verdict, Error> {
        let path = tmp.join(format!("{}.basm", label.replace('/', "_")));
        fs::write(&path, text).map_err(|e| e.to_string())?;
        let want = Command::new(&reference)
            .arg(&path)
            .run_bounded(None, proc::TOOL)?;
        let got = Command::new(&rust_bin)
            .arg(&path)
            .run_bounded(None, proc::TOOL)?;
        let mut verdict = classify(text, &want, &got);
        if let (Verdict::Differ(_), Some(twin)) = (&verdict, crate::literals::twin(text)) {
            fs::write(&path, twin).map_err(|e| e.to_string())?;
            let twin_run = Command::new(&reference)
                .arg(&path)
                .run_bounded(None, proc::TOOL)?;
            if twin_run.status.code() == got.status.code()
                && crate::literals::restore(&twin_run.stdout) == got.stdout
                && crate::literals::restore(&twin_run.stderr) == got.stderr
            {
                verdict = Verdict::Semicolon;
            }
        }
        let _ = fs::remove_file(&path);
        Ok(verdict)
    });
    let (mut ok, mut errors, mut number_stop, mut too_deep, mut escapes, mut semicolons) =
        (0, 0, 0, 0, 0, 0);
    let mut failures = Vec::new();
    for ((label, _), r) in files.iter().zip(results) {
        match r? {
            Verdict::Same { ok: true } => ok += 1,
            Verdict::Same { ok: false } => errors += 1,
            Verdict::NumberStop => number_stop += 1,
            Verdict::Escape => escapes += 1,
            Verdict::Semicolon => semicolons += 1,
            Verdict::TooDeep => too_deep += 1,
            Verdict::Differ(d) => failures.push(format!("{label}: {d}")),
        }
    }
    for f in failures.iter().take(20) {
        println!("FAIL {f}");
    }
    println!(
        "{} files ({upstream} upstream, {crafted} hand-written, the rest mutations and generated): {ok} identical graphs, {errors} identical diagnostics (stdout, stderr, status), {number_stop} intentional number-stop differences, {too_deep} intentional depth-limit differences, {escapes} intentional escape and {semicolons} semicolon-in-literal differences; {} disagreements",
        files.len(),
        failures.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}
