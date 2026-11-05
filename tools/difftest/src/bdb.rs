//! The `bdb` executable against the reference: scripted sessions on stdin,
//! compared on stdout, stderr and exit status. The reference runs with
//! unbuffered standard output so that what it printed before it aborted is
//! kept.
//!
//! The one deliberate difference is the deletion of a breakpoint that is not
//! the first: the reference stops on an assertion, the port deletes it. A
//! session where that happens must still agree up to the abort.

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::check_upstream;
use crate::lex::parallel;
use crate::proc::{self, Bounded, Error};

/// Programs the sessions run on, as assembly text.
const PROGRAMS: &[(&str, &str)] = &[
    (
        "call",
        "%native write\n%const msg = \"hi\\n\"\n%entry main:\n    call f\n    push msg\n    push len(msg)\n    native write\n    halt\nf:\n    push 1\n    push 2\n    plusi\n    drop\n    ret\n",
    ),
    (
        "loop",
        "%entry main:\n    push 3\nagain:\n    push 1\n    minusi\n    dup 0\n    jmp_if again\n    halt\n",
    ),
    (
        "div",
        "%entry main:\n    push 1\n    push 0\n    divu\n    halt\n",
    ),
    ("underflow", "%entry main:\n    drop\n    halt\n"),
    (
        "floats",
        "%entry main:\n    push 3.14\n    push -1.5\n    push 0.0\n    push 0.0\n    divf\n    push -1\n    push 18446744073709551615\n    push 640000\n    push 0\n    halt\n",
    ),
    (
        "natives",
        "%native write\n%native foo\n%const msg = \"x\"\n%entry main:\n    push msg\n    push len(msg)\n    native write\n    push 1\n    native foo\n    halt\n",
    ),
    (
        "entry-middle",
        "    push 1\n    push 2\n%entry main:\n    push 3\n    plusi\n    halt\n",
    ),
    ("halt-only", "%entry main:\n    halt\n"),
    ("entry-at-end", "    nop\n%entry main:\n"),
    (
        "stack",
        "%entry main:\n    push 1\n    push 2\n    push 3\n    push 4\n    push 5\n    push 6\n    push 7\n    push 8\n    push 9\n    push 10\n    halt\n",
    ),
    (
        "calls",
        "%entry main:\n    call a\n    call a\n    halt\na:\n    call b\n    ret\nb:\n    push 7\n    drop\n    ret\n",
    ),
    ("ret-first", "%entry main:\n    ret\n    halt\n"),
    (
        "memory",
        "%const bytes = \"0123456789abcdefghijklmnopqrstuvwxyz\"\n%entry main:\n    push 639999\n    push 7\n    write8\n    push bytes\n    read8u\n    halt\n",
    ),
];

/// Upstream's Bang examples are built with the reference compiler.
const BANG: &[&str] = &["hello", "while", "ptr"];

/// Lines a session may contain.
const COMMANDS: &[&str] = &[
    "s",
    "s",
    "s",
    "n",
    "n",
    "c",
    "r",
    "r",
    "p",
    "w",
    "h",
    "",
    "",
    "y",
    "n",
    "x 0 32",
    "x 8 8",
    "x 0 0",
    "x 5",
    "x",
    "x abc 1",
    "x 0 abc",
    "x 639990 32",
    "x 18446744073709551600 40",
    "x  0   8",
    "x +4 4",
    "x -1 3",
    "z",
    "step",
    "b",
    "b 0",
    "b 1",
    "b 2",
    "b 3",
    "b 4",
    "b 99",
    "b abc",
    "b -1",
    "d 0",
    "d 1",
    "d 2",
    "d 3",
    "d 99",
    "d abc",
    "q",
    "S",
    "N",
];

struct Session {
    label: String,
    program: usize,
    input: Vec<u8>,
}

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
}

