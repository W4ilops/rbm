//! `.bm` file layer: round trips of oracle-produced files and agreement with
//! the reference loader on accepted/rejected inputs and error text.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use bm::format::{HEADER_SIZE, INST_SIZE, MAGIC};
use bm::{ExternalName, Program, RawInst};

use crate::proc::{self, Bounded, Error};
use crate::{case_names, check_upstream};

fn header(version: u16, fields: [u64; 5]) -> Vec<u8> {
    let mut h = MAGIC.to_le_bytes().to_vec();
    h.extend(version.to_le_bytes());
    for f in fields {
        h.extend(f.to_le_bytes());
    }
    h
}

fn small_program() -> Vec<u8> {
    let p = Program {
        entry: 1,
        insts: vec![
            RawInst { op: 1, operand: 7 },
            RawInst { op: 22, operand: 0 },
        ],
        memory: b"Hello\n".to_vec(),
        memory_capacity: 6,
        externals: vec![ExternalName::new(b"write").expect("short name")],
    };
    let mut v = Vec::new();
    p.write(&mut v).expect("valid program");
    v
}

/// (label, bytes) for inputs the reference loader must accept or reject.
fn synthetic_inputs(hello: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = Vec::new();
    let small = small_program();
    for len in 0..small.len() {
        v.push((format!("small-prefix-{len}"), small[..len].to_vec()));
    }
    let program_end = HEADER_SIZE + 297 * INST_SIZE;
    for len in [
        HEADER_SIZE - 1,
        HEADER_SIZE,
        HEADER_SIZE + 1,
        program_end - 1,
        program_end,
        program_end + 42,
        program_end + 43,
        program_end + 43 + 255,
        hello.len() - 1,
    ] {
        v.push((format!("hello-prefix-{len}"), hello[..len].to_vec()));
    }
    let mut magic = header(7, [0; 5]);
    magic[1] ^= 0x20;
    v.push(("bad-magic".into(), magic));
    for ver in [0, 6, 8, 0xffff] {
        v.push((format!("version-{ver}"), header(ver, [0; 5])));
    }
    for (label, f) in [
        ("program-1024", [1024, 0, 0, 0, 0]),
        ("program-1025", [1025, 0, 0, 0, 0]),
        ("program-huge", [u64::MAX, 0, 0, 0, 0]),
        ("capacity-640000", [0, 0, 0, 640_000, 0]),
        ("capacity-640001", [0, 0, 0, 640_001, 0]),
        ("capacity-huge", [0, 0, 0, u64::MAX, 0]),
        ("size-above-capacity", [0, 0, 11, 10, 0]),
        ("externals-1024", [0, 0, 0, 0, 1024]),
        ("externals-1025", [0, 0, 0, 0, 1025]),
        ("everything-wrong", [5000, 0, 9, 700_000, 5000]),
        ("size-above-capacity-and-externals", [0, 0, 9, 1, 5000]),
    ] {
        let mut bytes = header(7, f);
        // Enough payload for the accepted limit cases to load fully.
        bytes.resize(
            bytes.len()
                + f[0].min(1024) as usize * INST_SIZE
                + f[2].min(640_000) as usize
                + f[4].min(1024) as usize * 256,
            0,
        );
        v.push((label.into(), bytes));
    }
    let mut odd = header(7, [1, 99, 0, 0, 0]);
    odd.extend(200u32.to_le_bytes());
    odd.extend([0xff; 4]);
    odd.extend(7u64.to_le_bytes());
    odd.extend(b"trailing bytes");
    v.push(("entry-opcode-padding-trailing".into(), odd));
    let mut cap = header(7, [0, 0, 2, 100, 0]);
    cap.extend([1, 2]);
    v.push(("capacity-above-size".into(), cap));
    v
}

fn reference_verdict(oracle: &Path, file: &Path) -> Result<(bool, String), Error> {
    // `bdb` loads through `bm_load_program_from_file` and nothing else; `bme`
    // would also reject unresolved native names after loading. With stdin at
    // EOF `bdb` exits 0 right after the banner.
    let out = Command::new(oracle.join("plain/bdb"))
        .arg(file)
        .run_bounded(None, proc::TOOL)?;
    Ok((
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

/// Compares one input; returns a description of any disagreement. On
/// acceptance the stderr of `bdb` is not compared (it warns about natives).
fn compare(oracle: &Path, path: &Path, label: &str) -> Result<Option<String>, Error> {
    let (accepted, stderr) = reference_verdict(oracle, path)?;
    let shown = path.display().to_string();
    let verdict = Program::read_file(path);
    Ok(match (accepted, verdict) {
        (true, Ok(_)) => None,
        (false, Err(e)) => {
            let ours = format!("{}\n", e.display(&shown));
            (ours != stderr).then(|| {
                format!("{label}: stderr differs\n  oracle: {stderr:?}\n  rust:   {ours:?}")
            })
        }
        (true, Err(e)) => Some(format!(
            "{label}: oracle accepts, rust rejects: {}",
            e.display(&shown)
        )),
        (false, Ok(_)) => Some(format!(
            "{label}: oracle rejects ({stderr:?}), rust accepts"
        )),
    })
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let basm_dir = up.join("basm");
    let tmp: PathBuf = oracle.join("tmp-format");
    fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let mut failures = Vec::new();

    // Oracle-produced files: read then write must reproduce the bytes.
    let mut round_trips = 0;
    let mut hello = Vec::new();
    for name in case_names(&basm_dir.join("test/cases"))? {
        let bm_path = tmp.join(format!("{name}.bm"));
        let status = Command::new(oracle.join("plain/basm"))
            .current_dir(&basm_dir)
            .args(["-I", "lib", "-o"])
            .arg(&bm_path)
            .arg(format!("test/cases/{name}.basm"))
            .run_bounded(None, proc::TOOL)?
            .status;
        if !status.success() {
            return Err(format!("oracle basm failed on {name}").into());
        }
        let original = fs::read(&bm_path).map_err(|e| e.to_string())?;
        let program =
            Program::read(&mut &original[..]).map_err(|e| e.display(&name).to_string())?;
        let mut rewritten = Vec::new();
        program.write(&mut rewritten).map_err(|e| e.to_string())?;
        if rewritten != original {
            failures.push(format!("{name}: round trip changed the bytes"));
        }
        if let Some(d) = compare(oracle, &bm_path, &name)? {
            failures.push(d);
        }
        if name == "hello" {
            hello = original;
        }
        round_trips += 1;
    }

    let inputs = synthetic_inputs(&hello);
    let total = inputs.len() + 2;
    for (label, bytes) in &inputs {
        let path = tmp.join(format!("{label}.bm"));
        fs::write(&path, bytes).map_err(|e| e.to_string())?;
        if let Some(d) = compare(oracle, &path, label)? {
            failures.push(d);
        }
    }
    for (label, path) in [
        ("missing-file", tmp.join("does-not-exist.bm")),
        ("directory", tmp.clone()),
    ] {
        if let Some(d) = compare(oracle, &path, label)? {
            failures.push(d);
        }
    }

    for f in &failures {
        println!("FAIL {f}");
    }
    println!(
        "{round_trips} oracle files round-tripped, {total} loader inputs compared, {} disagreements",
        failures.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}
