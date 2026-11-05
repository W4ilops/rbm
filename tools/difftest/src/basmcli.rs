//! The `basm` executable against the reference: every case runs in two fresh
//! copies of the same directory, once per build, and stdout, stderr, exit
//! status and the final contents of the directory must be identical.
//! `argv[0]` is `basm` for both.

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use bm::{INST_DEFS, Op, Type};

use crate::check_upstream;
use crate::lex::parallel;
use crate::proc::{self, Bounded, Captured, Error};

const OK: &str = "%entry main:\n push 69\n halt\n";

enum Expect {
    Same,
    /// The reference does something the port deliberately does not.
    Known(&'static str),
    /// The reference dies of a signal (abort, SIGFPE); the port must exit 1
    /// with a diagnostic on stderr and nothing on stdout.
    ReferenceCrash,
    /// The generated text differs only in instructions the port corrects
    /// (see `nasm::explain_text`); everything else is identical.
    CorrectedText(crate::nasm::Target),
}

struct Case {
    label: String,
    args: Vec<String>,
    files: Vec<(&'static str, Vec<u8>)>,
    expect: Expect,
}

fn case(label: &str, args: &[&str]) -> Case {
    Case {
        label: label.to_owned(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        files: Vec::new(),
        expect: Expect::Same,
    }
}

impl Case {
    fn expect(mut self, e: Expect) -> Case {
        self.expect = e;
        self
    }
    fn file(mut self, name: &'static str, text: impl AsRef<[u8]>) -> Case {
        self.files.push((name, text.as_ref().to_vec()));
        self
    }
}

fn snapshot(dir: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>, Error> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) -> std::io::Result<()> {
        for e in fs::read_dir(dir)? {
            let p = e?.path();
            if p.is_dir() {
                walk(root, &p, out)?;
            } else {
                out.push((p.strip_prefix(root).unwrap().to_owned(), fs::read(&p)?));
            }
        }
        Ok(())
    }
    let mut v = Vec::new();
    walk(dir, dir, &mut v).map_err(|e| e.to_string())?;
    v.sort();
    Ok(v)
}

fn fixtures(dir: &Path, up: &Path, c: &Case) -> Result<(), Error> {
    let mut all: Vec<(&str, Vec<u8>)> = vec![
        ("ok.basm", OK.into()),
        ("bad.basm", b"%entry main:\n bogus\n".to_vec()),
        ("noentry.basm", b"push 1\n".to_vec()),
        ("ok.x.basm", OK.into()),
        ("noext", OK.into()),
        ("sub/ok.basm", OK.into()),
        ("inc/lib.hasm", b"%const FROM_INC = 7\n".to_vec()),
        (
            "useinc.basm",
            b"%include \"lib.hasm\"\n%entry main:\n push FROM_INC\n halt\n".to_vec(),
        ),
        ("prior.bm", b"previous output".to_vec()),
        ("data.bin", b"0123456789".to_vec()),
    ];
    all.extend(c.files.iter().map(|(n, b)| (*n, b.clone())));
    let std_path = up.join("basm/lib");
    for (name, bytes) in all {
        let p = dir.join(name);
        fs::create_dir_all(p.parent().unwrap()).map_err(|e| e.to_string())?;
        fs::write(&p, bytes).map_err(|e| e.to_string())?;
    }
    std::os::unix::fs::symlink(&std_path, dir.join("stdlib")).map_err(|e| e.to_string())?;
    fs::create_dir_all(dir.join("outdir")).map_err(|e| e.to_string())?;
    Ok(())
}

struct Ran {
    out: Captured,
    files: Vec<(PathBuf, Vec<u8>)>,
}

fn run_one(bin: &Path, dir: &Path, c: &Case) -> Result<Ran, Error> {
    let out = Command::new(bin)
        .arg0("basm")
        .args(&c.args)
        .current_dir(dir)
        .run_bounded(None, proc::TOOL)?;
    let files = snapshot(dir)?
        .into_iter()
        .filter(|(p, _)| !p.starts_with("stdlib"))
        .collect();
    Ok(Ran { out, files })
}

fn judge(
    c: &Case,
    up: &Path,
    tmp: &Path,
    oracle: &Path,
    rust: &Path,
) -> Result<Result<&'static str, String>, Error> {
    let base = tmp.join(c.label.replace(['/', ' '], "_"));
    let _ = fs::remove_dir_all(&base);
    let (a, b) = (base.join("oracle"), base.join("rust"));
    for d in [&a, &b] {
        fs::create_dir_all(d).map_err(|e| e.to_string())?;
        fixtures(d, up, c)?;
    }
    let mut want = run_one(&oracle.join("plain/basm"), &a, c)?;
    // The port's usage text has one more flag.
    let flag =
        b"    -verify               Verify the bytecode instructions after the translation.\n";
    for stream in [&mut want.out.stdout, &mut want.out.stderr] {
        let text = stream.clone();
        if let Some(at) = text.windows(flag.len()).position(|w| w == flag) {
            let end = at + flag.len();
            stream.splice(
                end..end,
                b"    -checked              Make native programs fault as the virtual machine does.\n"
                    .iter()
                    .copied(),
            );
        }
    }
    let got = run_one(rust, &b, c)?;
    let describe = |r: &Ran| {
        format!(
            "status {:?} stdout {:?} stderr {:?} files {:?}",
            r.out.status.code(),
            String::from_utf8_lossy(&r.out.stdout),
            String::from_utf8_lossy(&r.out.stderr),
            r.files
                .iter()
                .map(|(p, b)| (p.display().to_string(), b.len()))
                .collect::<Vec<_>>()
        )
    };
    let same = want.out.stdout == got.out.stdout
        && want.out.stderr == got.out.stderr
        && want.out.status.code() == got.out.status.code()
        && want.files == got.files;
    let corrected = |kind| {
        want.out.stdout == got.out.stdout
            && want.out.stderr == got.out.stderr
            && want.out.status.code() == got.out.status.code()
            && want.files.len() == got.files.len()
            && want.files.iter().zip(&got.files).all(|(w, g)| {
                w.0 == g.0
                    && (w.1 == g.1
                        || crate::nasm::explain_text(&w.1, &g.1, kind).is_ok_and(|d| !d.is_empty()))
            })
    };
    let verdict = match c.expect {
        Expect::Same if same => Ok("same"),
        Expect::CorrectedText(kind) if corrected(kind) => Ok("known"),
        Expect::Known(_) if !same => Ok("known"),
        Expect::ReferenceCrash
            if want.out.status.code().is_none()
                && got.out.status.code() == Some(1)
                && got.out.stdout.is_empty()
                && got.out.stderr.windows(7).any(|w| w == b"ERROR: ")
                && got
                    .files
                    .iter()
                    .all(|f| want.files.contains(f) || f.0 != Path::new("out.bm")) =>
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

/// The type used where a wrong one is wanted.
fn other(t: Type) -> &'static str {
    if t == Type::Float {
        "Signed_Int"
    } else {
        "Float"
    }
}

/// For every opcode: the right inputs, each input wrong in turn, and one
/// input too few.
fn verify_cases() -> Vec<Case> {
    let mut v = Vec::new();
    for (n, def) in INST_DEFS.iter().enumerate() {
        let op = Op::ALL[n];
        if matches!(op, Op::Halt | Op::Push | Op::Nop) {
            continue;
        }
        let operand = def.operand.map_or(String::new(), |_| " 0".to_owned());
        let prog = |pushes: &[String]| {
            let mut t = String::from("%entry main:\n");
            for p in pushes {
                t += &format!(" push {p}\n");
            }
            t + &format!(" {}{operand}\n halt\n", def.name)
        };
        let good: Vec<String> = def
            .input
            .iter()
            .map(|t| format!("{}(1)", t.name()))
            .collect();
        let name = def.name;
        let mut add = |tag: String, pushes: &[String]| {
            v.push(
                case(
                    &format!("verify-{name}-{tag}"),
                    &["-verify", "-o", "out.bm", "t.basm"],
                )
                .file("t.basm", prog(pushes)),
            );
        };
        add("ok".into(), &good);
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] = format!("{}(1)", other(def.input[i]));
            add(format!("bad{i}"), &bad);
        }
        if !good.is_empty() {
            add("short".into(), &good[1..]);
        }
    }
    v
}

