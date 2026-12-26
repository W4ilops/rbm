//! Statement nesting, macro recursion and their combination.
//!
//! Every input runs in the real `basm` executable in a child process, with a
//! 4 MiB stack and a wall-clock limit, so a regression that overflows the
//! stack or loops ends in a failed assertion here and not in an aborted test
//! harness. The same file runs in the debug and the release profile.

use std::fmt::Write as _;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use basm::{MAX_BLOCK_DEPTH, MAX_MACRO_DEPTH, MAX_TRANSLATE_DEPTH};

/// The deepest accepted inputs must fit this stack. The largest, a chain of
/// 500 constants below 128 macros, needs about 1.95 MiB in a debug build on
/// x86-64 Linux and more on aarch64 macOS, whose frames are larger; 4 MiB
/// leaves room for both and is still half the default main thread.
const STACK_KB: u32 = 4096;

struct Run {
    code: Option<i32>,
    signal: Option<i32>,
    stderr: String,
}

fn run(name: &str, text: &str) -> Run {
    let dir = std::env::temp_dir().join(format!("basm-nesting-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input: PathBuf = dir.join(format!("{name}.basm"));
    std::fs::write(&input, text).unwrap();
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "ulimit -s {STACK_KB}; exec \"$0\" -o \"$1\" \"$2\""
        ))
        .arg(env!("CARGO_BIN_EXE_basm"))
        .arg(dir.join(format!("{name}.bm")))
        .arg(&input)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let reader = {
        let mut pipe = child.stderr.take().unwrap();
        std::thread::spawn(move || {
            let mut s = Vec::new();
            std::io::Read::read_to_end(&mut pipe, &mut s).unwrap();
            String::from_utf8_lossy(&s).into_owned()
        })
    };
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if start.elapsed() > Duration::from_secs(60) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("{name}: timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    Run {
        code: status.code(),
        signal: status.signal(),
        stderr: reader.join().unwrap(),
    }
}

fn accepted(name: &str, text: &str) {
    let r = run(name, text);
    assert_eq!((r.code, r.signal), (Some(0), None), "{name}: {}", r.stderr);
}

/// Exit status 1 with a diagnostic naming `line` and containing `what`: never
/// a signal.
fn refused(name: &str, text: &str, line: usize, what: &str) {
    let r = run(name, text);
    assert_eq!((r.code, r.signal), (Some(1), None), "{name}: {}", r.stderr);
    let head = format!("{name}.basm:{line}: ERROR: ");
    assert!(
        r.stderr.contains(&head) && r.stderr.contains(what),
        "{name}: expected `{head}...{what}`, got `{}`",
        r.stderr
    );
}

const BLOCKS: &str = "blocks are nested too deeply";
const MACROS: &str = "macro expansion is nested too deeply";
const COMBINED: &str = "nested too deeply together";

fn nest(open: &str, n: u32, inner: &str) -> String {
    let mut t = String::from("%entry main:\n");
    for _ in 0..n {
        writeln!(t, "{open}").unwrap();
    }
    writeln!(t, "{inner}").unwrap();
    for _ in 0..n {
        t += "%end\n";
    }
    t + " halt\n"
}

#[test]
fn limits_are_128() {
    assert_eq!((MAX_BLOCK_DEPTH, MAX_MACRO_DEPTH), (128, 128));
}

#[test]
fn nested_blocks_boundary_127_128_129() {
    for (kind, open) in [
        ("scope", "%scope"),
        ("if", "%if 1 == 1"),
        ("for", "%for i from 1 to 1"),
        ("macro", "%macro m()"),
    ] {
        for n in [127, 128] {
            accepted(&format!("{kind}{n}"), &nest(open, n, " nop"));
        }
        // The line of the 129th opening directive is reported (line 1 is `%entry`).
        refused(&format!("{kind}129"), &nest(open, 129, " nop"), 130, BLOCKS);
    }
}

