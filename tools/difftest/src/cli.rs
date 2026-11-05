//! `bme` and `bmr`: Rust binaries against the oracle binaries, comparing
//! stdout, stderr (byte for byte) and exit status. `argv[0]` is the same
//! string for both so usage text compares equal.

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use bm::{Op, Program, RawInst};

use crate::proc::{self, Bounded, Error};
use crate::{case_names, check_upstream};

struct Outcome {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    status: Option<i32>,
}

/// Runs `bin` with `args` under the tool deadline. A negative `-l` means no
/// step limit, so a runaway program must be killed rather than waited for.
fn exec(bin: &Path, name: &str, args: &[&str], cwd: &Path) -> Result<Outcome, Error> {
    let out = Command::new(bin)
        .arg0(name)
        .args(args)
        .current_dir(cwd)
        .run_bounded(None, proc::TOOL)?;
    Ok(Outcome {
        stdout: out.stdout,
        stderr: out.stderr,
        status: out.status.code(),
    })
}

fn describe(o: &Outcome) -> String {
    format!(
        "status {:?}\n    stdout {:?}\n    stderr {:?}",
        o.status,
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

pub(crate) fn program(insts: &[(Op, u64)], memory: &[u8], externals: &[&[u8]]) -> Vec<u8> {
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
            .map(|n| bm::ExternalName::new(n).expect("short"))
            .collect(),
    };
    let mut v = Vec::new();
    p.write(&mut v).expect("valid");
    v
}

struct Compare<'a> {
    oracle: &'a Path,
    rust: &'a Path,
    cwd: &'a Path,
    total: usize,
    failures: Vec<String>,
    known: Vec<String>,
}

