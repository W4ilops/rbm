//! Output file integrity: atomic replacement of regular files and the cases
//! that are deliberately written in place.

use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("basm-out-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn basm(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_basm"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

const OK: &str = "%entry main:\n push 69\n halt\n";
/// Assembles to an image of about 100 KB.
const BIG: &str = "%const a = byte_array(100000, 7)\n%entry main:\n push a\n halt\n";

fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn replaces_an_existing_file_and_leaves_no_temporary() {
    let d = dir("replace");
    fs::write(d.join("t.basm"), OK).unwrap();
    fs::write(d.join("out.bm"), "previous").unwrap();
    fs::set_permissions(d.join("out.bm"), fs::Permissions::from_mode(0o640)).unwrap();
    let o = basm(&d, &["-o", "out.bm", "t.basm"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let new = fs::read(d.join("out.bm")).unwrap();
    assert_ne!(new, b"previous");
    assert_eq!(
        fs::metadata(d.join("out.bm")).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(names(&d), ["out.bm", "t.basm"]);
    // A new file gets the ordinary default mode, not the temporary's.
    let o = basm(&d, &["-o", "fresh.bm", "t.basm"]);
    assert!(o.status.success());
    assert_eq!(fs::read(d.join("fresh.bm")).unwrap(), new);
    assert_eq!(names(&d), ["fresh.bm", "out.bm", "t.basm"]);
}

#[test]
fn failed_assembly_keeps_existing_output_and_creates_nothing() {
    let d = dir("failasm");
    fs::write(d.join("bad.basm"), "%entry main:\n bogus\n").unwrap();
    fs::write(d.join("out.bm"), "previous").unwrap();
    let o = basm(&d, &["-o", "out.bm", "bad.basm"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(fs::read(d.join("out.bm")).unwrap(), b"previous");
    assert_eq!(names(&d), ["bad.basm", "out.bm"]);
}

#[test]
fn failed_write_keeps_existing_output_and_removes_the_temporary() {
    let d = dir("failwrite");
    fs::write(d.join("big.basm"), BIG).unwrap();
    fs::write(d.join("out.bm"), "previous").unwrap();
    // The file size limit makes the write fail part way (SIGXFSZ ignored).
    let run = |out: &str| {
        Command::new("sh")
            .arg("-c")
            .arg("trap '' XFSZ; ulimit -f 1; exec \"$0\" -o \"$1\" big.basm")
            .arg(env!("CARGO_BIN_EXE_basm"))
            .arg(out)
            .current_dir(&d)
            .output()
            .unwrap()
    };
    let o = run("out.bm");
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(
        stderr(&o).contains("Could not write to file `out.bm`"),
        "{}",
        stderr(&o)
    );
    assert_eq!(fs::read(d.join("out.bm")).unwrap(), b"previous");
    assert_eq!(names(&d), ["big.basm", "out.bm"]);
    // Nothing partial is left for a new name either.
    let o = run("new.bm");
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(names(&d), ["big.basm", "out.bm"]);
}

#[test]
fn unwritable_destinations_are_reported_and_preserved() {
    let d = dir("unwritable");
    fs::write(d.join("t.basm"), OK).unwrap();
    let o = basm(&d, &["-o", "nodir/out.bm", "t.basm"]);
    assert_eq!(
        stderr(&o),
        "ERROR: Could not open file `nodir/out.bm`: No such file or directory\n"
    );
    // A read-only file is not replaced, although its directory allows it.
    fs::write(d.join("ro.bm"), "keep").unwrap();
    fs::set_permissions(d.join("ro.bm"), fs::Permissions::from_mode(0o444)).unwrap();
    let writable = fs::OpenOptions::new()
        .write(true)
        .open(d.join("ro.bm"))
        .is_ok();
    let o = basm(&d, &["-o", "ro.bm", "t.basm"]);
    if !writable {
        assert_eq!(o.status.code(), Some(1));
        assert!(
            stderr(&o).contains("Could not open file `ro.bm`"),
            "{}",
            stderr(&o)
        );
        assert_eq!(fs::read(d.join("ro.bm")).unwrap(), b"keep");
    }
    // A directory that does not allow a new entry.
    fs::create_dir(d.join("sealed")).unwrap();
    fs::set_permissions(d.join("sealed"), fs::Permissions::from_mode(0o555)).unwrap();
    let probe = fs::write(d.join("sealed/probe"), "");
    let o = basm(&d, &["-o", "sealed/out.bm", "t.basm"]);
    if probe.is_err() {
        assert_eq!(o.status.code(), Some(1));
        assert!(
            stderr(&o).contains("Could not open file `sealed/out.bm`"),
            "{}",
            stderr(&o)
        );
        assert_eq!(names(&d.join("sealed")), Vec::<String>::new());
    }
    fs::set_permissions(d.join("sealed"), fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn symlinks_hard_links_and_special_files_are_written_in_place() {
    let d = dir("special");
    fs::write(d.join("t.basm"), OK).unwrap();
    let image = {
        assert!(basm(&d, &["-o", "ref.bm", "t.basm"]).status.success());
        fs::read(d.join("ref.bm")).unwrap()
    };
    // A symlink stays a symlink and its target receives the output.
    fs::write(d.join("target.bm"), "old").unwrap();
    symlink("target.bm", d.join("link.bm")).unwrap();
    assert!(basm(&d, &["-o", "link.bm", "t.basm"]).status.success());
    assert!(
        fs::symlink_metadata(d.join("link.bm"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(d.join("target.bm")).unwrap(), image);
    // A dangling symlink creates its target.
    symlink("made.bm", d.join("dangling.bm")).unwrap();
    assert!(basm(&d, &["-o", "dangling.bm", "t.basm"]).status.success());
    assert_eq!(fs::read(d.join("made.bm")).unwrap(), image);
    // Hard links keep sharing one file.
    fs::write(d.join("h1.bm"), "old").unwrap();
    fs::hard_link(d.join("h1.bm"), d.join("h2.bm")).unwrap();
    assert!(basm(&d, &["-o", "h1.bm", "t.basm"]).status.success());
    assert_eq!(fs::read(d.join("h2.bm")).unwrap(), image);
    assert_eq!(fs::metadata(d.join("h1.bm")).unwrap().nlink(), 2);
    // Device nodes are opened, never replaced.
    assert!(basm(&d, &["-o", "/dev/null", "t.basm"]).status.success());
    assert!(
        fs::symlink_metadata("/dev/null")
            .unwrap()
            .file_type()
            .is_char_device()
    );
    // `/dev/full` exists only on Linux.
    if cfg!(target_os = "linux") {
        let o = basm(&d, &["-o", "/dev/full", "t.basm"]);
        assert_eq!(o.status.code(), Some(1));
        assert!(
            stderr(&o).contains("Could not write to file `/dev/full`"),
            "{}",
            stderr(&o)
        );
        assert!(
            fs::symlink_metadata("/dev/full")
                .unwrap()
                .file_type()
                .is_char_device()
        );
    }
    // A FIFO is written through.
    let fifo = d.join("pipe.bm");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let reader = Command::new("cat")
        .arg(&fifo)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(basm(&d, &["-o", "pipe.bm", "t.basm"]).status.success());
    assert_eq!(reader.wait_with_output().unwrap().stdout, image);
    assert!(fs::symlink_metadata(&fifo).unwrap().file_type().is_fifo());
    // No temporary file anywhere.
    assert!(
        names(&d).iter().all(|n| !n.ends_with(".tmp")),
        "{:?}",
        names(&d)
    );
}

#[test]
fn empty_output_name_reports_the_open_error() {
    let d = dir("empty");
    fs::write(d.join("t.basm"), OK).unwrap();
    let o = basm(&d, &["-o", "", "t.basm"]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        stderr(&o),
        "ERROR: Could not open file ``: No such file or directory\n"
    );
    assert_eq!(names(&d), ["t.basm"]);
}

/// A group the current user can give files, other than what a new file here gets.
fn other_group() -> Option<u32> {
    let probe = dir("groups").join("probe");
    fs::write(&probe, "").ok()?;
    let own = fs::metadata(&probe).ok()?.gid();
    let groups = Command::new("id").arg("-G").output().ok()?;
    String::from_utf8_lossy(&groups.stdout)
        .split_whitespace()
        .filter_map(|g| g.parse::<u32>().ok())
        .find(|&g| g != own && std::os::unix::fs::chown(&probe, None, Some(g)).is_ok())
}

#[test]
fn a_file_of_another_group_is_written_in_place() {
    let d = dir("group");
    fs::write(d.join("t.basm"), OK).unwrap();
    fs::write(d.join("out.bm"), "previous").unwrap();
    let Some(group) = other_group() else {
        eprintln!("skipped: no second group for this user");
        return;
    };
    std::os::unix::fs::chown(d.join("out.bm"), None, Some(group)).unwrap();
    let before = fs::metadata(d.join("out.bm")).unwrap();
    let o = basm(&d, &["-o", "out.bm", "t.basm"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let after = fs::metadata(d.join("out.bm")).unwrap();
    assert_eq!((after.ino(), after.gid()), (before.ino(), group));
    assert_ne!(fs::read(d.join("out.bm")).unwrap(), b"previous");
    assert_eq!(names(&d), ["out.bm", "t.basm"]);
}