fn generated_extra() -> Vec<Case> {
    let mut v = vec![
        case("verify-ok", &["-verify", "-o", "out.bm", "ok.basm"]),
        case(
            "verify-no-flag-keeps-bad-types",
            &["-o", "out.bm", "t.basm"],
        )
        .file("t.basm", "%entry main:\n push 1\n plusi\n halt\n"),
        case("verify-no-halt", &["-verify", "-o", "out.bm", "t.basm"])
            .file("t.basm", "%entry main:\n push 1\n")
            .expect(Expect::ReferenceCrash),
        case("verify-empty-path", &["-verify", "-o", "out.bm", "t.basm"])
            .file("t.basm", "%entry main:\n")
            .expect(Expect::ReferenceCrash),
        case("verify-jmp", &["-verify", "-o", "out.bm", "t.basm"])
            .file("t.basm", "%entry main:\n jmp main\n halt\n"),
        case("verify-call", &["-verify", "-o", "out.bm", "t.basm"])
            .file("t.basm", "%entry main:\n call main\n halt\n"),
        case("verify-ret", &["-verify", "-o", "out.bm", "t.basm"])
            .file("t.basm", "%entry main:\n ret\n halt\n"),
        case("verify-native", &["-verify", "-o", "out.bm", "t.basm"]).file(
            "t.basm",
            "%native write\n%entry main:\n push 0\n push 0\n push 0\n native write\n halt\n",
        ),
        case(
            "verify-entry-skips-code",
            &["-verify", "-o", "out.bm", "t.basm"],
        )
        .file("t.basm", " jmp 0\n%entry main:\n halt\n"),
        case(
            "verify-entry-after-last",
            &["-verify", "-o", "out.bm", "t.basm"],
        )
        .file("t.basm", " nop\n".repeat(1024) + "%entry end:\n"),
        case("verify-1023-pushes", &["-verify", "-o", "out.bm", "t.basm"]).file(
            "t.basm",
            "%entry main:\n".to_owned() + &" push 1\n".repeat(1023) + " halt\n",
        ),
        case("verify-dup-chain", &["-verify", "-o", "out.bm", "t.basm"]).file(
            "t.basm",
            "%entry main:\n push 1\n dup 0\n dup 1\n swap 2\n drop\n drop\n drop\n drop\n halt\n",
        ),
        case(
            "verify-dup-underflow",
            &["-verify", "-o", "out.bm", "t.basm"],
        )
        .file("t.basm", "%entry main:\n push 1\n dup 1\n halt\n"),
        case(
            "verify-swap-underflow",
            &["-verify", "-o", "out.bm", "t.basm"],
        )
        .file("t.basm", "%entry main:\n push 1\n swap 1\n halt\n"),
        case(
            "verify-introduced-note",
            &["-verify", "-o", "out.bm", "t.basm"],
        )
        .file(
            "t.basm",
            "%entry main:\n\n push 1.5\n\n push Signed_Int(1)\n plusi\n halt\n",
        ),
        case(
            "verify-translation-error-first",
            &["-verify", "-o", "out.bm", "bad.basm"],
        ),
    ];
    v.push(
        case(
            "verify-dup-nonunsigned-operand",
            &["-verify", "-o", "out.bm", "t.basm"],
        )
        .file("t.basm", "%entry main:\n push 1\n dup Mem_Addr(0)\n halt\n")
        .expect(Expect::ReferenceCrash),
    );
    v
}