#[test]
fn else_and_elif_count_as_nested_blocks() {
    let chain = |n: u32| {
        let mut t = String::from("%entry main:\n%if 1 == 0\n");
        for _ in 0..n {
            t += "%elif 1 == 0\n";
        }
        t + "%else\n nop\n%end\n halt\n"
    };
    // `%if` is level 1, so 127 `%elif` fit: the last one is the 128th level.
    accepted("elif127", &chain(127));
    refused("elif128", &chain(128), 130, BLOCKS);
    // `%else` nested in 127 scopes is the 128th block.
    let mut t = String::from("%entry main:\n");
    t += &"%scope\n".repeat(126);
    t += "%if 1 == 0\n%else\n nop\n%end\n";
    t += &"%end\n".repeat(126);
    accepted("else128", &(t + " halt\n"));
}

#[test]
fn mixed_nesting_is_one_count() {
    let mut t = String::from("%entry main:\n");
    let kinds = ["%scope", "%if 1 == 1", "%for i from 1 to 1"];
    for i in 0..128 {
        writeln!(t, "{}", kinds[i % 3]).unwrap();
    }
    t += " nop\n";
    t += &"%end\n".repeat(128);
    accepted("mixed128", &format!("{t} halt\n"));
    let mut t = String::from("%entry main:\n");
    for i in 0..129 {
        writeln!(t, "{}", kinds[i % 3]).unwrap();
    }
    t += " nop\n";
    t += &"%end\n".repeat(129);
    refused("mixed129", &t, 130, BLOCKS);
}

#[test]
fn unterminated_deep_input_is_a_diagnostic() {
    // 100000 unclosed blocks: stopped at the 129th, never read to the end.
    let t = "%scope\n".repeat(100_000);
    refused("unclosed", &t, 129, BLOCKS);
    let t = "%if 1 == 1\n".repeat(100_000);
    refused("unclosed_if", &t, 129, BLOCKS);
    let t = "%end\n".repeat(100_000);
    let r = run("stray_end", &t);
    assert_eq!((r.code, r.signal), (Some(1), None), "{}", r.stderr);
}

#[test]
fn recursive_macros_are_diagnostics() {
    let direct = "%macro r(a)\n%r(a)\n%end\n%entry main:\n%r(1)\n halt\n";
    refused("direct", direct, 2, MACROS);
    let mutual = "%macro a(x)\n%b(x)\n%end\n%macro b(x)\n%a(x)\n%end\n%entry main:\n%a(1)\n halt\n";
    refused("mutual", mutual, 5, MACROS);
    let indirect = "%macro a()\n%b()\n%end\n%macro b()\n%c()\n%end\n%macro c()\n%a()\n%end\n%entry main:\n%a()\n halt\n";
    refused("indirect", indirect, 5, MACROS);
    // Recursion through a nested block and a loop.
    let nested = "%macro r()\n%scope\n%if 1 == 1\n%for i from 1 to 2\n%r()\n%end\n%end\n%end\n%end\n%entry main:\n%r()\n halt\n";
    let r = run("nested_rec", nested);
    assert_eq!((r.code, r.signal), (Some(1), None), "{}", r.stderr);
    assert!(r.stderr.contains("nested too deeply"), "{}", r.stderr);
}

#[test]
fn bounded_macro_recursion_boundary_127_128_129() {
    let prog = |n: u32| {
        format!("%macro r(a)\n%if a > 0\n%r(a - 1)\n%end\n%end\n%entry main:\n%r({n})\n halt\n")
    };
    // `r(n)` has n + 1 active expansions.
    accepted("rec127", &prog(126));
    accepted("rec128", &prog(127));
    refused("rec129", &prog(128), 3, MACROS);
    // A huge bound is refused too, instead of recursing 100000 deep.
    refused("rec_huge", &prog(100_000), 3, MACROS);
}

#[test]
fn macro_expansion_inside_nested_statements() {
    // A chain of 128 macros, each calling the next from 2 nested scopes and a
    // constant chain at the leaf: the deepest accepted combination.
    let chain = |n: u32, scopes: u32, leaf: &str| {
        let mut t = String::new();
        for i in 0..n {
            writeln!(t, "%macro m{i}()").unwrap();
            t += &"%scope\n".repeat(scopes as usize);
            if i + 1 < n {
                writeln!(t, "%m{}()", i + 1).unwrap();
            } else {
                writeln!(t, "{leaf}").unwrap();
            }
            t += &"%end\n".repeat(scopes as usize);
            t += "%end\n";
        }
        t += "%const c0 = 1\n";
        for i in 1..500 {
            writeln!(t, "%const c{i} = c{} + 1", i - 1).unwrap();
        }
        t + "%entry main:\n%m0()\n halt\n"
    };
    accepted("chain128", &chain(128, 2, " push c499"));
    accepted(
        "chain128_parens",
        &chain(
            128,
            2,
            &format!(" push {}1{}", "(".repeat(100), ")".repeat(100)),
        ),
    );
    // The 129th active expansion is refused.
    refused("chain129", &chain(129, 0, " nop"), 383, MACROS);
}

