//! `bme -n` against the oracle: C shared objects built from
//! `fixtures/native/` against the pinned `bm.h` are loaded by the reference
//! and by the Rust `bme`, and stdout, stderr and exit status are compared with
//! stdout as a pipe and as a file. A last group closes the reader of stdout.

use std::fs;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use bm::Op::{self, *};

use crate::check_upstream;
use crate::cli::program;
use crate::proc::{self, Bounded, Error};

#[derive(PartialEq)]
pub(crate) struct Out {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: Option<i32>,
    pub signal: Option<i32>,
}

impl std::fmt::Debug for Out {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "status {:?} signal {:?}\n    stdout {:?}\n    stderr {:?}",
            self.status,
            self.signal,
            String::from_utf8_lossy(&self.stdout),
            String::from_utf8_lossy(&self.stderr)
        )
    }
}

/// Runs `bin` with stdout as a pipe, or as the file `redirect`.
pub(crate) fn exec(bin: &Path, args: &[&Path], redirect: Option<&Path>) -> Result<Out, Error> {
    let mut cmd = match redirect {
        None => {
            let mut c = Command::new(bin);
            c.arg0("bme");
            c
        }
        Some(file) => {
            let mut c = Command::new("bash");
            c.args(["-c", "exec -a bme \"$0\" \"$@\" >\"$OUT\""])
                .arg(bin);
            c.env("OUT", file);
            c
        }
    };
    let c = cmd.args(args).run_bounded(None, proc::TOOL)?;
    let stdout = match redirect {
        None => c.stdout,
        Some(file) => fs::read(file).map_err(|e| e.to_string())?,
    };
    Ok(Out {
        stdout,
        stderr: c.stderr,
        status: c.status.code(),
        signal: c.status.signal(),
    })
}

