use std::fs;
use std::path::{Path, PathBuf};

use basm::{Assembler, MAX_EVAL_DEPTH, MAX_INCLUDE_DEPTH, Sources};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("basm-asm-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn run_in(root: &Path, text: &str, includes: Vec<PathBuf>) -> Result<basm::Assembled, String> {
    let mut sources = Sources::new();
    let file = sources.add(root, text.as_bytes().to_vec()).unwrap();
    Assembler::new(&mut sources, includes)
        .assemble(file)
        .map_err(|e| String::from_utf8_lossy(&sources.render(&e)).into_owned())
}

fn asm(text: &str) -> Result<basm::Assembled, String> {
    run_in(Path::new("t.basm"), text, Vec::new())
}

fn err(text: &str) -> String {
    asm(text).unwrap_err()
}

fn operands(text: &str) -> Vec<u64> {
    asm(text)
        .unwrap()
        .program
        .insts
        .iter()
        .map(|i| i.operand)
        .collect()
}

#[test]
fn arithmetic_and_types() {
    assert_eq!(operands("%entry m:\n push 1 + 2 * 3\n"), [7]);
    assert_eq!(
        operands("%entry m:\n push 7 / 2\n push 7 % 4\n")[..2],
        [3, 3]
    );
    let f = operands("%entry m:\n push 1.5 + 2.25\n")[0];
    assert_eq!(f64::from_bits(f), 3.75);
    assert_eq!(
        operands("%entry m:\n push Signed_Int(0) - Signed_Int(5)\n")[0] as i64,
        -5
    );
    assert_eq!(operands("%entry m:\n push 1 < 2\n")[0], 1);
    assert_eq!(
        operands("%entry m:\n push 18446744073709551615 + 2\n")[0],
        1
    );
}

#[test]
fn float_to_unsigned_is_saturating_at_assembly_time() {
    let u = |e: &str| operands(&format!("%entry m:\n push Unsigned_Int({e})\n"))[0];
    assert_eq!(u("0.0 - 1.5"), 0);
    assert_eq!(u("0.0 / 0.0"), 0);
    assert_eq!(u("1e19"), 10_000_000_000_000_000_000);
    assert_eq!(u("1e30"), u64::MAX);
    assert_eq!(u("9223372036854775808.0"), 1 << 63);
}

#[test]
fn arithmetic_errors_are_diagnostics() {
    let e = err("%entry m:\n push 1 / 0\n");
    assert_eq!(e, "t.basm:2: ERROR: division by zero\n");
    assert!(err("%entry m:\n push 1 % 0\n").contains("division by zero"));
    assert!(
        err("%entry m:\n push Signed_Int(0-9223372036854775807-1) / Signed_Int(0-1)\n")
            .contains("arithmetic overflow")
    );
    assert!(err("%entry m:\n push 1 + 1.5\n").contains("TYPE CHECK ERROR! left operand has type `Unsigned_Int` but the right operand has the type `Float`."));
}

#[test]
fn builtins_and_memory() {
    let a = asm("%const s = \"abc\"\n%const z = byte_array(3, 7)\n%entry m:\n push s\n push len(s)\n push z\n push int32(258)\n").unwrap();
    assert_eq!(a.program.memory, b"abc\x07\x07\x07\x02\x01\0\0");
    let ops: Vec<u64> = a.program.insts.iter().map(|i| i.operand).collect();
    assert_eq!(ops, [0, 3, 3, 6]);
    assert_eq!(
        err("%entry m:\n push len(5)\n"),
        "t.basm:2: ERROR: Could not compute the length of string at address 5\n"
    );
    assert_eq!(
        err("%entry m:\n push len()\n"),
        "t.basm:2: ERROR: len() expects 1 but got 0"
    );
    assert!(err("%entry m:\n push nope(1)\n").contains("Unknown translation time function `nope`"));
}

#[test]
fn file_is_relative_to_the_working_directory() {
    let d = dir("file");
    fs::write(d.join("data.bin"), b"xyz").unwrap();
    let text = format!("%entry m:\n push len(file(\"{}/data.bin\"))\n", d.display());
    assert_eq!(operands(&text)[0], 3);
    assert!(
        err("%entry m:\n push file(\"/nonexistent/f\")\n")
            .contains("could not read the file `/nonexistent/f`: No such file or directory")
    );
}

#[test]
fn scopes_shadowing_and_labels() {
    assert_eq!(
        operands("%const x = 1\n%entry m:\n%scope\n%const x = 2\n push x\n%end\n push x\n")[..2],
        [2, 1]
    );
    let e = err("%const x = 1\n%const x = 2\n");
    assert_eq!(
        e,
        "t.basm:2: ERROR: name `x` is already bound\nt.basm:1: NOTE: first binding is located here\n"
    );
    assert!(
        err("%const a = b\n%const b = a\n%entry m:\n push a\n")
            .contains("cycling binding definition.")
    );
    assert_eq!(operands("%entry m:\n jmp end\n nop\nend:\n halt\n")[0], 2);
    assert!(err("%entry m:\n push nope\n").contains("could find binding `nope`."));
}

