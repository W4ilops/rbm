//! `debasm` against the reference: stdout, stderr and exit status on files
//! built by the reference assembler and by `bang`, on crafted files covering
//! every opcode and operand notation, and on damaged files; then the Rust
//! output is assembled again by the reference `basm` and the result compared
//! with the original file.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use bm::{ExternalName, Op, Program, RawInst};

use crate::native::{Out, exec};
use crate::proc::{self, Bounded, Error};
use crate::{case_names, check_upstream};

fn file(entry: u64, insts: &[(u32, u64)], memory: &[u8], externals: &[&[u8]]) -> Vec<u8> {
    let p = Program {
        entry,
        insts: insts
            .iter()
            .map(|&(op, operand)| RawInst { op, operand })
            .collect(),
        memory: memory.to_vec(),
        memory_capacity: memory.len() as u64,
        externals: externals
            .iter()
            .map(|n| ExternalName::new(n).expect("short"))
            .collect(),
    };
    let mut v = Vec::new();
    p.write(&mut v).expect("valid");
    v
}

/// Operands that exercise every notation: integers of both signs, floats
/// (including NaNs of both signs, infinities, zero of both signs, denormals,
/// values that round at the sixth decimal) and pointer-like values.
fn operands() -> Vec<u64> {
    let f = f64::to_bits;
    vec![
        0,
        1,
        42,
        u64::MAX,
        i64::MIN as u64,
        i64::MAX as u64,
        0xdead_beef,
        f(1.5),
        f(-2.5),
        f(f64::NAN),
        f(-f64::NAN),
        f(f64::INFINITY),
        f(f64::NEG_INFINITY),
        f(-0.0),
        f(1e300),
        f(5e-324),
        f(0.0000005),
        f(0.0000015),
        f(123_456_789.123_456_79),
        f(-1e-7),
    ]
}

fn crafted() -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let nop = Op::Nop as u32;
    // Every opcode with every operand; native operands stay below the externals.
    let mut insts = Vec::new();
    for op in Op::ALL {
        let has_operand = op.def().operand.is_some();
        for w in if has_operand { operands() } else { vec![0] } {
            let w = if op == Op::Native { w % 3 } else { w };
            insts.push((op as u32, w));
        }
    }
    let externals: [&[u8]; 3] = [b"write", b"external", b"SDL_Init"];
    for chunk_start in (0..insts.len()).step_by(500) {
        let chunk = &insts[chunk_start..(chunk_start + 500).min(insts.len())];
        out.push((
            format!("all-ops-{chunk_start}"),
            file(0, chunk, b"", &externals),
        ));
    }
    let all_bytes: Vec<u8> = (0..=255).collect();
    out.push((
        "memory-all-bytes".into(),
        file(0, &[(nop, 0)], &all_bytes, &[]),
    ));
    out.push(("memory-empty".into(), file(0, &[(nop, 0)], b"", &[])));
    out.push((
        "memory-quote-backslash".into(),
        file(0, &[(nop, 0)], b"a\"b\\c\n\x7f ~", &[]),
    ));
    let three = [(nop, 0), (Op::Halt as u32, 0), (nop, 0)];
    for entry in [0, 1, 2, 3, 4, 1 << 40] {
        out.push((format!("entry-{entry}"), file(entry, &three, b"x", &[])));
    }
    out.push(("no-instructions".into(), file(0, &[], b"", &[])));
    out.push(("no-instructions-entry-1".into(), file(1, &[], b"", &[])));
    let long = vec![b'n'; 255];
    out.push((
        "odd-externals".into(),
        file(
            0,
            &[
                (Op::Native as u32, 0),
                (Op::Native as u32, 1),
                (Op::Native as u32, 2),
            ],
            b"",
            &[b"\xff\xfe x", &long, b"a b"],
        ),
    ));
    out.push((
        "duplicate-externals".into(),
        file(0, &[(Op::Native as u32, 1)], b"", &[b"w", b"w"]),
    ));
    let valid = file(
        0,
        &[(Op::Push as u32, 7), (Op::Halt as u32, 0)],
        b"hi",
        &[b"write"],
    );
    for n in (0..valid.len()).step_by(3).chain([valid.len() - 1]) {
        out.push((format!("truncated-{n}"), valid[..n].to_vec()));
    }
    for (i, name) in [(0, "bad-magic"), (4, "bad-version")] {
        let mut v = valid.clone();
        v[i] ^= 0xff;
        out.push((name.into(), v));
    }
    out.push(("junk".into(), vec![1, 2, 3]));
    out
}

/// Memory images holding `"` or `\`: the port prints them as `\x22` and `\x5c`
/// where the reference prints the raw byte, which cannot be read back. The
/// two outputs must differ, on the memory line only, and the port's line is
/// compared with one built here from the bytes.
fn escaped_memory() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("memory-all-bytes", (0..=255).collect()),
        ("memory-quote-backslash", b"a\"b\\c\n\x7f ~".to_vec()),
        ("memory-semicolon", b"a;b;;\"c".to_vec()),
    ]
}

fn memory_line(memory: &[u8]) -> Vec<u8> {
    let mut line = b"%const MEMORY = \"".to_vec();
    for &b in memory {
        if (32..127).contains(&b) && !matches!(b, b'"' | b'\\' | b';') {
            line.push(b);
        } else {
            line.extend_from_slice(format!("\\x{b:02x}").as_bytes());
        }
    }
    line.push(b'"');
    line
}

