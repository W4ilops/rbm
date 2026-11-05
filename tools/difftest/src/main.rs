//! Differential test driver against the reference C implementation.
//!
//! The reference is a checkout of upstream at the pinned commit, which this
//! tool never modifies, and the binaries built from it by `oracle.sh`:
//!
//! ```text
//! tools/difftest/oracle.sh UPSTREAM_DIR ORACLE_DIR
//! cargo run --release -p difftest -- baseline --upstream UPSTREAM_DIR --oracle ORACLE_DIR
//! ```
//!
//! `baseline` runs upstream's own assembler test cases (assemble with `basm`,
//! run under `bmr -eo`) through the oracle. `format` compares the Rust `.bm`
//! reader and writer with the reference loader. `vm` compares the VM with the
//! reference on single instructions and seeded multi-instruction programs.
//! `cli` compares `bme` and `bmr` (build the workspace in the same profile
//! first). `debasm` compares the two disassemblers on oracle-built files
//! (assembler cases, Bang examples) and crafted ones, and round-trips the
//! output through the reference assembler. `fuzz` runs seeded random programs
//! (default 10^6) on the sanitized reference and the Rust VM, classifies
//! instructions in undefined territory by name, and minimizes a divergence.
//! `native` builds the C fixtures in `fixtures/native/` against the pinned
//! `bm.h` and runs `bme -n` on them under both builds, with stdout as a pipe,
//! as a file, and as a closed pipe. `--upstream` and `--oracle` default to
//! `$BM_UPSTREAM` and `$BM_ORACLE`; the oracle then defaults to
//! `target/difftest-oracle`. Relative paths are resolved against the current
//! directory.
//!
//! Exit status: 0 all agree, 1 disagreement, 2 setup error, 3 timeout.

mod asm;
mod bang;
mod basmcli;
mod bdb;
mod cli;
mod debasm;
mod e2e;
mod expr;
mod format;
mod fuzz;
mod lex;
mod literals;
mod nasm;
mod native;
mod proc;
mod robust;
mod stmt;
mod vm;

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use proc::{Bounded, Error};

const USAGE: &str = "usage: difftest (baseline | format | vm | cli | native | fuzz | debasm | lex | expr | stmt | asm | basm | e2e | nasm | bang | bdb | robust) [--upstream DIR] [--oracle DIR] [--programs N] [--seed S] [--index I]";
const PIN: &str = "6384b3d7e8364370a9a3eff348cc10ad0c0b51ae";
const BASELINE_FILE: &str = "upstream-baseline.txt";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(Error::Other(msg)) => {
            eprintln!("difftest: {msg}");
            ExitCode::from(2)
        }
        Err(Error::Timeout(msg)) => {
            eprintln!("difftest: TIMEOUT: {msg}");
            ExitCode::from(3)
        }
    }
}