fn cli_cases() -> Vec<Case> {
    let c = |l: &str, a: &[&str]| case(l, a);
    vec![
        c("no-args", &[]),
        c("help", &["-h"]),
        c("help-after-error-free-args", &["ok.basm", "-h"]),
        c("help-after-second-input", &["a", "b", "-h"]),
        c("list", &["-t", "list"]),
        c("list-after-input", &["ok.basm", "-t", "list"]),
        c("list-before-bad-target", &["-t", "list", "-t", "nope"]),
        c("bad-target-before-list", &["-t", "nope", "-t", "list"]),
        c("target-missing-value", &["-t"]),
        c("output-missing-value", &["-o"]),
        c("include-missing-value", &["-I"]),
        c("include-flag-eats-next", &["-I", "-h"]),
        c("unknown-target", &["-t", "nope", "ok.basm"]),
        c("target-case-sensitive", &["-t", "BM", "ok.basm"]),
        c("target-bm-explicit", &["-t", "bm", "ok.basm"]),
        c("two-inputs", &["ok.basm", "bad.basm"]),
        c("same-input-twice", &["ok.basm", "ok.basm"]),
        c("unknown-flag-is-input", &["-x"]),
        c("single-dash", &["-"]),
        c("no-input", &["-o", "out.bm"]),
        c("no-input-verify", &["-verify"]),
        c("default-output", &["ok.basm"]),
        c("default-output-subdir", &["sub/ok.basm"]),
        c("default-output-double-ext", &["ok.x.basm"]),
        c("default-output-no-ext", &["noext"]),
        c("default-output-dot-slash", &["./ok.basm"]),
        c("default-output-with-target", &["-t", "bm", "-o", "out.bm", "ok.basm"]),
        c("explicit-output", &["-o", "out.bm", "ok.basm"]),
        c("output-after-input", &["ok.basm", "-o", "out.bm"]),
        c("output-twice-last-wins", &["-o", "a.bm", "-o", "b.bm", "ok.basm"]),
        c("output-overwrites", &["-o", "prior.bm", "ok.basm"]),
        c("failed-assembly-keeps-output", &["-o", "prior.bm", "bad.basm"]),
        c("no-entry-keeps-output", &["-o", "prior.bm", "noentry.basm"]),
        c("failed-assembly-no-new-output", &["-o", "out.bm", "bad.basm"]),
        c("missing-input", &["nothing.basm"]),
        c("directory-input", &["sub"]).expect(Expect::ReferenceCrash),
        c("empty-input-name", &[""]),
        c("output-in-missing-dir", &["-o", "nodir/out.bm", "ok.basm"]),
        c("output-is-directory", &["-o", "outdir", "ok.basm"]),
        c("output-dev-full", &["-o", "/dev/full", "ok.basm"]).expect(Expect::Known("a failed write is reported; the reference ignores the flush error and exits 0")),
        c("output-dev-full-large", &["-o", "/dev/full", "t.basm"]).file("t.basm", "%const a = byte_array(100000, 1)\n%entry main:\n push a\n halt\n"),
        c("output-empty-name", &["-o", "", "ok.basm"]),
        c("include-path", &["-I", "inc", "useinc.basm"]),
        c("include-path-trailing-slash", &["-I", "inc/", "useinc.basm"]),
        c("include-path-missing-dir", &["-I", "nothing", "useinc.basm"]),
        c("include-order-flags-after-input", &["useinc.basm", "-I", "inc"]),
        c("include-std", &["-I", "stdlib", "-o", "out.bm", "std.basm"]).file("std.basm", "%include \"std.hasm\"\n%entry main:\n push 1\n halt\n"),
        c("target-nasm-linux", &["-t", "nasm-linux-x86-64", "-o", "out.asm", "ok.basm"]),
        c("target-nasm-freebsd", &["-t", "nasm-freebsd-x86-64", "ok.basm"]),
        c("target-nasm-windows", &["-t", "nasm-windows-x86-64", "-o", "out.asm", "ok.basm"]).expect(Expect::CorrectedText(crate::nasm::Target::Nasm(true))),
        c("target-nasm-macos", &["-t", "nasm-macos-x86-64", "-o", "out.asm", "ok.basm"]),
        c("target-gas", &["-t", "gas-freebsd-arm64", "ok.basm"]).expect(Expect::CorrectedText(crate::nasm::Target::Gas)),
        c("capacity-program", &["-o", "out.bm", "t.basm"]).file("t.basm", "%entry main:\n%for i from 0 to 1024\n nop\n%end\n").expect(Expect::ReferenceCrash),
        c("capacity-program-exact", &["-o", "out.bm", "t.basm"]).file("t.basm", "%entry main:\n%for i from 1 to 1024\n nop\n%end\n"),
        c("capacity-memory", &["-o", "out.bm", "t.basm"]).file("t.basm", "%const a = byte_array(640001, 1)\n%entry main:\n push a\n halt\n").expect(Expect::ReferenceCrash),
        c("capacity-memory-exact", &["-o", "out.bm", "t.basm"]).file("t.basm", "%const a = byte_array(640000, 1)\n%entry main:\n push a\n halt\n"),
        c("capacity-native-name", &["-o", "out.bm", "t.basm"]).file("t.basm", format!("%native {}\n%entry main:\n halt\n", "n".repeat(255))),
        c("capacity-native-name-exact", &["-o", "out.bm", "t.basm"]).file("t.basm", format!("%native {}\n%entry main:\n halt\n", "n".repeat(254))),
        c("malformed-number", &["-o", "out.bm", "t.basm"]).file("t.basm", "%entry main:\n push 12abc\n halt\n").expect(Expect::Known("malformed number: the port stops at the first error, the reference goes on and reports a second one")),
        c("malformed-directive", &["-o", "out.bm", "t.basm"]).file("t.basm", "%bogus\n"),
        c("unterminated-string", &["-o", "out.bm", "t.basm"]).file("t.basm", "%const s = \"abc\n%entry main:\n halt\n"),
        c("file-builtin", &["-o", "out.bm", "t.basm"]).file("t.basm", "%entry main:\n push len(file(\"data.bin\"))\n halt\n"),
    ]
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let rust = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("basm");
    if !rust.exists() {
        return Err(format!(
            "{} not found; run `cargo build --workspace` with the same profile first",
            rust.display()
        )
        .into());
    }
    let tmp = oracle.join("tmp-basmcli");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let mut cases = cli_cases();
    let cli = cases.len();
    cases.extend(generated_extra());
    cases.extend(verify_cases());
    let results = parallel(&cases, |c| judge(c, up, &tmp, oracle, &rust));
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
        match c.expect {
            Expect::Known(why) => println!("KNOWN {}: {why}", c.label),
            Expect::CorrectedText(_) => println!(
                "CORRECTED {}: text differs in corrected instructions only",
                c.label
            ),
            _ => {}
        }
    }
    for f in failures.iter().take(25) {
        println!("FAIL {f}");
    }
    println!(
        "{} basm invocations ({cli} CLI, {} verifier): {same} identical (stdout, stderr, status, resulting files), {known} intentional differences, {crashes} reference crashes answered by a diagnostic; {} failures",
        cases.len(),
        cases.len() - cli,
        failures.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}
