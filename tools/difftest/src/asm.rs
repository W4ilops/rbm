//! The evaluator, translator, macros and includes against the reference
//! `basm`: the `.bm` file the Rust assembler produces must be byte-identical
//! to the reference's, and on failure stdout, stderr and exit status must be
//! identical. The production `basm` executable runs next to this tool, with
//! the same working directory, arguments and `argv[0]` as the reference.
//!
//! Reference behavior that is a crash or an abort (division by zero,
//! assertion on capacity) is not an oracle: those cases are classified as
//! `reference crash` and the port must fail with a diagnostic, exit 1.

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use crate::check_upstream;
use crate::lex::parallel;
use crate::proc::{self, Bounded, Captured, Error};
use crate::vm::Rng;

struct Case {
    /// The reference cannot read this program because it cuts the line at a
    /// `;` inside a literal; it is run on the literal twin and the two files
    /// must differ exactly where a `;` became 0xfe.
    semicolon_in_literal: bool,
    label: String,
    text: Vec<u8>,
    /// Extra files placed next to the source, relative to the case directory.
    files: Vec<(&'static str, Vec<u8>)>,
}

fn case(label: impl Into<String>, text: impl AsRef<[u8]>) -> Case {
    Case {
        semicolon_in_literal: false,
        label: label.into(),
        text: text.as_ref().to_vec(),
        files: Vec::new(),
    }
}

enum Verdict {
    Same { built: bool },
    NumberStop,
    SemicolonInLiteral,
    DocumentedRule,
    ReferenceCrash,
    Differ(String),
}

fn run_case(up: &Path, oracle: &Path, tmp: &Path, exe: &Path, c: &Case) -> Result<Verdict, Error> {
    let dir = tmp.join(c.label.replace(['/', ' '], "_"));
    fs::create_dir_all(dir.join("inc")).map_err(|e| e.to_string())?;
    fs::write(dir.join("main.basm"), &c.text).map_err(|e| e.to_string())?;
    for (name, bytes) in &c.files {
        fs::write(dir.join(name), bytes).map_err(|e| e.to_string())?;
    }
    let lib = up.join("basm/lib");
    let run = |bin: &Path, pre: &[&str], out: &str| -> Result<Captured, Error> {
        let _ = fs::remove_file(dir.join(out));
        Command::new(bin)
            .arg0("basm")
            .current_dir(&dir)
            .args(pre)
            .args(["-I", "inc", "-I"])
            .arg(&lib)
            .args(["-o", out, "main.basm"])
            .run_bounded(None, proc::TOOL)
    };
    let got = run(exe, &[], "rust.bm")?;
    if c.semicolon_in_literal {
        let first = run(&oracle.join("plain/basm"), &[], "ref.bm")?;
        let unreadable = first.stderr.ends_with(b"Could not find closing \"\n")
            || first.stderr.ends_with(b"Could not find closing '\n");
        let spelled = crate::literals::twin(&c.text).unwrap_or_default();
        fs::write(dir.join("main.basm"), &spelled).map_err(|e| e.to_string())?;
        let twin = run(&oracle.join("plain/basm"), &[], "ref.bm")?;
        let (a, b) = (fs::read(dir.join("ref.bm")), fs::read(dir.join("rust.bm")));
        let ok = unreadable
            && twin.status.success()
            && got.status.success()
            && match (a, b) {
                (Ok(a), Ok(b)) => {
                    a.len() == b.len()
                        && a.iter()
                            .zip(&b)
                            .all(|(x, y)| x == y || (*x == 0xfe && *y == b';'))
                        && a != b
                }
                _ => false,
            };
        let _ = fs::remove_dir_all(&dir);
        return Ok(if ok {
            Verdict::SemicolonInLiteral
        } else {
            Verdict::Differ(format!(
                "expected the reference to fail on the literal and the port to match its comma twin; reference {:?}, twin {:?}, rust {:?} {:?}",
                String::from_utf8_lossy(&first.stderr),
                twin.status.code(),
                got.status.code(),
                String::from_utf8_lossy(&got.stderr)
            ))
        });
    }
    let want = run(&oracle.join("plain/basm"), &[], "ref.bm")?;
    let verdict = if let Some(expected) = DEFINED_WHERE_REFERENCE_IS_NOT
        .iter()
        .find(|e| e.0 == c.label)
    {
        // The reference result is a host-dependent conversion or a crash; the
        // port's documented rule must hold instead.
        let rust = fs::read(dir.join("rust.bm"))
            .ok()
            .and_then(|b| bm::Program::read(&mut &b[..]).ok());
        match rust {
            Some(p)
                if got.status.success()
                    && p.insts.first().map(|i| i.operand) == Some(expected.1) =>
            {
                Verdict::DocumentedRule
            }
            _ => Verdict::Differ(format!(
                "expected the documented result {:#x}; rust status {:?} stderr {:?}",
                expected.1,
                got.status.code(),
                String::from_utf8_lossy(&got.stderr)
            )),
        }
    } else if want.status.code().is_none() {
        let msg = String::from_utf8_lossy(&got.stderr);
        if got.status.code() == Some(1) && got.stdout.is_empty() && msg.contains(": ERROR: ") {
            Verdict::ReferenceCrash
        } else {
            Verdict::Differ(format!(
                "reference crashed ({:?}); rust status {:?} stderr {msg:?}",
                want.status,
                got.status.code()
            ))
        }
    } else if want.status.success() {
        let (a, b) = (fs::read(dir.join("ref.bm")), fs::read(dir.join("rust.bm")));
        match (a, b) {
            (Ok(a), Ok(b)) if a == b && got.status.success() => Verdict::Same { built: true },
            _ => Verdict::Differ(format!(
                "reference built a file; rust status {:?} stderr {:?}",
                got.status.code(),
                String::from_utf8_lossy(&got.stderr)
            )),
        }
    } else if want.status.code() == got.status.code()
        && want.stdout == got.stdout
        && want.stderr == got.stderr
    {
        Verdict::Same { built: false }
    } else if got.status.code() == Some(1)
        && got.stdout.is_empty()
        && (got.stderr.ends_with(b"is not a number literal\n")
            || got.stderr.ends_with(b"is not a hex literal\n"))
        && want.stderr.starts_with(&got.stderr)
    {
        Verdict::NumberStop
    } else {
        Verdict::Differ(format!(
            "reference {:?} stderr {:?}; rust {:?} stderr {:?}",
            want.status.code(),
            String::from_utf8_lossy(&want.stderr),
            got.status.code(),
            String::from_utf8_lossy(&got.stderr)
        ))
    };
    let _ = fs::remove_dir_all(&dir);
    Ok(verdict)
}

/// Cases whose first operand is defined by the port's rule where the reference
/// is undefined or host-dependent: negative float and NaN to unsigned give 0
/// (the reference's x86-64 build wraps or gives the "integer indefinite"
/// value), and `i64::MIN % -1` is 0 where the reference raises SIGFPE.
const DEFINED_WHERE_REFERENCE_IS_NOT: &[(&str, u64)] = &[
    ("float-neg-to-u", 0),
    ("nan-to-int", 0),
    ("mod-overflow", 0),
];

const SEMICOLON_CASES: &[&str] = &[
    "string-semicolon-quote",
    "semicolon-in-char",
    "semicolon-two-literals",
];

const CRAFTED: &[(&str, &str)] = &[
    ("minimal", "main:\n push 1\n halt\n%entry main\n"),
    ("entry-inline", "%entry main:\n push 69\n halt\n"),
    ("no-entry", "push 1\n"),
    ("two-entries", "%entry a:\n%entry b:\na:\nb:\n halt\n"),
    ("entry-not-binding", "%entry 1\nhalt\n"),
    ("entry-unknown", "%entry nowhere\nhalt\n"),
    ("entry-wrong-type", "%const x = 1\n%entry x\nhalt\n"),
    (
        "arith-u",
        "%entry m:\n push 1 + 2 * 3 - 4\n push 7 / 2\n push 7 % 4\n push 18446744073709551615 + 2\n halt\n",
    ),
    (
        "arith-i",
        "%entry m:\n push Signed_Int(0) - 5\n push Signed_Int(7) / Signed_Int(-2)\n push Signed_Int(-7) % Signed_Int(3)\n halt\n",
    ),
    (
        "arith-f",
        "%entry m:\n push 1.5 + 2.25\n push 7.0 % 2.5\n push 1.0 / 3.0\n push 1.0 / 0.0\n push 0.0 / 0.0\n halt\n",
    ),
    (
        "compare",
        "%entry m:\n push 1 < 2\n push 3 > 4\n push 5 == 5\n push 1.5 < 2.5\n push 'a' == 97\n halt\n",
    ),
    ("compare-bool-op", "%entry m:\n push Bool(1) + 1\n halt\n"),
    (
        "types",
        "%entry m:\n push Float(3)\n push Unsigned_Int(2.9)\n push Signed_Int(3.7)\n push Any(1.5)\n push Mem_Addr(5)\n halt\n",
    ),
    ("type-mismatch", "%entry m:\n push 1 + 1.5\n halt\n"),
    (
        "type-mismatch-ops",
        "%entry m:\n push Float(1) < 2\n halt\n",
    ),
    ("bad-operand-type", "%entry m:\n jmp 1.5\n halt\n"),
    (
        "jmp-label",
        "%entry m:\n jmp m\n jmp_if m\n call m\n halt\n",
    ),
    ("forward-label", "%entry m:\n jmp end\n nop\nend:\n halt\n"),
    (
        "label-arith",
        "%entry m:\n push end - m\n push m + 1\nend:\n halt\n",
    ),
    (
        "const-chain",
        "%const a = b + 1\n%const b = c * 2\n%const c = 5\n%entry m:\n push a\n halt\n",
    ),
    (
        "const-cycle",
        "%const a = b\n%const b = a\n%entry m:\n push a\n halt\n",
    ),
    (
        "const-self",
        "%const a = a + 1\n%entry m:\n push a\n halt\n",
    ),
    ("unknown-binding", "%entry m:\n push nope\n halt\n"),
    ("unknown-function", "%entry m:\n push frob(1)\n halt\n"),
    ("rebind", "%const a = 1\n%const a = 2\n%entry m:\n halt\n"),
    ("rebind-label", "x:\nx:\n%entry x\nhalt\n"),
    ("rebind-const-label", "%const x = 1\nx:\n%entry x\nhalt\n"),
    (
        "string",
        "%const s = \"hello\"\n%entry m:\n push s\n push len(s)\n halt\n",
    ),
    (
        "string-escapes",
        "%const s = \"a\\n\\x41\\0\"\n%entry m:\n push s\n push len(s)\n halt\n",
    ),
    (
        "string-semicolon-quote",
        "%const s = \"a;b\"\n%entry m:\n push s\n push len(s)\n halt\n",
    ),
    ("len-bad", "%entry m:\n push len(5)\n halt\n"),
    ("len-arity", "%entry m:\n push len()\n halt\n"),
    (
        "byte-array",
        "%const a = byte_array(10, 255)\n%entry m:\n push a\n push len(a)\n halt\n",
    ),
    (
        "byte-array-0",
        "%const a = byte_array(0, 1)\n%const b = byte_array(3, 2)\n%entry m:\n push len(a)\n push len(b)\n halt\n",
    ),
    (
        "byte-array-arity",
        "%entry m:\n push byte_array(1)\n halt\n",
    ),
    (
        "int32",
        "%const a = int32(0x12345678)\n%entry m:\n push a\n push len(a)\n halt\n",
    ),
    (
        "int32-wide",
        "%const a = int32(0x123456789abc)\n%entry m:\n push len(a)\n halt\n",
    ),
    (
        "file-missing",
        "%entry m:\n push file(\"nope.txt\")\n halt\n",
    ),
    ("file-not-string", "%entry m:\n push file(1)\n halt\n"),
    (
        "file-relative",
        "%entry m:\n push file(\"data.bin\")\n push len(file(\"data.bin\"))\n halt\n",
    ),
    (
        "native",
        "%native write\n%native putc\n%entry m:\n push 1\n native write\n native putc\n halt\n",
    ),
    (
        "native-dup",
        "%native write\n%native write\n%entry m:\n halt\n",
    ),
    (
        "native-type",
        "%native write\n%entry m:\n push write\n halt\n",
    ),
    ("assert-ok", "%assert 1 == 1\n%entry m:\n halt\n"),
    ("assert-fail", "%assert 1 == 2\n%entry m:\n halt\n"),
    (
        "assert-label",
        "%entry m:\n nop\nend:\n halt\n%assert end - m == 1\n",
    ),
    (
        "assert-first",
        "%assert 0\n%assert 1 + 1.5\n%entry m:\n halt\n",
    ),
    ("error", "%error \"boom\"\n"),
    ("error-escape", "%error \"a\\nb\"\n"),
    (
        "error-in-untaken-if",
        "%if 0\n%error \"no\"\n%end\n%entry m:\n halt\n",
    ),
    (
        "if-true",
        "%entry m:\n%if 1 == 1\n push 1\n%else\n push 2\n%end\n halt\n",
    ),
    (
        "if-false",
        "%entry m:\n%if 1 == 2\n push 1\n%else\n push 2\n%end\n halt\n",
    ),
    (
        "if-elif",
        "%const x = 3\n%entry m:\n%if x == 1\n push 1\n%elif x == 3\n push 3\n%else\n push 9\n%end\n halt\n",
    ),
    ("if-not-bool", "%if 1\n%end\n%entry m:\n halt\n"),
    (
        "if-ambiguous",
        "%entry m:\n%if end > 0\n nop\n%end\nend:\n halt\n",
    ),
    (
        "if-scope-shadow",
        "%const x = 1\n%entry m:\n%if 1 == 1\n%const x = 2\n push x\n%end\n push x\n halt\n",
    ),
    (
        "scope",
        "%const x = 1\n%entry m:\n%scope\n%const x = 2\n push x\n%end\n push x\n halt\n",
    ),
    (
        "scope-label-leak",
        "%entry m:\n%scope\ninner:\n nop\n%end\n jmp inner\n halt\n",
    ),
    (
        "for",
        "%entry m:\n%for i from 0 to 4\n push i\n%end\n halt\n",
    ),
    (
        "for-negative",
        "%entry m:\n%for i from -2 to 2\n push i\n%end\n halt\n",
    ),
    (
        "for-empty",
        "%entry m:\n%for i from 3 to 2\n push i\n%end\n halt\n",
    ),
    (
        "for-nested",
        "%entry m:\n%for i from 0 to 2\n%for j from 0 to 2\n push i * 3 + j\n%end\n%end\n halt\n",
    ),
    (
        "for-label-in-body",
        "%entry m:\n%for i from 0 to 2\nl:\n jmp l\n%end\n halt\n",
    ),
    (
        "for-ambiguous",
        "%entry m:\n%for i from 0 to end\n nop\n%end\nend:\n halt\n",
    ),
    (
        "for-bound-from-const",
        "%const n = 3\n%entry m:\n%for i from 0 to n - 1\n push i\n%end\n halt\n",
    ),
    (
        "for-float-bound",
        "%entry m:\n%for i from 0 to 2.5\n push i\n%end\n halt\n",
    ),
    (
        "macro",
        "%macro push2(a, b)\n push a\n push b\n%end\n%entry m:\n%push2(1, 2)\n%push2(3, 4)\n halt\n",
    ),
    (
        "macro-label",
        "%macro lp(n)\nl:\n push n\n jmp l\n%end\n%entry m:\n%lp(1)\n%lp(2)\n halt\n",
    ),
    (
        "macro-closure",
        "%const x = 1\n%macro show()\n push x\n%end\n%entry m:\n%scope\n%const x = 2\n%show()\n%end\n halt\n",
    ),
    (
        "macro-shadow-param",
        "%const a = 7\n%macro f(a)\n push a\n%end\n%entry m:\n%f(1)\n push a\n halt\n",
    ),
    (
        "macro-arity-few",
        "%macro f(a, b)\n%end\n%entry m:\n%f(1)\n halt\n",
    ),
    (
        "macro-arity-many",
        "%macro f(a)\n%end\n%entry m:\n%f(1, 2, 3)\n halt\n",
    ),
    ("macro-undefined", "%entry m:\n%nope(1)\n halt\n"),
    (
        "macro-redefined",
        "%macro f()\n%end\n%macro f()\n%end\n%entry m:\n halt\n",
    ),
    (
        "macro-dup-param",
        "%macro f(a, a)\n%end\n%entry m:\n%f(1, 2)\n halt\n",
    ),
    (
        "macro-ambiguous-arg",
        "%macro f(a)\n push a\n%end\n%entry m:\n%f(end)\nend:\n halt\n",
    ),
    (
        "macro-calls-macro",
        "%macro a(x)\n push x\n%end\n%macro b(y)\n%a(y + 1)\n%end\n%entry m:\n%b(1)\n halt\n",
    ),
    (
        "macro-recursive",
        "%macro r(n)\n%if n > 0\n push n\n%r(n - 1)\n%end\n%end\n%entry m:\n%r(3)\n halt\n",
    ),
    (
        "macro-in-scope",
        "%entry m:\n%scope\n%macro f()\n push 1\n%end\n%f()\n%end\n%f()\n halt\n",
    ),
    (
        "macro-str-arg",
        "%macro f(s)\n push s\n push len(s)\n%end\n%entry m:\n%f(\"abc\")\n halt\n",
    ),
    ("func-ignored", "%func f(a) = a\n%entry m:\n halt\n"),
    (
        "include",
        "%include \"inc.hasm\"\n%entry m:\n push INC\n halt\n",
    ),
    (
        "include-missing",
        "%include \"nothing.hasm\"\n%entry m:\n halt\n",
    ),
    (
        "include-nested-missing",
        "%include \"outer.hasm\"\n%entry m:\n halt\n",
    ),
    (
        "include-std",
        "%include \"std.hasm\"\n%entry m:\n push 1\n halt\n",
    ),
    (
        "include-twice",
        "%include \"inc.hasm\"\n%include \"inc.hasm\"\n%entry m:\n halt\n",
    ),
    (
        "include-search-order",
        "%include \"dup.hasm\"\n%entry m:\n push WHICH\n halt\n",
    ),
    (
        "include-error-location",
        "%include \"bad.hasm\"\n%entry m:\n halt\n",
    ),
    (
        "include-parse-error",
        "%include \"syntax.hasm\"\n%entry m:\n halt\n",
    ),
    ("include-self", "%include \"main.basm\"\n"),
    (
        "include-label-across",
        "%include \"labels.hasm\"\n%entry m:\n jmp far\n halt\n",
    ),
    ("include-not-string", "%include 5\n"),
    ("empty", ""),
    ("only-comments", "; nothing\n"),
    (
        "program-capacity",
        "%entry m:\n%for i from 0 to 1024\n nop\n%end\n",
    ),
    (
        "program-capacity-ok",
        "%entry m:\n%for i from 1 to 1023\n nop\n%end\n",
    ),
    (
        "memory-capacity",
        "%const a = byte_array(640000, 1)\n%const b = byte_array(1, 1)\n%entry m:\n push a\n push b\n halt\n",
    ),
    (
        "memory-exact",
        "%const a = byte_array(640000, 1)\n%entry m:\n push a\n halt\n",
    ),
    (
        "native-name-long",
        "%native aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n%entry m:\n halt\n",
    ),
    ("div-zero-u", "%entry m:\n push 1 / 0\n halt\n"),
    (
        "mod-zero-i",
        "%entry m:\n push Signed_Int(1) % Signed_Int(0)\n halt\n",
    ),
    (
        "div-overflow",
        "%entry m:\n push Signed_Int(-9223372036854775807 - 1) / Signed_Int(-1)\n halt\n",
    ),
    (
        "mod-overflow",
        "%entry m:\n push Signed_Int(-9223372036854775807 - 1) % Signed_Int(-1)\n halt\n",
    ),
    ("any-arith", "%entry m:\n push Any(1) + Any(2)\n halt\n"),
    ("any-compare", "%entry m:\n push Any(1) == Any(2)\n halt\n"),
    (
        "int-bounds",
        "%entry m:\n push 9223372036854775807 + 1\n push 18446744073709551615\n push -1\n push 0x8000000000000000\n halt\n",
    ),
    (
        "float-to-u-big",
        "%entry m:\n push Unsigned_Int(1e19)\n push Unsigned_Int(9223372036854775808.0)\n halt\n",
    ),
    (
        "float-to-i-big",
        "%entry m:\n push Signed_Int(1e10)\n push Signed_Int(-1e10)\n halt\n",
    ),
    (
        "float-neg-to-u",
        "%entry m:\n push Unsigned_Int(-1.5)\n halt\n",
    ),
    (
        "nan-to-int",
        "%entry m:\n push Unsigned_Int(0.0 / 0.0)\n halt\n",
    ),
    ("bad-number", "%entry m:\n push 1e\n halt\n"),
    (
        "semicolon-in-char",
        "%const c = 'a' ; 'x;'\n%const s = \"';'\"\n%entry m:\n push c\n push s\n halt\n",
    ),
    (
        "semicolon-two-literals",
        "%const s = \"a;b\" ; \"c;d\"\n%const t = \"x;\"\n%entry m:\n push s\n push t\n halt\n",
    ),
    (
        "semicolon-comment-quote",
        "%const s = \"x\" ; it's \"a\n%entry m:\n push s\n halt\n",
    ),
    (
        "semicolon-in-literal-comment",
        "%const s = \"x\" ; \"y;z\"\n%entry m:\n push s\n halt\n",
    ),
];

fn expr_gen(r: &mut Rng, depth: u32, out: &mut String) {
    if depth == 0 || r.below(4) == 0 {
        let leaves = [
            "0",
            "1",
            "2",
            "7",
            "255",
            "0x10",
            "'a'",
            "1.5",
            "2.25",
            "100.0",
            "a",
            "b",
            "f",
            "g",
            "Float(3)",
            "Signed_Int(4)",
            "Unsigned_Int(5.5)",
            "Mem_Addr(1000)",
            "Bool(1)",
            "len(\"abcd\")",
            "18446744073709551615",
            "9223372036854775807",
        ];
        out.push_str(r.pick(&leaves));
        return;
    }
    match r.below(5) {
        0 => {
            out.push('(');
            expr_gen(r, depth - 1, out);
            out.push(')');
        }
        1 => {
            out.push_str(r.pick(&[
                "Float",
                "Signed_Int",
                "Unsigned_Int",
                "Any",
                "Bool",
                "Inst_Addr",
            ]));
            out.push('(');
            expr_gen(r, depth - 1, out);
            out.push(')');
        }
        _ => {
            expr_gen(r, depth - 1, out);
            out.push_str(r.pick(&[" + ", " - ", " * ", " / ", " % ", " < ", " > ", " == "]));
            expr_gen(r, depth - 1, out);
        }
    }
}

/// Well-typed expressions: `u` unsigned, `i` signed, `f` float, `b` bool.
fn typed(r: &mut Rng, kind: char, depth: u32, out: &mut String) {
    let leaf = depth == 0 || r.below(4) == 0;
    match kind {
        'u' if leaf => out.push_str(r.pick(&[
            "0",
            "1",
            "2",
            "7",
            "255",
            "0x10",
            "'a'",
            "'ab'",
            "a",
            "g",
            "len(\"abcd\")",
            "18446744073709551615",
            "9223372036854775807",
        ])),
        'i' if leaf => out.push_str(r.pick(&[
            "Signed_Int(0)",
            "Signed_Int(5)",
            "Signed_Int(-7)",
            "Signed_Int(100)",
            "Signed_Int(-3)",
        ])),
        'f' if leaf => out.push_str(r.pick(&["0.0", "1.5", "2.25", "100.0", "b", "1e10", "3.0"])),
        _ => match (kind, r.below(4)) {
            ('b', _) => {
                let k = r.pick(&['u', 'i', 'f']);
                typed(r, k, depth - 1, out);
                out.push_str(r.pick(&[" < ", " > ", " == "]));
                typed(r, k, depth - 1, out);
            }
            (k, 0) if k != 'f' => {
                out.push_str(if k == 'u' {
                    "Unsigned_Int("
                } else {
                    "Signed_Int("
                });
                // Only small non-negative literals: the reference's cast is
                // undefined for negative or out-of-range floats.
                out.push_str(r.pick(&["0.0", "1.5", "2.25", "100.0", "b", "3.0"]));
                out.push(')');
            }
            ('f', 0) => {
                out.push_str("Float(");
                let k = r.pick(&['u', 'i']);
                typed(r, k, depth - 1, out);
                out.push(')');
            }
            (k, 1) => {
                out.push('(');
                typed(r, k, depth - 1, out);
                out.push(')');
            }
            (k, _) => {
                typed(r, k, depth - 1, out);
                let op = r.pick(&[" + ", " - ", " * ", " / ", " % "]);
                out.push_str(op);
                if op == " / " || op == " % " {
                    // Keep integer divisors away from zero.
                    if k == 'f' {
                        typed(r, k, depth - 1, out);
                    } else {
                        out.push_str(if k == 'u' {
                            "(1 + "
                        } else {
                            "(Signed_Int(1) + "
                        });
                        out.push_str(if k == 'u' { "7)" } else { "Signed_Int(100))" });
                    }
                } else {
                    typed(r, k, depth - 1, out);
                }
            }
        },
    }
}

fn generated(count: usize) -> Vec<Case> {
    (0..count as u64)
        .map(|i| {
            let mut r = Rng(0x5eed_0013 ^ (i + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
            r.next();
            let mut text =
                String::from("%const a = 3\n%const b = 2.5\n%const g = 9\n%entry m:\nf:\n");
            let well_typed = r.below(10) < 7;
            for k in 0..1 + r.below(5) {
                let mut e = String::new();
                if well_typed {
                    let kind = r.pick(&['u', 'u', 'i', 'f', 'b']);
                    typed(&mut r, kind, 4, &mut e);
                    if kind == 'b' {
                        text.push_str(&format!("%if {e}\n push {k}\n%else\n nop\n%end\n"));
                    } else {
                        text.push_str(&format!("%const c{k} = {e}\n push c{k}\n push {e}\n"));
                    }
                    continue;
                }
                expr_gen(&mut r, 4, &mut e);
                match r.below(3) {
                    0 => text.push_str(&format!("%const c{k} = {e}\n push c{k}\n")),
                    1 => text.push_str(&format!(" push {e}\n")),
                    _ => text.push_str(&format!("%if {e}\n push {k}\n%else\n nop\n%end\n")),
                }
            }
            text.push_str(" halt\n");
            case(format!("gen-{i}"), text)
        })
        .collect()
}

fn corpus(up: &Path) -> Result<(Vec<Case>, usize, usize), Error> {
    let mut v = Vec::new();
    let basm = up.join("basm");
    for dir in ["test/cases", "examples"] {
        let mut paths: Vec<_> = fs::read_dir(basm.join(dir))
            .map_err(|e| e.to_string())?
            .map(|e| e.map(|e| e.path()))
            .collect::<Result<_, _>>()
            .map_err(|e: std::io::Error| e.to_string())?;
        paths.sort();
        for p in paths {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if name.ends_with(".basm") || name.ends_with(".ignored") {
                v.push(case(
                    format!("upstream-{name}"),
                    fs::read(&p).map_err(|e| e.to_string())?,
                ));
            }
        }
    }
    let upstream = v.len();
    for (name, text) in CRAFTED {
        let mut c = case(*name, text);
        c.files = vec![
            ("data.bin", b"0123456789".to_vec()),
            ("inc/inc.hasm", b"%const INC = 42\n".to_vec()),
            (
                "inc/outer.hasm",
                b"%include \"nothing-inside.hasm\"\n".to_vec(),
            ),
            ("inc/dup.hasm", b"%const WHICH = 1\n".to_vec()),
            ("dup.hasm", b"%const WHICH = 2\n".to_vec()),
            ("inc/bad.hasm", b"\n\n%error \"in include\"\n".to_vec()),
            ("inc/syntax.hasm", b"push 1\n%bogus\n".to_vec()),
            ("inc/labels.hasm", b"far:\n nop\n".to_vec()),
        ];
        c.semicolon_in_literal = SEMICOLON_CASES.contains(name);
        v.push(c);
    }
    let crafted = v.len() - upstream;
    v.extend(generated(1500));
    Ok((v, upstream, crafted))
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let exe = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("basm");
    if !exe.exists() {
        return Err(format!(
            "{} not found; run `cargo build --workspace` with the same profile first",
            exe.display()
        )
        .into());
    }
    let tmp = oracle.join("tmp-asm");
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let (cases, upstream, crafted) = corpus(up)?;
    let results = parallel(&cases, |c| run_case(up, oracle, &tmp, &exe, c));
    let (mut built, mut errors, mut crashes, mut number_stops, mut semicolons, mut documented) =
        (0, 0, 0, 0, 0, 0);
    let mut failures = Vec::new();
    for (c, r) in cases.iter().zip(results) {
        match r? {
            Verdict::Same { built: true } => built += 1,
            Verdict::Same { built: false } => errors += 1,
            Verdict::ReferenceCrash => crashes += 1,
            Verdict::NumberStop => number_stops += 1,
            Verdict::DocumentedRule => documented += 1,
            Verdict::SemicolonInLiteral => semicolons += 1,
            Verdict::Differ(d) => failures.push(format!(
                "{}: {d}\n---\n{}",
                c.label,
                String::from_utf8_lossy(&c.text)
            )),
        }
    }
    for f in failures.iter().take(25) {
        println!("FAIL {f}");
    }
    println!(
        "{} programs ({upstream} upstream, {crafted} crafted, {} generated): {built} byte-identical .bm files, {errors} identical diagnostics (stdout, stderr, status), {crashes} reference crashes answered by a diagnostic, {number_stops} intentional number-stop and {semicolons} intentional semicolon-in-literal and {documented} documented-rule differences; {} disagreements",
        cases.len(),
        cases.len() - upstream - crafted,
        failures.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}