/// Cases where the reference aborts on an assertion and the port reports an
/// error.
fn aborting() -> Vec<(String, Vec<u8>)> {
    vec![
        (
            "native-id-out-of-range".into(),
            file(0, &[(Op::Native as u32, 1)], b"", &[b"write"]),
        ),
        (
            "native-id-huge".into(),
            file(0, &[(Op::Native as u32, u64::MAX)], b"", &[]),
        ),
        ("unknown-opcode".into(), file(0, &[(64, 0)], b"", &[])),
        (
            "unknown-opcode-after-valid".into(),
            file(0, &[(Op::Nop as u32, 0), (999, 5)], b"", &[]),
        ),
    ]
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let rust_dir = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .ok_or("no exe dir")?
        .to_path_buf();
    let rust = rust_dir.join("debasm");
    if !rust.exists() {
        return Err(
            "debasm not found next to difftest; run `cargo build --workspace` first".into(),
        );
    }
    let reference = oracle.join("plain/debasm");
    let dir: PathBuf = oracle.join("tmp-debasm");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let mut inputs: Vec<(String, Vec<u8>)> = Vec::new();
    let basm_dir = up.join("basm");
    for name in case_names(&basm_dir.join("test/cases"))? {
        let out = dir.join(format!("{name}.bm"));
        let ok = Command::new(oracle.join("plain/basm"))
            .current_dir(&basm_dir)
            .args(["-I", "lib", "-o"])
            .arg(&out)
            .arg(format!("test/cases/{name}.basm"))
            .run_bounded(None, proc::TOOL)?
            .status
            .success();
        if !ok {
            return Err(format!("oracle basm failed on {name}").into());
        }
        inputs.push((
            format!("basm case {name}"),
            fs::read(&out).map_err(|e| e.to_string())?,
        ));
    }
    let assembled = inputs.len();
    for example in ["gol", "hello", "ptr", "rule110", "while"] {
        let out = dir.join(format!("{example}-bang.bm"));
        let ok = Command::new(oracle.join("plain/bang"))
            .current_dir(up.join("bang"))
            .args(["build", "-o"])
            .arg(&out)
            .arg(format!("examples/{example}.bang"))
            .run_bounded(None, proc::TOOL)?
            .status
            .success();
        if !ok {
            return Err(format!("oracle bang failed on {example}").into());
        }
        inputs.push((
            format!("bang example {example}"),
            fs::read(&out).map_err(|e| e.to_string())?,
        ));
    }
    inputs.extend(crafted());

    let (mut total, mut failures, mut round_trips, mut round_trip_diffs) =
        (0, Vec::new(), 0, Vec::new());
    let mut compare = |label: &str,
                       args: &[&Path],
                       known: bool,
                       failures: &mut Vec<String>|
     -> Result<Out, Error> {
        total += 1;
        let want = exec(&reference, args, None)?;
        let got = exec(&rust, args, None)?;
        if (want == got) == known {
            failures.push(format!("{label}\n  oracle: {want:?}\n  rust:   {got:?}"));
        }
        Ok(got)
    };
    for (i, (label, bytes)) in inputs.iter().enumerate() {
        let path = dir.join(format!("input-{i}.bm"));
        fs::write(&path, bytes).map_err(|e| e.to_string())?;
        let named = escaped_memory().into_iter().find(|(n, _)| n == label);
        let got = compare(label, &[&path], named.is_some(), &mut failures)?;
        if let Some((_, memory)) = named {
            // The intentional difference must stay observable, and be only that.
            let want = exec(&reference, &[&path], None)?;
            let (mut a, mut b) = (
                want.stdout.split(|&c| c == b'\n'),
                got.stdout.split(|&c| c == b'\n'),
            );
            let (ra, rb) = (a.next(), b.next());
            if rb != Some(memory_line(&memory).as_slice()) || ra == rb || !a.eq(b) {
                failures.push(format!("{label}: not exactly the escaped memory line"));
            }
        }
        // Round trip: assemble the port's text with the reference assembler.
        if got.status == Some(0) && i < assembled + 5 {
            let text = dir.join(format!("input-{i}.basm"));
            let back = dir.join(format!("input-{i}-back.bm"));
            fs::write(&text, &got.stdout).map_err(|e| e.to_string())?;
            let r = Command::new(oracle.join("plain/basm"))
                .current_dir(&basm_dir)
                .args(["-I", "lib", "-o"])
                .arg(&back)
                .arg(&text)
                .run_bounded(None, proc::TOOL)?;
            round_trips += 1;
            if !r.status.success() || fs::read(&back).ok().as_ref() != Some(bytes) {
                round_trip_diffs.push(format!(
                    "{label}: {}",
                    if r.status.success() {
                        "assembled to a different file".to_owned()
                    } else {
                        String::from_utf8_lossy(&r.stderr)
                            .lines()
                            .next()
                            .unwrap_or("")
                            .to_owned()
                    }
                ));
            }
        }
    }
    for (label, bytes) in aborting() {
        let path = dir.join(format!("abort-{label}.bm"));
        fs::write(&path, bytes).map_err(|e| e.to_string())?;
        compare(
            &format!("{label} (reference aborts)"),
            &[&path],
            true,
            &mut failures,
        )?;
    }
    let missing = dir.join("does-not-exist.bm");
    compare("missing file", &[&missing], false, &mut failures)?;
    compare("directory", &[&dir], false, &mut failures)?;
    compare("no arguments", &[], false, &mut failures)?;
    let first = dir.join("input-0.bm");
    compare("extra arguments", &[&first, &first], false, &mut failures)?;

    for f in &failures {
        println!("FAIL {f}");
    }
    for d in &round_trip_diffs {
        println!("ROUNDTRIP {d}");
    }
    println!(
        "{total} debasm runs compared ({assembled} assembler cases, 5 bang examples, the rest crafted or damaged), {} failures; {round_trips} files re-assembled by the reference, {} not identical",
        failures.len(),
        round_trip_diffs.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}