#[test]
fn entry_rules() {
    assert!(err("push 1\n").contains("entry point"));
    assert!(
        err("%entry a:\n%entry b:\n")
            .contains("entry point has been already set within the same scope!")
    );
    assert!(
        err("%entry 1\n").contains("only bindings are allowed to be set as entry points for now.")
    );
    assert!(err("%const x = 1\n%entry x\n").contains("Trying to set `x` that has the type of"));
    assert_eq!(asm("nop\n%entry m:\n halt\n").unwrap().program.entry, 1);
}

#[test]
fn control_flow_and_macros() {
    assert_eq!(
        operands("%entry m:\n%for i from 0 to 3\n push i\n%end\n")[..4],
        [0, 1, 2, 3]
    );
    assert_eq!(
        operands(
            "%const x = 3\n%entry m:\n%if x == 1\n push 1\n%elif x == 3\n push 33\n%else\n push 9\n%end\n"
        )[0],
        33
    );
    assert_eq!(
        operands(
            "%const x = 1\n%macro show(a)\n push x\n push a\n%end\n%entry m:\n%scope\n%const x = 2\n%show(5)\n%end\n"
        )[..2],
        [1, 5]
    );
    assert!(
        err("%macro f(a)\n%end\n%entry m:\n%f(1, 2)\n")
            .contains("provided 2 arguments to the `f` macro call")
    );
    assert!(err("%entry m:\n%nope()\n").contains("macro `nope` is not defined"));
    assert!(
        err("%macro f()\n%end\n%macro f()\n%end\n")
            .contains("macro with the name `f` is already defined")
    );
    let e = err("%entry m:\n%if end > 0\n nop\n%end\nend:\n");
    assert!(
        e.contains(
            "To resolve this circular dependency try to define the label before the %if block"
        ),
        "{e}"
    );
}

#[test]
fn for_over_many_iterations_releases_its_scopes() {
    // Every iteration leaves nothing behind, so a long loop is cheap.
    let a = asm("%entry m:\n%for i from 1 to 100000\n%const k = i * 2\n%end\n halt\n").unwrap();
    assert_eq!(a.program.insts.len(), 1);
}

#[test]
fn evaluation_depth_is_bounded() {
    let chain = |n: usize| {
        let mut t = String::from("%const c0 = 1\n");
        for i in 1..n {
            t += &format!("%const c{i} = c{} + 1\n", i - 1);
        }
        t + &format!("%entry m:\n push c{}\n", n - 1)
    };
    // Run on a small stack: the budget, not the stack, must stop the chain.
    // Reaching the budget takes 512 bindings of about 4 KiB of debug frames
    // each: 2.0 MiB on x86-64 Linux and about 2.1 MiB on aarch64 macOS, whose
    // frames are larger. 4 MiB leaves room for both.
    let run = |t: String| {
        std::thread::Builder::new()
            .stack_size(4 << 20)
            .spawn(move || asm(&t))
            .unwrap()
            .join()
            .unwrap()
    };
    assert!(run(chain(400)).is_ok());
    let e = run(chain(MAX_EVAL_DEPTH as usize + 10)).unwrap_err();
    assert!(e.contains("too deeply"), "{e}");
}

#[test]
fn include_search_depth_and_locations() {
    let d = dir("inc");
    let (a, b) = (d.join("a"), d.join("b"));
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::write(a.join("x.hasm"), "%const W = 1\n").unwrap();
    fs::write(b.join("x.hasm"), "%const W = 2\n").unwrap();
    let t = "%include \"x.hasm\"\n%entry m:\n push W\n";
    let r = run_in(Path::new("t.basm"), t, vec![a.clone(), b.clone()]).unwrap();
    assert_eq!(r.program.insts[0].operand, 1);
    let r = run_in(Path::new("t.basm"), t, vec![b, a]).unwrap();
    assert_eq!(r.program.insts[0].operand, 2);
    let missing = run_in(Path::new("t.basm"), "%include \"zzz.hasm\"\n", vec![]).unwrap_err();
    assert!(
        missing.starts_with(
            "t.basm:1: ERROR: could not read file `zzz.hasm`: No such file or directory"
        ),
        "{missing}"
    );
    // Errors inside an include name that file and line.
    fs::write(d.join("bad.hasm"), "\n\n%error \"inside\"\n").unwrap();
    let bad = run_in(
        Path::new("t.basm"),
        &format!("%include \"{}/bad.hasm\"\n", d.display()),
        vec![],
    )
    .unwrap_err();
    assert!(bad.ends_with("bad.hasm:3: ERROR: inside\n"), "{bad}");
}