fn hand_written() -> Vec<(&'static str, Vec<u8>)> {
    let s = |t: &str| t.as_bytes().to_vec();
    vec![
        ("eof", s("")),
        ("quit", s("q\n")),
        ("quit-no-newline", s("q")),
        ("no-newline-last-command", s("h")),
        ("only-newlines", s("\n\n\n")),
        ("help-repeat", s("h\n\n\n")),
        ("step-repeat", s("s\n\n\n\n\n")),
        ("spaces-line-loses-repeat", s("s\n   \n\n\n")),
        ("run-all", s("r\nc\n")),
        ("run-then-restart-yes", s("r\nr\ny\nc\n")),
        ("run-then-restart-yes-twice", s("r\ny\n\nr\ny\nr\n")),
        ("run-restart-no", s("r\nr\nn\np\n")),
        ("run-restart-blank", s("r\nr\n\np\n")),
        ("run-restart-junk", s("r\nr\nmaybe\np\n")),
        ("run-restart-eof", s("r\nr\n")),
        ("run-restart-eof-after-y", s("r\nr\ny")),
        ("run-halted-answer-N", s("r\nr\nNo\nw\n")),
        ("run-halted-answer-Y", s("r\nr\nYes\nw\n")),
        ("step-all", s("s\ns\ns\ns\ns\ns\ns\ns\ns\ns\ns\ns\n")),
        ("step-over-all", s("n\nn\nn\nn\nn\nn\nn\nn\n")),
        ("step-over-then-continue", s("s\nn\nn\nc\n")),
        ("breakpoint-set-run", s("b 2\nr\nc\nc\n")),
        ("breakpoint-twice", s("b 2\nb 2\nr\n")),
        ("breakpoint-delete-first", s("b 2\nb 3\nd 2\nr\nc\n")),
        ("breakpoint-delete-only", s("b 2\nd 2\nr\n")),
        ("breakpoint-delete-missing", s("d 2\n")),
        ("breakpoint-delete-junk-deletes-zero", s("b 0\nd junk\nr\n")),
        ("breakpoint-delete-junk-no-zero", s("b 1\nd junk\nr\n")),
        (
            "breakpoint-delete-second-aborts-reference",
            s("b 1\nb 2\nd 2\nr\n"),
        ),
        (
            "breakpoint-delete-third-aborts-reference",
            s("b 1\nb 2\nb 3\nd 3\nc\n"),
        ),
        ("breakpoint-at-entry", s("b 0\nr\ns\nc\n")),
        ("breakpoint-hit-step-over", s("b 2\nr\nn\nn\nn\n")),
        ("breakpoint-step-over-into", s("b 1\nr\nn\nb 3\nn\nc\n")),
        ("breakpoint-after-halt", s("r\nb 1\nr\ny\nc\n")),
        ("breakpoint-restart-keeps", s("b 1\nr\nr\ny\nc\n")),
        (
            "breakpoints-many",
            s(&format!(
                "{}r\nc\nc\nc\nc\nc\nc\n",
                (0..12).map(|i| format!("b {i}\n")).collect::<String>()
            )),
        ),
        (
            "breakpoint-numbers",
            s(
                "b 18446744073709551615\nb 18446744073709551616\nb 00007\nb +3\nb 3x\nb 0x10\nb  4 \n",
            ),
        ),
        ("stack-dump", s("r\np\n")),
        ("stack-dump-before", s("p\n")),
        ("where", s("w\ns\nw\n")),
        ("inspect", s("x 0 16\nx 0 17\nx 15 2\nx 0 1\nx 0 0\nx 7\n")),
        (
            "inspect-end-of-memory",
            s("x 639984 16\nx 639990 32\nx 640000 16\nx 639999 1\n"),
        ),
        (
            "inspect-wrap",
            s("x 18446744073709551615 3\nx 18446744073709551608 16\n"),
        ),
        ("inspect-bad", s("x zz 1\nx 1 zz\nx 1 2 3\nx 1,2\n")),
        ("inspect-spaces", s("x    0     16\n  x 0 8  \n")),
        ("inspect-tab", s("x\t0\t8\n")),
        (
            "long-line",
            s("x 0 16                                         \n"),
        ),
        (
            "long-line-second-chunk-command",
            s("                              s\n"),
        ),
        ("long-line-31", s(&format!("x 0 8{}\n", " ".repeat(25)))),
        ("long-line-30", s(&format!("x 0 8{}\n", " ".repeat(24)))),
        ("long-line-32", s(&format!("x 0 8{}\n", " ".repeat(26)))),
        (
            "long-line-then-help",
            s("c                              h\n"),
        ),
        ("long-line-no-newline", s(&"p".repeat(100))),
        ("crlf", s("s\r\ns\r\nh\r\n")),
        ("cr-only", s("s\rh\r")),
        ("tab-indent", s("\ts\n\t\tp\n")),
        ("nul-byte", b"s\0s\np\n".to_vec()),
        ("nul-first", b"\0s\ns\n".to_vec()),
        ("high-bytes", b"\xff\xfe\ns\n\xc3\xa9\n".to_vec()),
        ("uppercase", s("S\nN\nQ\nH\nR\nC\n")),
        (
            "word-commands",
            s("step\nnext\ncontinue\nprint\nwhere\nhelp\nquit\n"),
        ),
        ("unknown", s("?\n!\n#\n1\n")),
        ("fault-continue", s("r\nc\nc\ns\nn\np\nw\n")),
        ("fault-restart", s("r\nr\ny\nr\n")),
    ]
}