/// Runs `bin` with the reading end of its stdout already closed.
fn exec_closed_pipe(bin: &Path, args: &[&Path]) -> Result<Option<i32>, Error> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    drop(child.stdout.take());
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(s.signal().or(s.code().map(|c| 1000 + c)));
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Timeout(format!(
                "{} with a closed stdout",
                bin.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn build_fixture(up: &Path, src: &Path, out: &Path) -> Result<(), Error> {
    let r = Command::new("cc")
        .args(["-fPIC", "-shared", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(up.join("bm/src"))
        .arg("-I")
        .arg(up.join("common"))
        .arg("-o")
        .arg(out)
        .arg(src)
        .run_bounded(None, proc::BATCH)?;
    if r.status.success() {
        Ok(())
    } else {
        Err(format!(
            "cc {}: {}",
            src.display(),
            String::from_utf8_lossy(&r.stderr)
        )
        .into())
    }
}

struct Case {
    name: &'static str,
    file: Option<Vec<u8>>,
    /// Objects to load, in order, from `a`, `b`; anything else is a path.
    libs: &'static [&'static str],
    extra: &'static [&'static str],
    known: Option<&'static str>,
}

fn prog(insts: &[(Op, u64)], externals: &[&[u8]]) -> Option<Vec<u8>> {
    // 0 "A\n"  2 "B\n\0"  5 "C\n"  7 "D\n\0"  16..21 = 1..5  21 = 7
    let mut mem = vec![0u8; 32];
    mem[0..2].copy_from_slice(b"A\n");
    mem[2..5].copy_from_slice(b"B\n\0");
    mem[5..7].copy_from_slice(b"C\n");
    mem[7..10].copy_from_slice(b"D\n\0");
    mem[16..21].copy_from_slice(&[1, 2, 3, 4, 5]);
    mem[21] = 7;
    Some(program(insts, &mem, externals))
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let rust_dir = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .ok_or("no exe dir")?
        .to_path_buf();
    let rust_bme = rust_dir.join("bme");
    if !rust_bme.exists() {
        return Err("bme not found next to difftest; run `cargo build --workspace` first".into());
    }
    let ref_bme = oracle.join("plain/bme");
    let dir: PathBuf = oracle.join("tmp-native");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/native");
    build_fixture(up, &fixtures.join("nat_a.c"), &dir.join("a.so"))?;
    build_fixture(up, &fixtures.join("nat_b.c"), &dir.join("b.so"))?;

    let print = b"print_u64".as_slice();
    let order = prog(
        &[
            (Push, 0),
            (Push, 2),
            (Native, 0),
            (Push, 2),
            (Native, 1),
            (Push, 5),
            (Push, 2),
            (Native, 0),
            (Push, 7),
            (Native, 1),
            (Halt, 0),
        ],
        &[b"write", b"say"],
    );
    let state = prog(
        &[
            (Push, 16),
            (Push, 5),
            (Native, 0),
            (Native, 3),
            (Push, 16),
            (Push, 5),
            (Push, 9),
            (Native, 1),
            (Push, 16),
            (Push, 5),
            (Native, 0),
            (Native, 3),
            (Push, 41),
            (Native, 2),
            (Native, 3),
            (Native, 4),
            (Halt, 0),
        ],
        &[b"sum_mem", b"fill", b"inc", print, b"dump_stack_size"],
    );
    let ptr = prog(
        &[
            (Push, 20),
            (Native, 0),
            (Push, 0x5a),
            (Native, 1),
            (Push, 20),
            (Read8U, 0),
            (Native, 6),
            (Push, 21),
            (Native, 0),
            (Native, 2),
            (Native, 6),
            (Push, 22),
            (Native, 0),
            (Native, 3),
            (Push, 22),
            (Push, 0x33),
            (Write8, 0),
            (Native, 4),
            (Native, 6),
            (Push, 0x44),
            (Native, 5),
            (Push, 22),
            (Read8U, 0),
            (Native, 6),
            (Halt, 0),
        ],
        &[
            b"external",
            b"ptr_store",
            b"ptr_load",
            b"keep",
            b"kept_load",
            b"kept_store",
            print,
        ],
    );
    let looped = prog(
        &[
            (Push, 0),
            (Native, 0),
            (Dup, 0),
            (Push, 100),
            (LtU, 0),
            (JmpIf, 1),
            (Native, 1),
            (Halt, 0),
        ],
        &[b"inc", print],
    );
    let multi = prog(
        &[
            (Push, 1),
            (Native, 0),
            (Native, 2),
            (Native, 1),
            (Native, 2),
            (Halt, 0),
        ],
        &[b"inc", b"only_b", print],
    );
    let print_then = |name: &'static [u8]| {
        prog(
            &[
                (Push, 6),
                (Native, 1),
                (Push, 2),
                (Native, 2),
                (Native, 0),
                (Halt, 0),
            ],
            &[name, b"print_u64", b"say"],
        )
    };

    let c = |name, file, libs, extra, known| Case {
        name,
        file,
        libs,
        extra,
        known,
    };
    let cases = vec![
        c("order", order, &["a"], &[], None),
        c("state", state, &["a"], &[], None),
        c("external pointer", ptr, &["a"], &[], None),
        c("100 native calls", looped.clone(), &["a"], &[], None),
        c(
            "100 native calls, -l 10",
            looped,
            &["a"],
            &["-l", "10"],
            None,
        ),
        c(
            "first object wins (a b)",
            multi.clone(),
            &["a", "b"],
            &[],
            None,
        ),
        c(
            "first object wins (b a)",
            multi.clone(),
            &["b", "a"],
            &[],
            None,
        ),
        c(
            "symbol only in the second",
            multi.clone(),
            &["b"],
            &[],
            None,
        ),
        c("same object twice", multi, &["a", "a", "b"], &[], None),
        c(
            "missing symbol",
            prog(&[(Halt, 0)], &[b"nosuch"]),
            &["a"],
            &[],
            None,
        ),
        c(
            "no libraries",
            prog(&[(Halt, 0)], &[b"inc"]),
            &[],
            &[],
            None,
        ),
        c(
            "missing library",
            prog(&[(Halt, 0)], &[b"write"]),
            &["/nonexistent/lib.so"],
            &[],
            None,
        ),
        c(
            "library after missing",
            prog(&[(Halt, 0)], &[b"write"]),
            &["a", "/nonexistent/lib.so"],
            &[],
            None,
        ),
        c("-n without value", None, &[], &["-n"], None),
        c(
            "not a library",
            prog(&[(Halt, 0)], &[b"write"]),
            &["__file__"],
            &[],
            None,
        ),
        c(
            "output, then native error",
            print_then(b"fail_div"),
            &["a"],
            &[],
            None,
        ),
        c(
            "output, then unknown native code",
            print_then(b"fail_unknown"),
            &["a"],
            &[],
            Some(
                "unknown native return code: upstream's err_as_cstr has no name for it; the port reports ERR_UNKNOWN_NATIVE_ERROR (code 11); the reference aborts with SIGABRT and loses its buffered stdout",
            ),
        ),
        c(
            "native underflow",
            prog(&[(Native, 0)], &[b"inc"]),
            &["a"],
            &[],
            None,
        ),
        c(
            "builtin write wins over a library",
            prog(&[(Push, 0), (Push, 2), (Native, 0), (Halt, 0)], &[b"write"]),
            &["a"],
            &[],
            None,
        ),
    ];

    let (mut total, mut failures, mut known) = (0, Vec::new(), Vec::new());
    for case in &cases {
        let mut args: Vec<&Path> = Vec::new();
        let libs: Vec<PathBuf> = case
            .libs
            .iter()
            .map(|l| match *l {
                "a" => dir.join("a.so"),
                "b" => dir.join("b.so"),
                "__file__" => dir.join("not-a-library.so"),
                p => PathBuf::from(p),
            })
            .collect();
        fs::write(dir.join("not-a-library.so"), b"hello").map_err(|e| e.to_string())?;
        for l in &libs {
            args.push(Path::new("-n"));
            args.push(l);
        }
        for e in case.extra {
            args.push(Path::new(e));
        }
        let bm = dir.join(format!(
            "{}.bm",
            case.name.replace([' ', ',', '(', ')', '-'], "_")
        ));
        if let Some(bytes) = &case.file {
            fs::write(&bm, bytes).map_err(|e| e.to_string())?;
            args.push(&bm);
        }
        for mode in ["pipe", "file"] {
            total += 1;
            let (f1, f2) = (dir.join("out-ref.txt"), dir.join("out-rust.txt"));
            let redirect = |f: &Path| (mode == "file").then(|| f.to_owned());
            let want = exec(&ref_bme, &args, redirect(&f1).as_deref())?;
            let got = exec(&rust_bme, &args, redirect(&f2).as_deref())?;
            let label = format!("{} [{mode}]", case.name);
            let report = format!("{label}\n  oracle: {want:?}\n  rust:   {got:?}");
            match (want == got, case.known) {
                (true, None) => {}
                (false, Some(why)) => known.push(format!(
                    "{label}: {why}\n  oracle: {want:?}\n  rust:   {got:?}"
                )),
                (false, None) => failures.push(report),
                (true, Some(_)) => {
                    failures.push(format!("{label}: expected a difference but outputs match"))
                }
            }
        }
    }

    // A closed stdout: the writer dies of SIGPIPE in both, whether the
    // output comes from a library or from the builtin `write`.
    let say_loop = program(
        &[(Push, 2), (Native, 0), (Jmp, 0)],
        b"..B\n\0...",
        &[b"say"],
    );
    let write_loop = program(
        &[(Push, 0), (Push, 4), (Native, 0), (Jmp, 0)],
        b"xxxxxxxx",
        &[b"write"],
    );
    for (name, bytes) in [("say_loop", say_loop), ("write_loop", write_loop)] {
        let bm = dir.join(format!("{name}.bm"));
        fs::write(&bm, bytes).map_err(|e| e.to_string())?;
        let a = dir.join("a.so");
        let args = [Path::new("-n"), a.as_path(), bm.as_path()];
        total += 1;
        let (want, got) = (
            exec_closed_pipe(&ref_bme, &args)?,
            exec_closed_pipe(&rust_bme, &args)?,
        );
        if want != got {
            failures.push(format!(
                "closed stdout, {name}: oracle {want:?}, rust {got:?}"
            ));
        }
    }

    for f in &failures {
        println!("FAIL {f}");
    }
    for k in &known {
        println!("KNOWN {k}");
    }
    println!(
        "{total} native runs compared, {} failures, {} intentional differences",
        failures.len(),
        known.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}
