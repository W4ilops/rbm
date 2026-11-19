//! Bang programs compiled for Linux x86-64, assembled with `nasm`, linked with
//! `ld` and run print what `bang run` prints. Skipped where either tool is
//! missing or the host is not Linux x86-64.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

fn tool_present(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn scratch(label: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("bang-native-{}-{n}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn bang(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_bang"))
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn examples_run_natively_as_on_the_machine() {
    if !(cfg!(all(target_os = "linux", target_arch = "x86_64"))
        && tool_present("nasm")
        && tool_present("ld"))
    {
        eprintln!("nasm, ld or a Linux x86-64 host missing: skipped");
        return;
    }
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/bang");
    for name in ["hello", "ptr", "while", "rule110", "gol"] {
        let source = examples.join(format!("{name}.bang"));
        let source = source.to_str().unwrap();
        let dir = scratch(name);
        let machine = bang(&dir, &["run", source]);
        assert!(machine.status.success(), "{name}");
        for checked in [false, true] {
            let mut args = vec!["build", "-t", "nasm-linux-x86-64", "-o", "p.asm", source];
            if checked {
                args.push("-checked");
            }
            assert!(bang(&dir, &args).status.success(), "{name}");
            for (tool, args) in [
                ("nasm", vec!["-f", "elf64", "p.asm", "-o", "p.o"]),
                ("ld", vec!["p.o", "-o", "p"]),
            ] {
                let status = Command::new(tool)
                    .args(args)
                    .current_dir(&dir)
                    .status()
                    .unwrap();
                assert!(status.success(), "{name} {tool}");
            }
            let native = Command::new(dir.join("p")).output().unwrap();
            assert!(native.status.success(), "{name} checked={checked}");
            assert_eq!(native.stdout, machine.stdout, "{name} checked={checked}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