fn session_input(rng: &mut Rng) -> Vec<u8> {
    let mut input = String::new();
    for _ in 0..3 + rng.below(30) {
        input += COMMANDS[rng.below(COMMANDS.len())];
        input.push('\n');
    }
    if rng.below(4) == 0 {
        input.pop();
    }
    input.into_bytes()
}

fn run_tool(
    bin: &Path,
    wrap: bool,
    program: &Path,
    input: &[u8],
    dir: &Path,
) -> Result<proc::Captured, Error> {
    let mut cmd = if wrap {
        let mut c = Command::new("stdbuf");
        c.args(["-o0"]).arg(bin);
        c
    } else {
        Command::new(bin)
    };
    cmd.arg(program).current_dir(dir);
    cmd.run_bounded(Some(input.to_vec()), proc::TOOL)
}

fn judge(
    s: &Session,
    programs: &[PathBuf],
    tmp: &Path,
    oracle: &Path,
    rust: &Path,
) -> Result<Result<&'static str, String>, Error> {
    let dir = tmp.join(&s.label);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let program = &programs[s.program];
    let mut want = run_tool(&oracle.join("plain/bdb"), true, program, &s.input, &dir)?;
    let got = run_tool(rust, false, program, &s.input, &dir)?;
    let _ = fs::remove_dir_all(&dir);
    // Known difference: a native id equal to the number of natives passes the
    // reference's guard and ends in the null native; the port refuses the id.
    let known = String::from_utf8_lossy(&want.stderr).contains("ERR_NULL_NATIVE");
    if known {
        want.stderr = String::from_utf8_lossy(&want.stderr)
            .replace("ERR_NULL_NATIVE", "ERR_ILLEGAL_OPERAND")
            .into_bytes();
    }
    let same = want.stdout == got.stdout
        && want.stderr == got.stderr
        && want.status.code() == got.status.code()
        && want.status.signal() == got.status.signal();
    if same {
        return Ok(Ok(if known { "known" } else { "same" }));
    }
    let aborted = want.status.signal() == Some(6)
        && String::from_utf8_lossy(&want.stderr).contains("breakpoint <= state->breakpoints")
        && got.stdout.starts_with(&want.stdout)
        && got.status.code() == Some(0);
    if aborted {
        return Ok(Ok("abort"));
    }
    let show = |c: &proc::Captured| {
        format!(
            "status {:?}/{:?}\n    stdout {:?}\n    stderr {:?}",
            c.status.code(),
            c.status.signal(),
            String::from_utf8_lossy(&c.stdout),
            String::from_utf8_lossy(&c.stderr)
        )
    };
    Ok(Err(format!(
        "{} on {}: input {:?}\n  oracle: {}\n  rust:   {}",
        s.label,
        program.display(),
        String::from_utf8_lossy(&s.input),
        show(&want),
        show(&got)
    )))
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let rust = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("bdb");
    if !rust.exists() {
        return Err(format!(
            "{} not found; run `cargo build --workspace` with the same profile first",
            rust.display()
        )
        .into());
    }
    let tmp = oracle.join("tmp-bdb");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;

    // Programs, assembled by the reference.
    let mut programs: Vec<PathBuf> = Vec::new();
    for (name, text) in PROGRAMS {
        let src = tmp.join(format!("{name}.basm"));
        fs::write(&src, text).map_err(|e| e.to_string())?;
        let bm = tmp.join(format!("{name}.bm"));
        let r = Command::new(oracle.join("plain/basm"))
            .arg("-o")
            .arg(&bm)
            .arg(&src)
            .run_bounded(None, proc::TOOL)?;
        if !r.status.success() {
            return Err(format!("{name}: {}", String::from_utf8_lossy(&r.stderr)).into());
        }
        programs.push(bm);
    }
    for name in BANG {
        let bm = tmp.join(format!("bang-{name}.bm"));
        let r = Command::new(oracle.join("plain/bang"))
            .args(["build", "-o"])
            .arg(&bm)
            .arg(up.join(format!("bang/examples/{name}.bang")))
            .run_bounded(None, proc::TOOL)?;
        if !r.status.success() {
            return Err(format!("{name}: {}", String::from_utf8_lossy(&r.stderr)).into());
        }
        programs.push(bm);
    }

    let mut sessions = Vec::new();
    for (name, input) in hand_written() {
        for p in 0..programs.len() {
            sessions.push(Session {
                label: format!("{name}-{p}"),
                program: p,
                input: input.clone(),
            });
        }
    }
    let hand = sessions.len();
    let mut rng = Rng(0xbdb);
    for n in 0..1500 {
        sessions.push(Session {
            label: format!("random-{n}"),
            program: rng.below(programs.len()),
            input: session_input(&mut rng),
        });
    }

    let results = parallel(&sessions, |s| judge(s, &programs, &tmp, oracle, &rust));
    let (mut same, mut aborts, mut known) = (0, 0, 0);
    let mut failures = Vec::new();
    for r in results {
        match r? {
            Ok("same") => same += 1,
            Ok("known") => known += 1,
            Ok(_) => aborts += 1,
            Err(f) => failures.push(f),
        }
    }
    let cli = cli_cases(&tmp, oracle, &rust, &programs)?;
    for f in failures.iter().take(20) {
        println!("FAIL {f}");
    }
    for f in cli.iter().take(20) {
        println!("FAIL {f}");
    }
    println!(
        "{} bdb sessions on {} programs ({hand} scripted, {} seeded): {same} identical (stdout, stderr, status), {known} identical but for the null-native diagnostic, {aborts} where the reference stops on its breakpoint-deletion assertion and the port goes on; command line: 6 cases, {} failures; {} failures in all",
        sessions.len(),
        programs.len(),
        sessions.len() - hand,
        cli.len(),
        failures.len() + cli.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty() && cli.is_empty())
}

