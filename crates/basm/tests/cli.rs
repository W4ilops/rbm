//! The compiled `basm` executable.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("basm-cli-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn basm(cwd: &PathBuf, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_basm"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

const OK: &str = "%entry main:\n push 69\n halt\n";

#[test]
fn list_and_help() {
    let d = dir("list");
    let list = basm(&d, &["-t", "list"]);
    assert_eq!(
        String::from_utf8_lossy(&list.stdout),
        "Available targets:\n  bm\n  nasm-linux-x86-64\n  nasm-freebsd-x86-64\n  nasm-windows-x86-64\n  nasm-macos-x86-64\n  gas-freebsd-arm64\n"
    );
    let help = basm(&d, &["-h"]);
    assert!(help.status.success() && help.stderr.is_empty());
    assert!(String::from_utf8_lossy(&help.stdout).starts_with("Usage: "));
    assert!(
        String::from_utf8_lossy(&help.stdout).contains("-verify               Verify the bytecode")
    );
}

#[test]
fn argument_errors_name_the_problem_after_the_usage() {
    let d = dir("args");
    for (args, tail) in [
        (vec![], "ERROR: no input file is provided\n"),
        (vec!["-o"], "ERROR: no value provided for flag `-o`\n"),
        (vec!["-t", "nope", "x"], "ERROR: unknown target: `nope`\n"),
        (
            vec!["a", "b"],
            "ERROR: input file is already provided as `a`. Only a single input file is not supported\n",
        ),
    ] {
        let o = basm(&d, &args);
        assert_eq!(o.status.code(), Some(1), "{args:?}");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(
            err.starts_with("Usage: ") && err.ends_with(tail),
            "{args:?}: {err}"
        );
    }
}

#[test]
fn default_output_name_and_explicit_output() {
    let d = dir("out");
    fs::write(d.join("prog.x.basm"), OK).unwrap();
    assert!(basm(&d, &["prog.x.basm"]).status.success());
    assert!(d.join("prog.x.bm").exists());
    assert!(
        basm(&d, &["-o", "other.bm", "prog.x.basm"])
            .status
            .success()
    );
    assert_eq!(
        fs::read(d.join("other.bm")).unwrap(),
        fs::read(d.join("prog.x.bm")).unwrap()
    );
}

#[test]
fn failed_assembly_keeps_the_existing_output() {
    let d = dir("keep");
    fs::write(d.join("bad.basm"), "%entry main:\n bogus\n").unwrap();
    fs::write(d.join("out.bm"), "previous").unwrap();
    let o = basm(&d, &["-o", "out.bm", "bad.basm"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        "bad.basm:2: ERROR: unknown instruction `bogus`\n"
    );
    assert_eq!(fs::read(d.join("out.bm")).unwrap(), b"previous");
    let o = basm(&d, &["-o", "new.bm", "bad.basm"]);
    assert!(!o.status.success() && !d.join("new.bm").exists());
}

#[test]
fn missing_input_and_unwritable_output() {
    let d = dir("io");
    let o = basm(&d, &["nothing.basm"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        "ERROR: could not read file `nothing.basm`: No such file or directory\n"
    );
    fs::write(d.join("ok.basm"), OK).unwrap();
    let o = basm(&d, &["-o", "nodir/out.bm", "ok.basm"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        "ERROR: Could not open file `nodir/out.bm`: No such file or directory\n"
    );
}

#[test]
fn verify_is_a_separate_step() {
    let d = dir("verify");
    fs::write(
        d.join("t.basm"),
        "%entry main:\n push 1\n push 2\n plusf\n halt\n",
    )
    .unwrap();
    assert!(basm(&d, &["-o", "a.bm", "t.basm"]).status.success());
    let o = basm(&d, &["-verify", "-o", "b.bm", "t.basm"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains(
        "TYPE CHECK ERROR! Instruction `plusf` expected `Float`, but found `Unsigned_Int`"
    ));
    assert!(!d.join("b.bm").exists());
}

#[test]
fn native_targets() {
    let d = dir("target");
    fs::write(d.join("ok.basm"), OK).unwrap();
    // The default name takes the target's extension.
    for (target, file) in [
        ("nasm-linux-x86-64", "ok.asm"),
        ("nasm-windows-x86-64", "ok.asm"),
        ("nasm-macos-x86-64", "ok.asm"),
        ("nasm-freebsd-x86-64", "ok.S"),
    ] {
        let o = basm(&d, &["-t", target, "ok.basm"]);
        assert!(
            o.status.success(),
            "{target}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(
            fs::read_to_string(d.join(file))
                .unwrap()
                .starts_with("BITS 64\n")
        );
    }
    // A native other than `write` is refused and no file is left.
    fs::write(
        d.join("ext.basm"),
        "%native external\n%entry main:\n native external\n halt\n",
    )
    .unwrap();
    let o = basm(
        &d,
        &["-t", "nasm-linux-x86-64", "-o", "ext.out", "ext.basm"],
    );
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        "ext.basm:3: ERROR: unsupported native function `external`\n"
    );
    assert!(!d.join("ext.out").exists());
    let o = basm(&d, &["-t", "gas-freebsd-arm64", "ok.basm"]);
    assert!(o.status.success());
    assert!(
        fs::read_to_string(d.join("ok.S"))
            .unwrap()
            .starts_with("#define BM_STACK_CAPACITY 1024\n")
    );
}

#[test]
fn stems_follow_the_reference() {
    use basm::file_stem;
    for (path, stem) in [
        ("a.basm", "a"),
        ("./dir/a.b.basm", "a.b"),
        ("dir.d/a", "a"),
        ("noext", "noext"),
        (".", ""),
        ("..", ""),
        ("dir/", ""),
        (".hidden", ""),
        ("", ""),
    ] {
        assert_eq!(file_stem(path.as_bytes()), stem.as_bytes(), "{path}");
    }
}

#[test]
fn checked_code_is_generated_for_native_targets_only() {
    let d = dir("checked");
    fs::write(d.join("t.basm"), OK).unwrap();
    for target in [
        "nasm-linux-x86-64",
        "nasm-freebsd-x86-64",
        "nasm-windows-x86-64",
        "nasm-macos-x86-64",
        "gas-freebsd-arm64",
    ] {
        let plain = basm(&d, &["-t", target, "-o", "plain.out", "t.basm"]);
        let checked = basm(
            &d,
            &["-t", target, "-checked", "-o", "checked.out", "t.basm"],
        );
        assert!(
            plain.status.success() && checked.status.success(),
            "{target}"
        );
        let (plain, checked) = (
            fs::read_to_string(d.join("plain.out")).unwrap(),
            fs::read_to_string(d.join("checked.out")).unwrap(),
        );
        assert!(!plain.contains("fault_exit"), "{target}");
        assert!(checked.contains("fault_exit"), "{target}");
        assert!(
            checked.contains("ERROR: ERR_ILLEGAL_INST_ACCESS"),
            "{target}"
        );
    }
    let bm = basm(&d, &["-checked", "t.basm"]);
    assert_eq!(bm.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bm.stderr)
            .ends_with("ERROR: flag `-checked` applies to native targets, not to `bm`\n")
    );
}
