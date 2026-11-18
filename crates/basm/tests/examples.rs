//! Every program in `examples/basm` assembles and, run on the machine, prints
//! what `examples/basm/expected/<name>.expected.out` holds.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use basm::{Assembler, Sources};
use bm::{Bm, Vm, natives};

static OUTPUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());

unsafe extern "C" fn capture(vm: *mut Bm) -> u32 {
    // SAFETY: the machine passes itself, valid and exclusive.
    unsafe {
        natives::write_to(vm, |bytes| {
            OUTPUT.lock().unwrap().write_all(bytes).unwrap();
        })
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn run_example(path: &Path) -> Vec<u8> {
    let text = std::fs::read(path).unwrap();
    let mut sources = Sources::new();
    let file = sources.add(path, text).unwrap();
    let include = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("lib")];
    let assembled = Assembler::new(&mut sources, include)
        .assemble(file)
        .unwrap_or_else(|e| {
            panic!(
                "{}: {}",
                path.display(),
                String::from_utf8_lossy(&sources.render(&e))
            )
        });
    let mut vm = Vm::new();
    vm.load(&assembled.program).unwrap();
    for name in assembled.program.externals.iter().map(|n| n.as_bytes()) {
        match name {
            b"write" => vm.push_native(capture).unwrap(),
            b"external" => vm.push_native(natives::external).unwrap(),
            _ => panic!("{}: unexpected native", path.display()),
        }
    }
    vm.run(-1)
        .unwrap_or_else(|f| panic!("{}: {}", path.display(), f.name()));
    std::mem::take(&mut *OUTPUT.lock().unwrap())
}

#[test]
fn examples_print_their_expected_output() {
    // One test holds the capture buffer for all of them.
    let dir = root().join("examples/basm");
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "basm"))
        .collect();
    names.sort();
    assert_eq!(names.len(), 22);
    for path in names {
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let expected =
            std::fs::read(dir.join("expected").join(format!("{stem}.expected.out"))).unwrap();
        let got = run_example(&path);
        assert_eq!(
            String::from_utf8_lossy(&got),
            String::from_utf8_lossy(&expected),
            "{stem}"
        );
    }
}