#[test]
fn combined_translation_depth_boundary() {
    // 127 macros of 4 translated blocks each, plus the file itself, make 509
    // active blocks; `k` more scopes at the leaf reach and pass the limit.
    let prog = |k: u32| {
        let mut t = String::new();
        for i in 0..127 {
            writeln!(t, "%macro m{i}()\n%scope\n%scope\n%scope").unwrap();
            if i < 126 {
                writeln!(t, "%m{}()", i + 1).unwrap();
            } else {
                t += &"%scope\n".repeat(k as usize);
                t += " nop\n";
                t += &"%end\n".repeat(k as usize);
            }
            t += "%end\n%end\n%end\n%end\n";
        }
        t + "%entry main:\n%m0()\n halt\n"
    };
    assert_eq!(MAX_TRANSLATE_DEPTH, 512);
    accepted("depth511", &prog(2));
    accepted("depth512", &prog(3));
    let r = run("depth513", &prog(4));
    assert_eq!((r.code, r.signal), (Some(1), None), "{}", r.stderr);
    assert!(r.stderr.contains(COMBINED), "{}", r.stderr);
}

#[test]
fn deep_blocks_with_deep_expressions() {
    // 128 nested scopes around the deepest sum (height 1024), and 128 nested
    // parentheses inside 128 scopes: the debug profile needs about 1.5 MiB
    // for the latter (it needed 2.6 MiB before the expression parser stopped
    // recursing once per precedence level).
    let sum = format!("{}1", "1+".repeat(1022));
    let parens = |n: usize| format!("{}1{}", "(".repeat(n), ")".repeat(n));
    accepted("blocks_sum", &nest("%scope", 128, &format!(" push {sum}")));
    for (kind, open) in [("scope", "%scope"), ("if", "%if 1 == 1")] {
        accepted(
            &format!("{kind}_parens"),
            &nest(open, 128, &format!(" push {}", parens(128))),
        );
    }
    // The limits still apply together: the 129th parenthesis or block.
    refused(
        "parens129",
        &nest("%scope", 128, &format!(" push {}", parens(129))),
        130,
        "nested too deeply",
    );
    refused(
        "blocks129",
        &nest("%scope", 129, &format!(" push {}", parens(128))),
        130,
        BLOCKS,
    );
}

#[test]
fn deep_calls_and_literals_inside_deep_blocks() {
    // Function-call arguments nest like parentheses and cost one more frame;
    // string and character literals are parsed out of line.
    let calls = format!("{}1{}", "int32(".repeat(100), ")".repeat(100));
    let literals = format!("{}'a'{}", "(".repeat(100), ")".repeat(100));
    accepted(
        "calls",
        &nest("%scope", 128, &format!("%const c = {calls}\n nop")),
    );
    accepted(
        "literals",
        &nest(
            "%scope",
            128,
            &format!("%const c = {literals}\n%const s = \"x\"\n nop"),
        ),
    );
    // Errors raised at the bottom of the deepest accepted nesting are
    // diagnostics, not crashes.
    refused(
        "deep_bad_literal",
        &nest(
            "%scope",
            128,
            &format!(
                "%const c = {}'toolongchar'{}",
                "(".repeat(100),
                ")".repeat(100)
            ),
        ),
        130,
        "",
    );
    // A macro expanded at depth, with an argument nested in parentheses.
    let text = format!(
        "%macro twice(x)\n push {{p}}\n%end\n%entry main:\n{}%twice(1)\n{} halt\n",
        "%scope\n".repeat(100),
        "%end\n".repeat(100),
    )
    .replace("{p}", &format!("{}x{}", "(".repeat(100), ")".repeat(100)));
    accepted("macro_in_blocks", &text);
}
