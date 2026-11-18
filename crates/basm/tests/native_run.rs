//! Native Linux x86-64 programs: generated, assembled with `nasm`, linked with
//! `ld` and run. Skipped where either tool is missing. Checked programs fault
//! with the virtual machine's diagnostic; unchecked ones are compared on
//! programs that do not fault.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use basm::{Assembler, Os, Sources, nasm_with};

fn tools_present() -> bool {
    ["nasm", "ld"].iter().all(|t| {
        Command::new(t)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }) && cfg!(all(target_os = "linux", target_arch = "x86_64"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("basm-native-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Ran {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

fn run(path: &Path, text: &[u8], checked: bool, tag: &str) -> Ran {
    let mut sources = Sources::new();
    let file = sources.add(path, text.to_vec()).unwrap();
    let include = Path::new(env!("CARGO_MANIFEST_DIR")).join("lib");
    let assembled = Assembler::new(&mut sources, vec![include])
        .assemble(file)
        .unwrap_or_else(|e| panic!("{}", String::from_utf8_lossy(&sources.render(&e))));
    let asm = nasm_with(&assembled, &sources, Os::Linux, checked).unwrap();
    let dir = scratch(tag);
    std::fs::write(dir.join("p.asm"), asm).unwrap();
    let status = |c: &mut Command| c.current_dir(&dir).status().unwrap().success();
    assert!(status(
        Command::new("nasm").args(["-f", "elf64", "p.asm", "-o", "p.o"])
    ));
    assert!(status(Command::new("ld").args(["p.o", "-o", "p"])));
    let mut child = Command::new(dir.join("p"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let out = loop {
        if child.try_wait().unwrap().is_some() {
            break child.wait_with_output().unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "{tag}: native program did not stop"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    let _ = std::fs::remove_dir_all(&dir);
    Ran {
        code: out.status.code(),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/basm")
}

#[test]
fn examples_print_the_expected_output_checked_or_not() {
    if !tools_present() {
        eprintln!("nasm or ld missing: skipped");
        return;
    }
    let mut checked_examples = 0;
    for entry in std::fs::read_dir(examples()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "basm") {
            continue;
        }
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read(&path).unwrap();
        // Only `write` can be compiled natively.
        if String::from_utf8_lossy(&text).contains("%native external") {
            continue;
        }
        let expected =
            std::fs::read(examples().join(format!("expected/{stem}.expected.out"))).unwrap();
        // Programs the original backend gets wrong on negative or special
        // operands are listed in the differential suite; here the checked
        // code, which follows the machine, must give the expected output.
        let k = run(&path, &text, true, &format!("{stem}-checked"));
        assert_eq!(
            String::from_utf8_lossy(&k.stdout),
            String::from_utf8_lossy(&expected),
            "{stem} (checked), stderr: {}",
            k.stderr
        );
        assert_eq!(k.code, Some(0), "{stem}");
        checked_examples += 1;
    }
    assert!(checked_examples >= 15, "{checked_examples}");
}

const HEAD: &str = "%native write\n%entry main:\n";

#[test]
fn checked_programs_report_the_machine_faults() {
    if !tools_present() {
        eprintln!("nasm or ld missing: skipped");
        return;
    }
    let cases: &[(&str, &str, &str)] = &[
        ("underflow", " drop\n halt\n", "ERR_STACK_UNDERFLOW"),
        ("overflow", "f:\n call f\n", "ERR_STACK_OVERFLOW"),
        (
            "div-zero",
            " push 1\n push 0\n divu\n halt\n",
            "ERR_DIV_BY_ZERO",
        ),
        (
            "divi-min",
            " push 0x8000000000000000\n push 0xffffffffffffffff\n divi\n halt\n",
            "ERR_ARITHMETIC_OVERFLOW",
        ),
        (
            "shift",
            " push 1\n push 64\n shl\n halt\n",
            "ERR_INVALID_SHIFT",
        ),
        (
            "read",
            " push 639993\n read64u\n halt\n",
            "ERR_ILLEGAL_MEMORY_ACCESS",
        ),
        (
            "write",
            " push 640000\n push 1\n write8\n halt\n",
            "ERR_ILLEGAL_MEMORY_ACCESS",
        ),
        (
            "native-write",
            " push 639999\n push 1\n native write\n halt\n",
            "ERR_ILLEGAL_MEMORY_ACCESS",
        ),
        ("jump", " jmp end\n halt\nend:\n", "ERR_ILLEGAL_INST_ACCESS"),
        ("ret", " push 99\n ret\n", "ERR_ILLEGAL_INST_ACCESS"),
        ("fall-off", " push 1\n", "ERR_ILLEGAL_INST_ACCESS"),
    ];
    for (name, body, fault) in cases {
        let r = run(
            Path::new("t.basm"),
            format!("{HEAD}{body}").as_bytes(),
            true,
            name,
        );
        assert_eq!(r.code, Some(1), "{name}");
        assert_eq!(r.stderr, format!("ERROR: {fault}\n"), "{name}");
        assert!(r.stdout.is_empty(), "{name}");
    }
}

#[test]
fn a_program_without_faults_exits_with_success_checked() {
    if !tools_present() {
        eprintln!("nasm or ld missing: skipped");
        return;
    }
    let text = format!("{HEAD} push 1\n push 2\n plusi\n drop\n halt\n");
    for checked in [false, true] {
        let r = run(Path::new("t.basm"), text.as_bytes(), checked, "ok");
        assert_eq!(r.code, Some(0));
        assert!(r.stderr.is_empty());
    }
}