#[test]
fn include_depth_boundary() {
    let d = dir("depth");
    // Level n includes level n + 1; the root is level 0.
    let make = |last: u32| {
        for n in 1..=last {
            let body = if n < last {
                format!("%include \"{}/l{}.hasm\"\n", d.display(), n + 1)
            } else {
                "%const END = 1\n".into()
            };
            fs::write(d.join(format!("l{n}.hasm")), body).unwrap();
        }
    };
    let root = format!("%include \"{}/l1.hasm\"\n%entry m:\n halt\n", d.display());
    make(MAX_INCLUDE_DEPTH);
    assert!(run_in(Path::new("t.basm"), &root, vec![]).is_ok());
    make(MAX_INCLUDE_DEPTH + 1);
    let e = run_in(Path::new("t.basm"), &root, vec![]).unwrap_err();
    assert!(e.contains("include depth limit of 69 exceeded"), "{e}");
    // A cycle ends in the same diagnostic.
    fs::write(
        d.join("self.hasm"),
        format!("%include \"{}/self.hasm\"\n", d.display()),
    )
    .unwrap();
    let e = run_in(
        Path::new("t.basm"),
        &format!("%include \"{}/self.hasm\"\n", d.display()),
        vec![],
    )
    .unwrap_err();
    assert!(e.contains("include depth limit"), "{e}");
}

#[test]
fn capacity_errors_are_diagnostics() {
    assert!(
        err("%entry m:\n%for i from 1 to 1025\n nop\n%end\n").contains("capacity of the program")
    );
    assert!(
        err("%const a = byte_array(640001, 0)\n%entry m:\n push a\n")
            .contains("capacity of the memory image")
    );
    assert!(asm("%const a = byte_array(640000, 0)\n%entry m:\n push a\n").is_ok());
}

#[test]
fn deepest_accepted_expressions_evaluate_on_a_small_stack() {
    let deep = |t: String| {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || asm(&t))
            .unwrap()
            .join()
            .unwrap()
    };
    // Tree height 1024 is the parser's limit: left-deep sum and nested parentheses.
    let sum = format!("%entry m:\n push {}1\n", "1+".repeat(1022));
    assert_eq!(deep(sum).unwrap().program.insts[0].operand, 1023);
    let parens = format!("%entry m:\n push {}1{}\n", "(".repeat(128), ")".repeat(128));
    assert_eq!(deep(parens).unwrap().program.insts[0].operand, 1);
}

#[test]
fn string_escapes_include_quote_and_backslash() {
    let a = asm("%const s = \"a\\\"b\\\\c\"\n%entry m:\n push len(s)\n").unwrap();
    assert_eq!(a.program.memory, b"a\"b\\c");
    assert_eq!(a.program.insts[0].operand, 5);
    // A `;` inside the literal does not start a comment.
    let a = asm("%const s = \"x;y\" ; comment \"\n%entry m:\n push len(s)\n").unwrap();
    assert_eq!(a.program.memory, b"x;y");
}

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

fn accepted(text: String) -> bool {
    on_big_stack(move || match asm(&text) {
        Ok(_) => true,
        Err(e) => {
            assert!(e.contains("expression is nested too deeply"), "{e}");
            false
        }
    })
}

/// The largest `n` for which `build(n)` is accepted, found by bisection;
/// the frame budget makes this the same number in every profile.
fn limit(build: impl Fn(usize) -> String) -> usize {
    let (mut lo, mut hi) = (1, 4 * MAX_EVAL_DEPTH as usize);
    assert!(accepted(build(lo)) && !accepted(build(hi)));
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if accepted(build(mid)) {
            lo = mid
        } else {
            hi = mid
        }
    }
    lo
}

#[test]
fn evaluation_frame_limit_boundaries() {
    let chain = |n: usize| {
        let mut t = String::from("%const c0 = 1\n");
        for i in 1..n {
            t += &format!("%const c{i} = c{} + 1\n", i - 1);
        }
        t + &format!("%entry m:\n push c{}\n", n - 1)
    };
    let nested = |n: usize| {
        let mut t = String::from("%const c0 = 1\n");
        for i in 1..n {
            t += &format!("%const c{i} = (c{} * 1) + (c{} - 0)\n", i - 1, i - 1);
        }
        t + &format!("%entry m:\n push c{}\n", n - 1)
    };
    let calls = |n: usize| {
        let mut t = String::from("%const c0 = 1\n");
        for i in 1..n {
            t += &format!("%const c{i} = Unsigned_Int(c{})\n", i - 1);
        }
        t + &format!("%entry m:\n push c{}\n", n - 1)
    };
    let (a, b, c) = (limit(chain), limit(nested), limit(calls));
    assert_eq!((a, b, c), (EXPECT_CHAIN, EXPECT_NESTED, EXPECT_CALLS));
    // The sums are exact right below the limit.
    assert!(accepted(chain(a)) && !accepted(chain(a + 1)));
}
const EXPECT_CHAIN: usize = 512;
const EXPECT_NESTED: usize = 512;
const EXPECT_CALLS: usize = 512;

#[test]
fn signed_remainder_of_the_minimum_is_zero() {
    let min = "Signed_Int(0-9223372036854775807-1)";
    assert_eq!(
        operands(&format!("%entry m:\n push {min} % Signed_Int(0-1)\n"))[0],
        0
    );
    assert_eq!(
        operands(&format!("%entry m:\n push {min} / Signed_Int(1)\n"))[0],
        1 << 63
    );
    assert!(err("%entry m:\n push Any(1) + Any(2)\n").contains("which has no arithmetic"));
}