fn run(args: &[String]) -> Result<bool, Error> {
    let [cmd, flags @ ..] = args else {
        return Err(USAGE.to_owned().into());
    };
    let mut upstream = std::env::var_os("BM_UPSTREAM").map(PathBuf::from);
    let mut oracle = std::env::var_os("BM_ORACLE").map(PathBuf::from);
    let mut fuzz_args = fuzz::Args::default();
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        let slot = match flag.as_str() {
            "--upstream" => &mut upstream,
            "--oracle" => &mut oracle,
            "--programs" | "--seed" | "--index" => {
                let v = flags.next().ok_or(USAGE.to_owned())?;
                let n = match v.strip_prefix("0x") {
                    Some(h) => u64::from_str_radix(h, 16),
                    None => v.parse(),
                }
                .map_err(|_| USAGE.to_owned())?;
                match flag.as_str() {
                    "--programs" => fuzz_args.programs = n,
                    "--seed" => fuzz_args.seed = n,
                    _ => fuzz_args.index = Some(n),
                }
                continue;
            }
            _ => return Err(USAGE.to_owned().into()),
        };
        *slot = Some(flags.next().ok_or(USAGE.to_owned())?.into());
    }
    if cmd == "robust" {
        // Needs neither the reference sources nor its binaries.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        return robust::run(&root, &fuzz_args);
    }
    let upstream =
        upstream.ok_or("no upstream checkout: pass --upstream DIR or set BM_UPSTREAM")?;
    let up = upstream
        .canonicalize()
        .map_err(|e| format!("{}: {e}", upstream.display()))?;
    let oracle = oracle.unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/difftest-oracle")
    });
    fs::create_dir_all(&oracle).map_err(|e| format!("{}: {e}", oracle.display()))?;
    // Absolute: the tools run with other working directories.
    let oracle = oracle
        .canonicalize()
        .map_err(|e| format!("{}: {e}", oracle.display()))?;
    Ok(match cmd.as_str() {
        "baseline" => baseline(&up, &oracle)?,
        "format" => format::run(&up, &oracle)?,
        "vm" => vm::run(&up, &oracle)?,
        "cli" => cli::run(&up, &oracle)?,
        "native" => native::run(&up, &oracle)?,
        "debasm" => debasm::run(&up, &oracle)?,
        "lex" => lex::run(&up, &oracle)?,
        "expr" => expr::run(&up, &oracle)?,
        "stmt" => stmt::run(&up, &oracle)?,
        "asm" => asm::run(&up, &oracle)?,
        "basm" => basmcli::run(&up, &oracle)?,
        "e2e" => e2e::run(&up, &oracle)?,
        "nasm" => nasm::run(&up, &oracle)?,
        "bang" => bang::run(&up, &oracle)?,
        "bdb" => bdb::run(&up, &oracle)?,
        "fuzz" => fuzz::run(&up, &oracle, &fuzz_args)?,
        _ => return Err(USAGE.to_owned().into()),
    })
}