impl Compare<'_> {
    /// Runs `tool` (`bme` or `bmr`) in both builds. `known` names an intentional
    /// difference: the outputs must then differ and are listed in the report.
    fn case(&mut self, tool: &str, args: &[&str], known: Option<&str>) -> Result<(), Error> {
        self.total += 1;
        let want = exec(
            &self.oracle.join(format!("plain/{tool}")),
            tool,
            args,
            self.cwd,
        )?;
        let got = exec(&self.rust.join(tool), tool, args, self.cwd)?;
        let same =
            want.stdout == got.stdout && want.stderr == got.stderr && want.status == got.status;
        let label = format!("{tool} {}", args.join(" "));
        match (same, known) {
            (true, None) => {}
            (false, Some(why)) => self.known.push(format!(
                "{label}: {why}\n  oracle: {}\n  rust:   {}",
                describe(&want),
                describe(&got)
            )),
            (false, None) => self.failures.push(format!(
                "{label}\n  oracle: {}\n  rust:   {}",
                describe(&want),
                describe(&got)
            )),
            (true, Some(why)) => self.failures.push(format!(
                "{label}: expected a difference ({why}) but outputs match"
            )),
        }
        Ok(())
    }
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let rust_dir = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .ok_or("no exe dir")?
        .to_path_buf();
    for tool in ["bme", "bmr"] {
        if !rust_dir.join(tool).exists() {
            return Err(format!(
                "{tool} not found in {}; run `cargo build --workspace` with the same profile first",
                rust_dir.display()
            )
            .into());
        }
    }
    let dir: PathBuf = oracle.join("tmp-cli");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    // The oracle assembles upstream's cases; both runners execute the result.
    let basm_dir = up.join("basm");
    let names = case_names(&basm_dir.join("test/cases"))?;
    for name in &names {
        let status = Command::new(oracle.join("plain/basm"))
            .current_dir(&basm_dir)
            .args(["-I", "lib", "-o"])
            .arg(dir.join(format!("{name}.bm")))
            .arg(format!("test/cases/{name}.basm"))
            .run_bounded(None, proc::TOOL)?
            .status;
        if !status.success() {
            return Err(format!("oracle basm failed on {name}").into());
        }
        fs::copy(
            basm_dir.join(format!("test/outputs/{name}.expected.out")),
            dir.join(format!("{name}.expected")),
        )
        .map_err(|e| e.to_string())?;
    }

    let mut files: Vec<(&str, Vec<u8>)> = Vec::new();
    let hi = b"hi\n";
    files.push((
        "div0.bm",
        program(&[(Op::Push, 1), (Op::Push, 0), (Op::DivU, 0)], &[], &[]),
    ));
    files.push(("underflow.bm", program(&[(Op::Drop, 0)], &[], &[])));
    files.push((
        "overflow.bm",
        program(&[(Op::Push, 1), (Op::Jmp, 0)], &[], &[]),
    ));
    files.push(("falloff.bm", program(&[(Op::Nop, 0)], &[], &[])));
    files.push(("wildjump.bm", program(&[(Op::Jmp, 99)], &[], &[])));
    files.push((
        "badmem.bm",
        program(&[(Op::Push, 640_000), (Op::Read8U, 0)], &[], &[]),
    ));
    files.push(("illegal.bm", {
        let mut v = program(&[(Op::Nop, 0)], &[], &[]);
        v[46..50].copy_from_slice(&99u32.to_le_bytes());
        v
    }));
    files.push(("loop.bm", program(&[(Op::Nop, 0), (Op::Jmp, 0)], &[], &[])));
    files.push(("unknown_ext.bm", program(&[(Op::Halt, 0)], &[], &[b"nope"])));
    files.push(("junk.bm", vec![1, 2, 3]));
    files.push((
        "hello_ext.bm",
        program(
            &[(Op::Push, 0), (Op::Push, 3), (Op::Native, 0), (Op::Halt, 0)],
            hi,
            &[b"write"],
        ),
    ));
    files.push((
        "write_to_end.bm",
        program(
            &[
                (Op::Push, 639_990),
                (Op::Push, 10),
                (Op::Native, 0),
                (Op::Halt, 0),
            ],
            &[],
            &[b"write"],
        ),
    ));
    files.push((
        "extra_native.bm",
        program(
            &[(Op::Push, 0), (Op::Push, 3), (Op::Native, 0), (Op::Halt, 0)],
            hi,
            &[],
        ),
    ));
    files.push((
        "external.bm",
        program(
            &[(Op::Push, 5), (Op::Native, 0), (Op::Drop, 0), (Op::Halt, 0)],
            hi,
            &[b"external"],
        ),
    ));
    files.push((
        "external_bad.bm",
        program(
            &[(Op::Push, 640_000), (Op::Native, 0), (Op::Halt, 0)],
            hi,
            &[b"external"],
        ),
    ));
    files.push((
        "native_underflow.bm",
        program(&[(Op::Native, 0)], hi, &[b"write"]),
    ));
    for (name, bytes) in &files {
        fs::write(dir.join(name), bytes).map_err(|e| e.to_string())?;
    }
    fs::write(dir.join("same.txt"), "hi\n").map_err(|e| e.to_string())?;
    fs::write(dir.join("differs.txt"), "ho\n").map_err(|e| e.to_string())?;
    fs::write(dir.join("longer.txt"), "hi\nmore\n").map_err(|e| e.to_string())?;
    fs::write(dir.join("shorter.txt"), "h").map_err(|e| e.to_string())?;
    fs::write(dir.join("nonl.txt"), "hi").map_err(|e| e.to_string())?;
    fs::write(dir.join("empty.txt"), "").map_err(|e| e.to_string())?;

    let mut c = Compare {
        oracle,
        rust: &rust_dir,
        cwd: &dir,
        total: 0,
        failures: vec![],
        known: vec![],
    };

    for name in &names {
        let bm = format!("{name}.bm");
        let exp = format!("{name}.expected");
        c.case("bme", &[&bm], None)?;
        c.case("bmr", &["-p", &bm, "-eo", &exp], None)?;
        // `-ao`: the saved bytes must be identical.
        let mut saved = Vec::new();
        for (build, out) in [
            (oracle.join("plain"), "ao_oracle.txt"),
            (rust_dir.clone(), "ao_rust.txt"),
        ] {
            let o = exec(&build.join("bmr"), "bmr", &["-p", &bm, "-ao", out], &dir)?;
            if o.status != Some(0) {
                c.failures
                    .push(format!("bmr -p {bm} -ao: {}", describe(&o)));
            }
            saved.push(fs::read(dir.join(out)).map_err(|e| format!("{out}: {e}"))?);
        }
        c.total += 1;
        if saved[0] != saved[1] {
            c.failures
                .push(format!("bmr -p {bm} -ao: saved bytes differ"));
        }
    }

    let flag_cases: &[&[&str]] = &[
        &[],
        &["-h"],
        &["-h", "-l"],
        &["-l"],
        &["-n"],
        &["-l", "5"],
        &["a.bm", "b.bm"],
        &["hello.bm", "hello.bm"],
        &["missing.bm"],
        &["junk.bm"],
        &["."],
        &["-x"],
        &["-l", "0", "hello.bm"],
        &["-l", "1", "hello.bm"],
        &["-l", "7", "loop.bm"],
        &["-l", "-1", "hello.bm"],
        &["-l", "abc", "hello.bm"],
        &["-l", "  3x", "loop.bm"],
        &["-l", "4294967297", "loop.bm"],
        &["-l", "2147483648", "hello.bm"],
        &["hello.bm", "-l", "0"],
        &["-l", "1", "-l", "2", "loop.bm"],
        &["div0.bm"],
        &["underflow.bm"],
        &["overflow.bm"],
        &["falloff.bm"],
        &["wildjump.bm"],
        &["badmem.bm"],
        &["illegal.bm"],
        &["unknown_ext.bm"],
        &["hello_ext.bm"],
        &["write_to_end.bm"],
        &["native_underflow.bm"],
        &["external.bm"],
        &["external_bad.bm"],
        &["-l", "3", "hello_ext.bm"],
    ];
    for args in flag_cases {
        c.case("bme", args, None)?;
    }
    c.case("bme", &["extra_native.bm"], Some("native id equal to the native count is ERR_ILLEGAL_OPERAND here; upstream indexes an empty slot"))?;

    let bmr_cases: &[&[&str]] = &[
        &[],
        &["-p"],
        &["-ao"],
        &["-eo"],
        &["-x"],
        &["stray"],
        &["-p", "hello_ext.bm"],
        &["-ao", "x.txt"],
        &["-p", "missing.bm", "-ao", "x.txt"],
        &["-p", "junk.bm", "-eo", "same.txt"],
        &["-p", "hello_ext.bm", "-eo", "same.txt"],
        &["-p", "hello_ext.bm", "-eo", "differs.txt"],
        &["-p", "hello_ext.bm", "-eo", "longer.txt"],
        &["-p", "hello_ext.bm", "-eo", "shorter.txt"],
        &["-p", "hello_ext.bm", "-eo", "nonl.txt"],
        &["-p", "hello_ext.bm", "-eo", "empty.txt"],
        &["-p", "hello_ext.bm", "-eo", "nofile.txt"],
        &["-p", "hello_ext.bm", "-p", "div0.bm", "-eo", "same.txt"],
        &["-p", "div0.bm", "-eo", "same.txt"],
        &["-p", "underflow.bm", "-ao", "x.txt"],
        &["-p", "falloff.bm", "-ao", "x.txt"],
        &["-p", "illegal.bm", "-ao", "x.txt"],
        &["-p", "unknown_ext.bm", "-ao", "x.txt"],
        &["-p", "extra_native.bm", "-eo", "same.txt"],
        &["-p", "write_to_end.bm", "-ao", "x.txt"],
        &["-p", "native_underflow.bm", "-ao", "x.txt"],
        &["-p", "external.bm", "-ao", "x.txt"],
        &["-p", "external_bad.bm", "-ao", "x.txt"],
        &["-p", "hello_ext.bm", "-ao", "x.txt", "-eo", "same.txt"],
    ];
    for args in bmr_cases {
        c.case("bmr", args, None)?;
    }
    c.case(
        "bmr",
        &["-p", "hello_ext.bm", "-ao", "/nonexistent-dir/x.txt"],
        Some("upstream formats a FILE* with %s here; this port prints the path"),
    )?;

    for f in &c.failures {
        println!("FAIL {f}");
    }
    for k in &c.known {
        println!("KNOWN {k}");
    }
    println!(
        "{} CLI invocations compared, {} failures, {} intentional differences",
        c.total,
        c.failures.len(),
        c.known.len()
    );
    check_upstream(up, oracle)?;
    Ok(c.failures.is_empty())
}
