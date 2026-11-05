//! The whole toolchain on upstream's programs: each case is assembled by the
//! reference and by the Rust `basm` (bytes must be identical), and each result
//! is run on the reference and the Rust machine, as `bmr` against the
//! recorded expected output and as `bme` (stdout, stderr, status). The Rust
//! output also goes through `debasm` and back through `basm`.

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::proc::{self, Bounded, Captured, Error};
use crate::{case_names, check_upstream};

fn exec(bin: &Path, cwd: &Path, args: &[&str]) -> Result<Captured, Error> {
    let name = bin.file_name().unwrap().to_owned();
    Command::new(bin)
        .arg0(name)
        .args(args)
        .current_dir(cwd)
        .run_bounded(None, proc::TOOL)
}

type Summary = (Option<i32>, Vec<u8>, Vec<u8>);

fn summary(c: &Captured) -> Summary {
    (c.status.code(), c.stdout.clone(), c.stderr.clone())
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let rust: PathBuf = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .unwrap()
        .to_owned();
    for t in ["basm", "bme", "bmr", "debasm"] {
        if !rust.join(t).exists() {
            return Err(format!(
                "{t} not found in {}; run `cargo build --workspace` first",
                rust.display()
            )
            .into());
        }
    }
    let c = oracle.join("plain");
    let dir = oracle.join("tmp-e2e");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let basm_dir = up.join("basm");
    let lib_dir = basm_dir.join("lib");
    let lib = lib_dir.to_str().unwrap();

    let mut failures = Vec::new();
    let own_lib = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/basm/lib");
    for f in ["std.hasm", "sdl.hasm"] {
        if fs::read(lib_dir.join(f)).map_err(|e| e.to_string())?
            != fs::read(own_lib.join(f)).map_err(|e| e.to_string())?
        {
            failures.push(format!("{f} is not a verbatim copy of upstream's"));
        }
    }
    let (mut runs, mut bytes_equal, mut round_trips, mut exact_round_trips) = (0, 0, 0, 0);
    let mut notes = Vec::new();
    let mut escaped_memory: Vec<String> = Vec::new();
    let mut c_round_trips = 0;
    let mut reference_limits = 0;
    let mut programs: Vec<(String, PathBuf, bool)> = Vec::new();
    for name in case_names(&basm_dir.join("test/cases"))? {
        programs.push((
            name.clone(),
            basm_dir.join(format!("test/cases/{name}.basm")),
            true,
        ));
    }
    // The example reads `./assets/tsodinW.raw`; give it a working directory that has it.
    let work = dir.join("example-work");
    fs::create_dir_all(work.join("assets")).map_err(|e| e.to_string())?;
    fs::copy(
        basm_dir.join("examples/tsodinW.raw"),
        work.join("assets/tsodinW.raw"),
    )
    .map_err(|e| e.to_string())?;
    programs.push((
        "example-sdl".into(),
        basm_dir.join("examples/sdl.basm"),
        false,
    ));

    for (name, src, executable) in &programs {
        let src = src.to_str().unwrap();
        let (cb, rb) = (
            dir.join(format!("{name}.c.bm")),
            dir.join(format!("{name}.r.bm")),
        );
        let (cbs, rbs) = (cb.to_str().unwrap(), rb.to_str().unwrap());
        let cwd = if *executable { &basm_dir } else { &work };
        let a = exec(&c.join("basm"), cwd, &["-I", lib, "-o", cbs, src])?;
        let b = exec(&rust.join("basm"), cwd, &["-I", lib, "-o", rbs, src])?;
        if !(a.status.success() && b.status.success()) {
            failures.push(format!(
                "{name}: assembling failed: C {:?}, Rust {:?}",
                a.status.code(),
                b.status.code()
            ));
            continue;
        }
        if fs::read(&cb).map_err(|e| e.to_string())? == fs::read(&rb).map_err(|e| e.to_string())? {
            bytes_equal += 1;
        } else {
            failures.push(format!(
                "{name}: C and Rust assemblers produced different bytes"
            ));
        }

        if *executable {
            let expected = basm_dir.join(format!("test/outputs/{name}.expected.out"));
            let expected = expected.to_str().unwrap();
            let mut seen: Vec<(String, Summary, Summary)> = Vec::new();
            for (asm_by, file) in [("C", cbs), ("Rust", rbs)] {
                for (run_by, build) in [("C", &c), ("Rust", &rust)] {
                    let tag = format!("{asm_by} basm -> {run_by} emulator");
                    let r = exec(&build.join("bmr"), &dir, &["-p", file, "-eo", expected])?;
                    let e = exec(&build.join("bme"), &dir, &[file])?;
                    runs += 2;
                    if r.status.code() != Some(0) {
                        failures.push(format!(
                            "{name}: {tag}: bmr status {:?} {:?}",
                            r.status.code(),
                            String::from_utf8_lossy(&r.stderr)
                        ));
                    }
                    seen.push((tag, summary(&r), summary(&e)));
                }
            }
            for s in &seen[1..] {
                if s.1 != seen[0].1 || s.2 != seen[0].2 {
                    failures.push(format!("{name}: {} differs from {}", s.0, seen[0].0));
                }
            }
        }

        let text = exec(&rust.join("debasm"), &dir, &[rbs])?;
        let ctext = exec(&c.join("debasm"), &dir, &[cbs])?;
        if text.stdout != ctext.stdout {
            // The one intentional difference: quote and backslash bytes in
            // the memory image are printed as `\x22` and `\x5c`. Everything
            // else, line for line, must be identical.
            let (a, b) = (
                String::from_utf8_lossy(&text.stdout).into_owned(),
                String::from_utf8_lossy(&ctext.stdout).into_owned(),
            );
            let memory = |l: &&str| l.starts_with("%const MEMORY = \"");
            let same_elsewhere = a
                .lines()
                .filter(|l| !memory(l))
                .eq(b.lines().filter(|l| !memory(l)));
            let escaped = a
                .lines()
                .filter(memory)
                .any(|l| l.contains("\\x22") || l.contains("\\x5c") || l.contains("\\x3b"));
            if same_elsewhere && escaped {
                escaped_memory.push(name.clone());
            } else {
                failures.push(format!(
                    "{name}: Rust and C debasm text differ beyond the escaped memory line"
                ));
            }
        }
        let rt = dir.join(format!("{name}.rt.basm"));
        fs::write(&rt, &text.stdout).map_err(|e| e.to_string())?;
        let rtb = dir.join(format!("{name}.rt.bm"));
        let back = exec(
            &rust.join("basm"),
            &dir,
            &["-o", rtb.to_str().unwrap(), rt.to_str().unwrap()],
        )?;
        if !back.status.success() {
            let theirs = exec(
                &c.join("basm"),
                &dir,
                &["-o", rtb.to_str().unwrap(), rt.to_str().unwrap()],
            )?;
            if theirs.status.code() == back.status.code() && theirs.stderr == back.stderr {
                notes.push(format!("{name}: debasm text does not assemble, with the identical diagnostic from the reference basm: {}", String::from_utf8_lossy(&back.stderr).trim_end()));
                reference_limits += 1;
                continue;
            }
            failures.push(format!(
                "{name}: debasm output does not assemble: {}",
                String::from_utf8_lossy(&back.stderr)
            ));
            continue;
        }
        round_trips += 1;
        // The corrected text must also be read by the original assembler.
        let ctb = dir.join(format!("{name}.rt.c.bm"));
        let theirs = exec(
            &c.join("basm"),
            &dir,
            &["-o", ctb.to_str().unwrap(), rt.to_str().unwrap()],
        )?;
        if !theirs.status.success() || fs::read(&ctb).ok() != fs::read(&rb).ok() {
            failures.push(format!(
                "{name}: the reference assembler does not reproduce the program from debasm text: {}",
                String::from_utf8_lossy(&theirs.stderr)
            ));
        } else {
            c_round_trips += 1;
        }
        if fs::read(&rtb).map_err(|e| e.to_string())? == fs::read(&rb).map_err(|e| e.to_string())? {
            exact_round_trips += 1;
        } else {
            notes.push(format!("{name}: round trip assembles but the bytes differ"));
        }
    }

    // The corrected output of the SDL example must stay a visible, named class.
    if !escaped_memory.iter().any(|n| n == "example-sdl") {
        failures.push("example-sdl: the escaped-memory difference is no longer observable".into());
    }
    notes.push(format!(
        "debasm text differs only by the escaped memory line (intentional): {}",
        escaped_memory.join(", ")
    ));
    for n in &notes {
        println!("NOTE {n}");
    }
    for f in &failures {
        println!("FAIL {f}");
    }
    println!(
        "{} programs: {bytes_equal} byte-identical across C and Rust assemblers; {runs} runs (bmr against expected output, bme) over the four assembler x emulator pairings, all pairings identical per program; {round_trips} Rust basm -> debasm -> basm trips assemble, {exact_round_trips} byte-identical, {c_round_trips} also reproduced by the C assembler, {reference_limits} not assemblable by the reference either; {} failures",
        programs.len(),
        failures.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}