fn git(up: &Path, args: &[&str]) -> Result<String, Error> {
    let out = Command::new("git")
        .arg("-C")
        .arg(up)
        .args(args)
        .run_bounded(None, proc::TOOL)?;
    if !out.status.success() {
        return Err(format!("git {args:?} failed").into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Every file under `dir` except `.git`, tracked, untracked or ignored, as
/// sorted `path<TAB>size<TAB>hash` lines.
fn snapshot(dir: &Path) -> Result<Vec<String>, String> {
    fn walk(dir: &Path, rel: &Path, out: &mut Vec<String>) -> Result<(), String> {
        let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            if rel.as_os_str().is_empty() && name == ".git" {
                continue;
            }
            let (path, rel) = (entry.path(), rel.join(&name));
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                walk(&path, &rel, out)?;
            } else {
                let bytes = if kind.is_symlink() {
                    fs::read_link(&path).map(|t| t.to_string_lossy().into_owned().into_bytes())
                } else {
                    fs::read(&path)
                }
                .map_err(|e| format!("{}: {e}", path.display()))?;
                let mut h = DefaultHasher::new();
                bytes.hash(&mut h);
                out.push(format!(
                    "{}\t{}\t{:016x}",
                    rel.display(),
                    bytes.len(),
                    h.finish()
                ));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, Path::new(""), &mut out)?;
    out.sort();
    Ok(out)
}

/// The oracle is only meaningful for the pinned commit with no local edits.
/// Besides the commit and `git status`, the content of every file, ignored
/// build outputs included, is compared with a baseline recorded in the oracle
/// directory the first time the tool runs (nothing in `upstream` is touched).
pub(crate) fn check_upstream(up: &Path, oracle: &Path) -> Result<(), Error> {
    let head = git(up, &["rev-parse", "HEAD"])?;
    if head != PIN {
        return Err(format!("upstream is at {head}, expected {PIN}").into());
    }
    if !git(up, &["status", "--porcelain"])?.is_empty() {
        return Err("upstream working tree is modified".to_owned().into());
    }
    let now = snapshot(up)?;
    let file = oracle.join(BASELINE_FILE);
    match fs::read_to_string(&file) {
        Ok(text) => {
            let was: Vec<&str> = text.lines().collect();
            let changed: Vec<String> = diff_snapshots(&was, &now);
            if !changed.is_empty() {
                return Err(format!(
                    "upstream differs from the baseline in {}: {} ({} files)",
                    file.display(),
                    changed
                        .iter()
                        .take(8)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", "),
                    changed.len()
                )
                .into());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::write(&file, now.join("\n") + "\n")
                .map_err(|e| format!("{}: {e}", file.display()))?;
        }
        Err(e) => return Err(format!("{}: {e}", file.display()).into()),
    }
    Ok(())
}

/// Paths added, removed or changed between two snapshots.
fn diff_snapshots(was: &[&str], now: &[String]) -> Vec<String> {
    let key = |l: &str| l.split('\t').next().unwrap_or("").to_owned();
    let old: std::collections::HashMap<String, &str> = was.iter().map(|l| (key(l), *l)).collect();
    let new: std::collections::HashMap<String, &str> =
        now.iter().map(|l| (key(l), l.as_str())).collect();
    let mut paths: Vec<String> = old
        .keys()
        .chain(new.keys())
        .filter(|k| old.get(*k) != new.get(*k))
        .cloned()
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// Names (without extension) of the `.basm` files in `dir`, sorted.
/// `.basm.ignored` files are skipped, as upstream's test runner does.
pub(crate) fn case_names(dir: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let name = entry.map_err(|e| e.to_string())?.file_name();
        if let Some(stem) = name.to_string_lossy().strip_suffix(".basm") {
            names.push(stem.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

fn baseline(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let basm_dir = up.join("basm");
    let tmp = oracle.join("tmp-baseline");
    fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;

    let mut failed = 0;
    let names = case_names(&basm_dir.join("test/cases"))?;
    for name in &names {
        let bm = tmp.join(format!("{name}.bm"));
        let assembled = Command::new(oracle.join("plain/basm"))
            .current_dir(&basm_dir)
            .args(["-I", "lib", "-o"])
            .arg(&bm)
            .arg(format!("test/cases/{name}.basm"))
            .run_bounded(None, proc::TOOL)?;
        let ok = assembled.status.success()
            && Command::new(oracle.join("plain/bmr"))
                .current_dir(&basm_dir)
                .arg("-p")
                .arg(&bm)
                .arg("-eo")
                .arg(format!("test/outputs/{name}.expected.out"))
                .run_bounded(None, proc::TOOL)?
                .status
                .success();
        println!("{} {name}", if ok { "PASS" } else { "FAIL" });
        failed += usize::from(!ok);
    }
    println!("{} passed, {failed} failed", names.len() - failed);
    check_upstream(up, oracle)?;
    Ok(failed == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_sees_ignored_and_untracked_changes() {
        let dir = std::env::temp_dir().join(format!("difftest-snap-{}", std::process::id()));
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join("bin/tool"), "built").unwrap();
        fs::write(dir.join("src.c"), "int x;").unwrap();
        fs::write(dir.join(".git/HEAD"), "ref").unwrap();
        let before = snapshot(&dir).unwrap();
        assert_eq!(before.len(), 2, "`.git` is not part of the snapshot");
        fn refs(v: &[String]) -> Vec<&str> {
            v.iter().map(String::as_str).collect()
        }
        assert!(diff_snapshots(&refs(&before), &before).is_empty());

        fs::write(dir.join("bin/tool"), "rebuilt").unwrap(); // ignored file edited
        fs::write(dir.join("new.txt"), "x").unwrap(); // untracked file added
        fs::remove_file(dir.join("src.c")).unwrap(); // tracked file removed
        let after = snapshot(&dir).unwrap();
        let changed = diff_snapshots(&refs(&before), &after);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(changed, ["bin/tool", "new.txt", "src.c"]);
    }

    #[test]
    pub(crate) fn case_names_skips_ignored_and_sorts() {
        let dir = std::env::temp_dir().join(format!("difftest-cases-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for f in ["b.basm", "a.basm", "c.basm.ignored", "notes.txt"] {
            fs::write(dir.join(f), "").unwrap();
        }
        let names = case_names(&dir).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["a", "b"]);
    }
}