/// Start-up failures: no argument, a missing file, a file that is not `.bm`.
fn cli_cases(
    tmp: &Path,
    oracle: &Path,
    rust: &Path,
    programs: &[PathBuf],
) -> Result<Vec<String>, Error> {
    let junk = tmp.join("junk.bm");
    fs::write(
        &junk,
        b"not a bm file at all, not a bm file at all, not a bm file",
    )
    .map_err(|e| e.to_string())?;
    let short = tmp.join("short.bm");
    fs::write(&short, b"bm").map_err(|e| e.to_string())?;
    let cases: Vec<(&str, Vec<std::ffi::OsString>)> = vec![
        ("no-args", vec![]),
        ("missing-file", vec!["nothing.bm".into()]),
        ("junk-file", vec![junk.into_os_string()]),
        ("short-file", vec![short.into_os_string()]),
        ("directory", vec![".".into()]),
        (
            "extra-args",
            vec![programs[0].clone().into_os_string(), "more".into()],
        ),
    ];
    let mut failures = Vec::new();
    for (label, args) in cases {
        let run = |bin: &Path| -> Result<proc::Captured, Error> {
            Command::new(bin)
                .args(&args)
                .current_dir(tmp)
                .run_bounded(Some(b"q\n".to_vec()), proc::TOOL)
        };
        let (want, got) = (run(&oracle.join("plain/bdb"))?, run(rust)?);
        if want.stdout != got.stdout
            || want.stderr != got.stderr
            || want.status.code() != got.status.code()
            || want.status.signal() != got.status.signal()
        {
            failures.push(format!(
                "cli {label}: oracle {:?} {:?} {:?}, rust {:?} {:?} {:?}",
                want.status.code(),
                String::from_utf8_lossy(&want.stdout),
                String::from_utf8_lossy(&want.stderr),
                got.status.code(),
                String::from_utf8_lossy(&got.stdout),
                String::from_utf8_lossy(&got.stderr)
            ));
        }
    }
    Ok(failures)
}
