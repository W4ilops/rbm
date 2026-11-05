//! The NASM backend end to end on Linux x86-64. Every program goes through
//! four pipelines: reference `basm` -> reference `bme`, Rust `basm` -> Rust
//! `bme`, reference `basm -t nasm-linux-x86-64` -> `nasm` -> `ld` -> run, and
//! the same with the Rust `basm`. The two assemblers must write identical
//! text and the two emulators and the two native executables must agree;
//! the Rust-generated native result must equal the VM result unless the
//! program is listed with the exact behaviour (exit status or signal, output
//! words) of both the VM and the native program; any other result, a crash
//! included, fails. The C and Rust texts must be identical except in the
//! instructions the Rust backend deliberately corrects (`explain_text`).
//! The other targets are generated and compared the same way, and their
//! objects are only syntax-checked where `nasm` knows the format.

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::proc::{self, Bounded, Captured, Error};
use crate::{case_names, check_upstream};

/// Programs on which the reference and the Rust emulators differ on purpose
/// (the reference's behaviour there is undefined C).
const EMULATORS_DIFFER: &[&str] = &[
    "conversions",
    "convert-f2i",
    "convert-f2u",
    "shift-64",
    "shift-70",
    "divi-min",
    "modi-min",
];

const HEADER: &str = "%native write\n%const buf = byte_array(8, 0)\n%const m = byte_array(16, 0)\n\
%macro out()\n push buf\n swap 1\n write64\n push buf\n push 8\n native write\n%end\n%entry main:\n";

/// Program bodies that print words with `%out()`.
const PROGRAMS: &[(&str, &str)] = &[
    ("int-arith", "
 push 0xffffffffffffffff\n push 2\n plusi\n%out()
 push 1\n push 2\n minusi\n%out()
 push 0x7fffffffffffffff\n push 3\n multi\n%out()
 push 0xffffffffffffffff\n push 0xffffffffffffffff\n multu\n%out()
 push 100\n push 7\n divu\n%out()\n push 100\n push 7\n modu\n%out()
 push 100\n push 7\n divi\n%out()\n push 100\n push 7\n modi\n%out()
 push 0xffffffffffffffff\n push 10\n divu\n%out()
 push 0x8000000000000000\n push 2\n divu\n%out()\n"),
    ("int-compare", "
 push 0xffffffffffffffff\n push 1\n lti\n%out()\n push 0xffffffffffffffff\n push 1\n ltu\n%out()
 push 0xffffffffffffffff\n push 1\n gti\n%out()\n push 0xffffffffffffffff\n push 1\n gtu\n%out()
 push 5\n push 5\n eqi\n%out()\n push 5\n push 5\n nei\n%out()\n push 5\n push 5\n lei\n%out()
 push 5\n push 6\n gei\n%out()\n push 5\n push 6\n equ\n%out()\n push 5\n push 6\n neu\n%out()
 push 5\n push 5\n leu\n%out()\n push 6\n push 5\n geu\n%out()\n"),
    ("float-arith", "
 push 1.5\n push 2.25\n plusf\n%out()\n push 1.0\n push 2.5\n minusf\n%out()
 push 1.5\n push 4.0\n multf\n%out()\n push 1.0\n push 4.0\n divf\n%out()
 push 1.0\n push 0.0\n divf\n%out()\n push 0.0\n push 0.0\n minusf\n%out()
 push 1.5\n push 1.5\n eqf\n%out()\n push 1.5\n push 2.5\n ltf\n%out()\n push 1.5\n push 2.5\n gef\n%out()
 push 2.5\n push 1.5\n gtf\n%out()\n push 1.5\n push 1.5\n lef\n%out()\n push 1.5\n push 2.5\n nef\n%out()\n"),
    ("bits", "
 push 0xff00ff\n push 0x0ff0f0\n andb\n%out()\n push 0xff00ff\n push 0x0ff0f0\n orb\n%out()
 push 0xff00ff\n push 0x0ff0f0\n xor\n%out()\n push 0xff00ff\n notb\n%out()
 push 3\n push 4\n shl\n%out()\n push 0x8000000000000000\n push 63\n shr\n%out()
 push 0\n not\n%out()\n push 5\n not\n%out()\n"),
    ("memory", "
 push m\n push 0xfedcba9876543280\n write64
 push m\n read8i\n%out()\n push m\n read8u\n%out()\n push m\n read16i\n%out()\n push m\n read16u\n%out()
 push m\n read32i\n%out()\n push m\n read32u\n%out()\n push m\n read64i\n%out()\n push m\n read64u\n%out()
 push m\n push 0x1ffff\n write16\n push m\n read64u\n%out()
 push m\n push 0x1ff\n write8\n push m\n read64u\n%out()
 push m\n push 0x123456789\n write32\n push m\n read64u\n%out()\n"),
    ("stack", "
 push 1\n push 2\n push 3\n dup 2\n%out()\n drop\n swap 1\n%out()\n%out()\n"),
    ("conversions", "
 push 7\n i2f\n%out()\n push 0xffffffffffffffff\n i2f\n%out()
 push 0xffffffffffffffff\n u2f\n%out()\n push 0x8000000000000000\n u2f\n%out()\n push 3\n u2f\n%out()
 push 0x8000000000000401\n u2f\n%out()
 push -2.9\n f2i\n%out()\n push 10000000000.0\n f2i\n%out()\n push 3.7\n f2u\n%out()
 push 9223372036854775808.0\n f2u\n%out()\n push 12297829382473033728.0\n f2u\n%out()
 push -1.0\n f2u\n%out()\n"),
    ("control", "
 push 0\n push 10\nloop:\n dup 0\n not\n jmp_if done\n dup 0\n swap 2\n plusi\n swap 1\n push 1\n minusi\n jmp loop\ndone:\n drop\n%out()
 push 20\n call double\n%out()\n push 21\n call double\n%out()\n halt\ndouble:\n swap 1\n dup 0\n plusi\n swap 1\n ret\n"),
    ("unsupported-native", "%native external\n push 0\n push 0\n native external\n"),
];

/// How a native program ends.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Exit {
    Code(i32),
    Signal(i32),
}

/// A program on which the native code is allowed to differ from the VM, with
/// the exact behaviour of both. The VM output is empty or the words printed
/// before its fault.
/// How a program ends and the words it printed.
type Outcome = (Exit, &'static [u64]);

struct Known {
    why: &'static str,
    vm: Outcome,
    native: Outcome,
}

const SIGFPE: i32 = 8;
const SIGSEGV: i32 = 11;
const MIN: u64 = 1 << 63;

/// Programs that the VM faults on and the native code cannot check, or that
/// differ for another stated reason. Anything else is an error.
fn known(name: &str) -> Option<Known> {
    let (why, vm, native): (&'static str, Outcome, Outcome) = match name {
        "div-by-zero" => (
            "unsigned division by zero is SIGFPE; the VM reports ERR_DIV_BY_ZERO",
            (Exit::Code(1), &[]),
            (Exit::Signal(SIGFPE), &[]),
        ),
        "divi-by-zero" => (
            "signed division by zero is SIGFPE",
            (Exit::Code(1), &[]),
            (Exit::Signal(SIGFPE), &[]),
        ),
        "modi-by-zero" => (
            "signed remainder by zero is SIGFPE",
            (Exit::Code(1), &[]),
            (Exit::Signal(SIGFPE), &[]),
        ),
        "divi-min" => (
            "MIN / -1: the VM faults with ERR_ARITHMETIC_OVERFLOW, idiv traps",
            (Exit::Code(1), &[]),
            (Exit::Signal(SIGFPE), &[]),
        ),
        "shift-64" => (
            "the VM faults on a shift count of 64 or more, the native shift takes it modulo 64",
            (Exit::Code(1), &[]),
            (Exit::Code(0), &[1]),
        ),
        "shift-70" => (
            "as shift-64: 70 is taken as 6",
            (Exit::Code(1), &[]),
            (Exit::Code(0), &[64]),
        ),
        "stack-underflow" => (
            "the native stack is unchecked: `drop` on an empty stack goes on",
            (Exit::Code(1), &[]),
            (Exit::Code(0), &[1]),
        ),
        "memory-range" => (
            "the native memory access is unchecked: address 0x10000000 is unmapped",
            (Exit::Code(1), &[]),
            (Exit::Signal(SIGSEGV), &[]),
        ),
        "ret-no-call" => (
            "`ret` without `call` unwinds a native frame that does not exist",
            (Exit::Code(1), &[]),
            (Exit::Signal(SIGSEGV), &[]),
        ),
        "fall-off-end" => (
            "the VM faults after the last instruction; the native code executes the final `ret`",
            (Exit::Code(1), &[5]),
            (Exit::Signal(SIGSEGV), &[5]),
        ),
        _ => return None,
    };
    Some(Known { why, vm, native })
}

/// Words printed by `%out()`, as the program wrote them.
fn words(out: &[u8]) -> Vec<u64> {
    out.chunks(8)
        .map(|c| {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            u64::from_le_bytes(w)
        })
        .collect()
}

fn exit_of(c: &Captured) -> Exit {
    match std::os::unix::process::ExitStatusExt::signal(&c.status) {
        Some(sig) => Exit::Signal(sig),
        None => Exit::Code(c.status.code().unwrap_or(-1)),
    }
}

/// Programs written out in Rust: operand matrices that would be tedious as
/// literals. The VM is the reference for all of them.
fn generated() -> Vec<(String, String)> {
    let mut v = Vec::new();
    let out = "%out()\n";

    let ints: [(i64, i64); 12] = [
        (-7, 2),
        (7, -2),
        (-7, -2),
        (-1, 1),
        (0, -5),
        (7, 2),
        (i64::MIN, 2),
        (i64::MIN, 1),
        (i64::MAX, -1),
        (-1, i64::MIN),
        (i64::MIN, i64::MIN),
        (5, 1),
    ];
    let mut body = String::new();
    for (a, b) in ints {
        for op in ["divi", "modi"] {
            body += &format!(" push {}\n push {}\n {op}\n{out}", a as u64, b as u64);
        }
    }
    for (a, b) in [
        (0x8000000000000001u64, 3u64),
        (u64::MAX, MIN),
        (MIN, 2),
        (u64::MAX, 1),
        (0, 9),
    ] {
        for op in ["divu", "modu"] {
            body += &format!(" push {a}\n push {b}\n {op}\n{out}");
        }
    }
    v.push(("signed-division".into(), body));
    v.push((
        "modi-min".into(),
        format!(" push {MIN}\n push {}\n modi\n{out}", u64::MAX),
    ));
    v.push((
        "divi-min".into(),
        format!(" push {MIN}\n push {}\n divi\n{out}", u64::MAX),
    ));
    v.push((
        "divi-by-zero".into(),
        format!(" push 5\n push 0\n divi\n{out}"),
    ));
    v.push((
        "modi-by-zero".into(),
        format!(" push 5\n push 0\n modi\n{out}"),
    ));

    // Every float comparison on every ordered pair of: NaN, +inf, -inf, +0,
    // -0, 1.0 and the smallest subnormal (the word 1).
    let floats: [(&str, &str); 7] = [
        ("nan", " push 0.0\n push 0.0\n divf\n"),
        ("pinf", " push 1.0\n push 0.0\n divf\n"),
        ("ninf", " push -1.0\n push 0.0\n divf\n"),
        ("pzero", " push 0.0\n"),
        ("nzero", " push -0.0\n"),
        ("one", " push 1.0\n"),
        ("subnormal", " push 1\n"),
    ];
    for op in ["eqf", "nef", "ltf", "lef", "gtf", "gef"] {
        let mut body = String::new();
        for (_, a) in floats {
            for (_, b) in floats {
                body += &format!("{a}{b} {op}\n{out}");
            }
        }
        v.push((format!("fcmp-{op}"), body));
    }

    // Equal operands of the ordered integer comparisons.
    let mut body = String::new();
    for (a, b) in [
        ("5", "5"),
        ("0xffffffffffffffff", "0xffffffffffffffff"),
        ("0x8000000000000000", "0x8000000000000000"),
    ] {
        for op in ["gei", "lei", "geu", "leu", "eqi", "equ"] {
            body += &format!(" push {a}\n push {b}\n {op}\n{out}");
        }
    }
    v.push(("int-equal".into(), body));

    // Conversions around 2^63 and 2^64, negatives, infinities and NaN.
    let values = [
        " push 0.0\n push 0.0\n divf\n",
        " push 1.0\n push 0.0\n divf\n",
        " push -1.0\n push 0.0\n divf\n",
        " push 0.0\n",
        " push -0.0\n",
        " push 1.5\n",
        " push -1.5\n",
        " push 0.9\n",
        " push -0.9\n",
        " push 9223372036854775808.0\n",
        " push 9223372036854774784.0\n",
        " push -9223372036854775808.0\n",
        " push -9223372036854777856.0\n",
        " push 18446744073709551616.0\n",
        " push 18446744073709549568.0\n",
        " push 1e19\n",
        " push 1e300\n",
        " push -1e300\n",
    ];
    for op in ["f2i", "f2u"] {
        let mut body = String::new();
        for x in values {
            body += &format!("{x} {op}\n{out}");
        }
        v.push((format!("convert-{op}"), body));
    }

    // Sign and zero extension of narrow reads, and narrowing writes.
    v.push((
        "narrow-memory".into(),
        format!(
            " push m\n push 0xfedcba9880008080\n write64\n{}",
            ["read8i", "read8u", "read16i", "read16u", "read32i", "read32u"]
                .iter()
                .map(|r| format!(" push m\n {r}\n{out}"))
                .collect::<String>()
                + &format!(
                    " push m\n push 0xffff8001\n write16\n push m\n read64u\n{out} push m\n push 0xffffffff80000001\n write32\n push m\n read64u\n{out}"
                )
        ),
    ));
    v.push(("shift-64".into(), format!(" push 1\n push 64\n shl\n{out}")));
    v.push(("shift-70".into(), format!(" push 1\n push 70\n shl\n{out}")));
    v.push(("stack-underflow".into(), format!(" drop\n push 1\n{out}")));
    v.push((
        "memory-range".into(),
        format!(" push 0x10000000\n read8u\n{out}"),
    ));
    v.push(("ret-no-call".into(), " push 7\n ret\n".into()));
    v
}

/// Full sources of programs that fault, or sit right at the edge of faulting.
/// They run only in checked form: the unchecked native code would crash or go
/// on. The VM is the reference for every one of them.
fn faults() -> Vec<(String, String)> {
    use bm::Op;
    let mut v: Vec<(String, String)> = Vec::new();
    let out = "%out()\n";
    // A body starting with U+0001 is a whole source after `%native write`;
    // any other gets the usual header (and a `halt` of its own).
    let mut add = |name: String, body: String| {
        let text = match body.strip_prefix('\u{1}') {
            Some(raw) => format!("%native write\n{raw}"),
            None => format!("{HEADER}{body}"),
        };
        v.push((name, text));
    };
    // Too few operands, for every opcode that takes any.
    for op in Op::ALL {
        let def = op.def();
        if def.input.is_empty()
            || matches!(
                op,
                Op::Push | Op::Dup | Op::Swap | Op::Jmp | Op::JmpIf | Op::Call | Op::Native
            )
        {
            continue;
        }
        for have in 0..def.input.len() {
            add(
                format!("underflow-{}-{have}", def.name),
                format!(
                    " push 9\n{out}{} {}\n halt\n",
                    " push 1\n".repeat(have),
                    def.name
                ),
            );
        }
    }
    // The edges of the stack.
    // A loop fills the stack to 1000 words (the program has room for 1024
    // instructions only); straight pushes do the rest.
    let fill = " push 999\nfill:\n push 1\n swap 1\n push 1\n minusi\n dup 0\n jmp_if fill\n";
    let full = format!("{fill}{}", " push 1\n".repeat(24));
    add("stack-1000".into(), format!("{fill} halt\n"));
    add("stack-1024".into(), format!("{full} halt\n"));
    add("stack-1025".into(), format!("{full} push 1\n halt\n"));
    add("stack-full-dup".into(), format!("{full} dup 0\n halt\n"));
    add(
        "stack-full-dup-far".into(),
        format!("{full} dup 5000\n halt\n"),
    );
    add(
        "stack-full-dup-last".into(),
        format!("{fill}{} dup 1022\n halt\n", " push 1\n".repeat(23)),
    );
    add(
        "stack-full-call".into(),
        format!("{full} call f\n halt\nf:\n ret\n"),
    );
    add(
        "stack-full-swap".into(),
        format!("{full} swap 1023\n push 2\n halt\n"),
    );
    add(
        "stack-full-swap-far".into(),
        format!("{full} swap 1024\n halt\n"),
    );
    add(
        "recursion".into(),
        format!("{out} call f\n halt\nf:\n call f\n ret\n"),
    );
    for (name, body) in [
        ("dup-empty", " dup 0\n"),
        ("dup-reach", " push 7\n push 8\n push 9\n dup 2\n%out()\n"),
        ("dup-past", " push 7\n push 8\n push 9\n dup 3\n%out()\n"),
        ("dup-far", " push 7\n dup 100000\n"),
        ("dup-huge", " push 7\n dup 0xffffffffffffffff\n"),
        ("swap-empty", " swap 0\n"),
        ("swap-self", " push 7\n swap 0\n%out()\n"),
        ("swap-past", " push 7\n swap 1\n"),
        ("swap-reach", " push 7\n push 8\n swap 1\n%out()\n%out()\n"),
        ("swap-huge", " push 7\n swap 0xffffffffffffffff\n"),
        ("drop-twice", " push 7\n drop\n drop\n"),
        ("ret-empty", " ret\n"),
        ("jmp-if-empty", " jmp_if main\n"),
    ] {
        add(name.to_string(), format!("{body} halt\n"));
    }
    // Division and shifts.
    for op in ["divu", "divi", "modu", "modi"] {
        for (tag, a, b) in [
            ("zero", "5", "0"),
            ("zero-dividend", "0", "0"),
            ("zero-high", "0xffffffffffffffff", "0"),
            ("one", "5", "1"),
        ] {
            add(
                format!("{op}-{tag}"),
                format!(" push 3\n{out} push {a}\n push {b}\n {op}\n{out} halt\n"),
            );
        }
        add(
            format!("{op}-one-operand"),
            format!(" push 0\n {op}\n halt\n"),
        );
    }
    for op in ["divi", "modi"] {
        add(
            format!("{op}-min-by-minus-one"),
            format!(" push {MIN}\n push 0xffffffffffffffff\n {op}\n{out} halt\n"),
        );
        add(
            format!("{op}-minus-one"),
            format!(" push 7\n push 0xffffffffffffffff\n {op}\n{out} halt\n"),
        );
    }
    for op in ["shl", "shr"] {
        for n in [
            "0",
            "1",
            "63",
            "64",
            "65",
            "255",
            "256",
            "0x100000000",
            "0xffffffffffffffff",
        ] {
            add(
                format!("{op}-{n}"),
                format!(" push 0x8000000000000001\n push {n}\n {op}\n{out} halt\n"),
            );
        }
    }
    // Memory: every width at the edges of the 640000-byte image.
    for (op, w) in [
        ("read8i", 1u64),
        ("read8u", 1),
        ("read16i", 2),
        ("read16u", 2),
        ("read32i", 4),
        ("read32u", 4),
        ("read64i", 8),
        ("read64u", 8),
    ] {
        for (tag, addr) in [
            ("first", 0u64),
            ("last", 640000 - w),
            ("past", 640000 - w + 1),
            ("end", 640000),
            ("high", 0x8000000000000000),
            ("wrap", u64::MAX - w + 2),
            ("max", u64::MAX),
        ] {
            add(
                format!("{op}-{tag}"),
                format!(" push {addr}\n {op}\n{out} halt\n"),
            );
        }
    }
    for (op, w) in [
        ("write8", 1u64),
        ("write16", 2),
        ("write32", 4),
        ("write64", 8),
    ] {
        for (tag, addr) in [
            ("first", 0u64),
            ("last", 640000 - w),
            ("past", 640000 - w + 1),
            ("end", 640000),
            ("wrap", u64::MAX - w + 2),
            ("max", u64::MAX),
        ] {
            add(
                format!("{op}-{tag}"),
                format!(" push {addr}\n push 0x1122334455667788\n {op}\n push 5\n{out} halt\n"),
            );
        }
        add(
            format!("{op}-one-operand"),
            format!(" push 5\n {op}\n halt\n"),
        );
    }
    for (tag, addr, count) in [
        ("empty", 0u64, 0u64),
        ("small", 100, 5),
        ("edge", 639000, 999),
        ("edge-end", 639999, 0),
        ("past", 639000, 1000),
        ("past-by-one", 639999, 1),
        ("addr-end", 640000, 0),
        ("addr-past", 640001, 0),
        ("count-huge", 0, u64::MAX),
        ("addr-huge", u64::MAX, 2),
        ("both-huge", u64::MAX, u64::MAX),
        ("wrap-to-small", u64::MAX, 5),
    ] {
        add(
            format!("write-native-{tag}"),
            format!(" push {addr}\n push {count}\n native write\n halt\n"),
        );
    }
    add(
        "write-native-one-operand".into(),
        " push 5\n native write\n halt\n".into(),
    );
    add(
        "native-id-past".into(),
        " push 9\n%out()\n native Native_ID(5)\n halt\n".into(),
    );
    add(
        "native-id-equal".into(),
        " native Native_ID(1)\n halt\n".into(),
    );
    // Jumps, calls and returns.
    for (name, body) in [
        ("jmp-end", " jmp end\n halt\nend:\n"),
        ("jmp-far", " jmp Inst_Addr(5000)\n halt\n"),
        ("jmp-if-end-taken", " push 1\n jmp_if end\n halt\nend:\n"),
        (
            "jmp-if-end-not-taken",
            " push 9\n%out()\n push 0\n jmp_if end\n halt\nend:\n",
        ),
        (
            "jmp-if-far-taken",
            " push 2\n jmp_if Inst_Addr(5000)\n halt\n",
        ),
        ("call-end", " call end\n halt\nend:\n"),
        ("call-far", " call Inst_Addr(5000)\n halt\n"),
        ("ret-to-len", " push 3\n ret\n halt\n"),
        ("ret-to-last", " push 2\n ret\n halt\n"),
        ("ret-past", " push 4\n ret\n halt\n"),
        ("ret-huge", " push 0xffffffffffffffff\n ret\n halt\n"),
        ("ret-high", " push 0x2000000000000000\n ret\n halt\n"),
        (
            "ret-computed",
            " push 3\n ret\n halt\n push 7\n%out()\n halt\n",
        ),
        (
            "call-ret",
            " call f\n push 4\n%out()\n halt\nf:\n push 3\n%out()\n ret\n",
        ),
        (
            "call-pops-stack-ret",
            " call f\n halt\nf:\n dup 0\n push 1\n plusi\n swap 1\n drop\n ret\n",
        ),
    ] {
        add(name.to_string(), body.to_string());
    }
    add(
        "fall-off-end-checked".into(),
        "\u{1}%entry main:\n push 1\n".into(),
    );
    add(
        "entry-at-end".into(),
        "\u{1} push 1\n halt\n%entry main:\n".into(),
    );
    add("entry-only".into(), "\u{1}%entry main:\n".into());
    add(
        "entry-last-inst".into(),
        "\u{1} push 1\n%entry main:\n halt\n".into(),
    );
    v
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Target {
    Linux,
    Nasm(bool), // Windows
    Gas,
}

/// Opcode comments of the instructions whose lowering the Rust backend
/// corrects (the reference labels `f2u` as `f2i`), per kind of text.
fn corrected_ops(kind: Target) -> &'static [&'static str] {
    match kind {
        Target::Linux | Target::Nasm(false) => &["divi", "modi", "eqf", "nef", "ltf", "lef", "f2i"],
        Target::Nasm(true) => &[
            "divi",
            "modi",
            "eqf",
            "nef",
            "ltf",
            "lef",
            "f2i",
            "halt",
            "native write",
        ],
        Target::Gas => &["ltf", "lef", "f2i / f2u"],
    }
}

/// The reference text and the Rust text must be identical instruction by
/// instruction, except for the instructions in `corrected_ops`, and in the
/// data lines the fixes add or widen. Returns the corrected opcodes found.
pub(crate) fn explain_text(
    reference: &[u8],
    rust: &[u8],
    kind: Target,
) -> Result<Vec<String>, String> {
    let split = |text: &[u8]| -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let lines: Vec<Vec<u8>> = text.split(|&b| b == b'\n').map(<[u8]>::to_vec).collect();
        let data = lines
            .iter()
            .position(|l| l == b"segment .data" || l == b"    .data")
            .unwrap_or(lines.len());
        let (head, tail) = lines.split_at(data);
        (head.to_vec(), tail.to_vec())
    };
    let blocks = |head: &[Vec<u8>]| -> Vec<Vec<Vec<u8>>> {
        let mut out: Vec<Vec<Vec<u8>>> = vec![Vec::new()];
        for l in head {
            if l.starts_with(b"inst_") {
                out.push(Vec::new());
            }
            out.last_mut().unwrap().push(l.clone());
        }
        out
    };
    // arm64: the saved stack pointer is loaded and stored as 64 bits.
    let original = rust;
    let rust = if kind == Target::Gas {
        String::from_utf8_lossy(rust)
            .replace("    ldr x0, [x9]\n", "    ldr w0, [x9]\n")
            .replace("    str x0, [x9]\n", "    str w0, [x9]\n")
            .into_bytes()
    } else {
        rust.to_vec()
    };
    let widened = kind == Target::Gas && rust != original;
    let ((rh, rt), (uh, ut)) = (split(reference), split(&rust));
    let (rb, ub) = (blocks(&rh), blocks(&uh));
    if rb.len() != ub.len() {
        return Err(format!(
            "{} instruction blocks against {}",
            rb.len(),
            ub.len()
        ));
    }
    let mut changed = Vec::new();
    for (i, (a, b)) in rb.iter().zip(&ub).enumerate() {
        if a == b {
            continue;
        }
        let name = a
            .iter()
            .find_map(|l| {
                let t = String::from_utf8_lossy(l).trim().to_string();
                t.strip_prefix(";; ")
                    .or_else(|| t.strip_prefix("// "))
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let name = name
            .split(' ')
            .take(if name.starts_with("native") { 2 } else { 1 })
            .collect::<Vec<_>>()
            .join(" ");
        let name = if name == "f2i" && kind == Target::Gas {
            "f2i / f2u".to_string()
        } else {
            name
        };
        if !corrected_ops(kind).contains(&name.as_str()) {
            return Err(format!(
                "block {i} (`{name}`) differs and is not a corrected instruction"
            ));
        }
        changed.push(name);
    }
    // Data: the Windows `bytes_written` word and the 64-bit arm64 `stack_top`.
    let fixed: Vec<Vec<u8>> = ut
        .iter()
        .filter(|l| !l.starts_with(b"bytes_written:"))
        .cloned()
        .map(|l| {
            if l == b"stack_top: .quad stack" {
                b"stack_top: .word stack".to_vec()
            } else {
                l
            }
        })
        .collect();
    if fixed != rt {
        return Err("the data section differs".into());
    }
    if widened || fixed != ut {
        changed.push("saved stack pointer and data".into());
    }
    Ok(changed)
}

fn exec(bin: &str, cwd: &Path, args: &[&str]) -> Result<Captured, Error> {
    let name = Path::new(bin).file_name().unwrap().to_owned();
    Command::new(bin)
        .arg0(name)
        .args(args)
        .current_dir(cwd)
        .run_bounded(None, proc::TOOL)
}

#[derive(Default)]
struct Stages {
    generated: usize,
    objects: usize,
    linked: usize,
    executed: usize,
}

/// `.asm` text through `nasm` and `ld` and the executable's result.
fn native_run(
    basm: &Path,
    cwd: &Path,
    src: &str,
    stem: &str,
    lib: &str,
    checked: bool,
    stages: &mut Stages,
) -> Result<Result<Captured, String>, Error> {
    let (asm, obj, exe) = (format!("{stem}.asm"), format!("{stem}.o"), stem.to_string());
    let mut args = vec!["-I", lib, "-t", "nasm-linux-x86-64", "-o", &asm, src];
    if checked {
        args.push("-checked");
    }
    let gen_ = exec(basm.to_str().unwrap(), cwd, &args)?;
    if !gen_.status.success() {
        return Ok(Err(String::from_utf8_lossy(&gen_.stderr).into_owned()));
    }
    stages.generated += 1;
    let n = exec("nasm", cwd, &["-f", "elf64", &asm, "-o", &obj])?;
    if !n.status.success() {
        return Ok(Err(format!("nasm: {}", String::from_utf8_lossy(&n.stderr))));
    }
    stages.objects += 1;
    let l = exec("ld", cwd, &[&obj, "-o", &exe])?;
    if !l.status.success() {
        return Ok(Err(format!("ld: {}", String::from_utf8_lossy(&l.stderr))));
    }
    stages.linked += 1;
    // A native program that does not stop is a failure of that program, not
    // of the whole suite.
    let r = match exec(cwd.join(&exe).to_str().unwrap(), cwd, &[]) {
        Err(Error::Timeout(why)) => return Ok(Err(format!("timeout: {why}"))),
        r => r?,
    };
    stages.executed += 1;
    Ok(Ok(r))
}

pub fn run(up: &Path, oracle: &Path) -> Result<bool, Error> {
    check_upstream(up, oracle)?;
    let rust: PathBuf = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .unwrap()
        .to_owned();
    let c = oracle.join("plain");
    let dir = oracle.join("tmp-nasm");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let basm_dir = up.join("basm");
    let lib = basm_dir.join("lib");
    let lib = lib.to_str().unwrap();

    let mut programs: Vec<(String, PathBuf, Option<String>)> = Vec::new();
    for name in case_names(&basm_dir.join("test/cases"))? {
        let expected =
            fs::read_to_string(basm_dir.join(format!("test/outputs/{name}.expected.out"))).ok();
        programs.push((
            name.clone(),
            basm_dir.join(format!("test/cases/{name}.basm")),
            expected,
        ));
    }
    let own = PROGRAMS
        .iter()
        .map(|(n, b)| (n.to_string(), b.to_string()))
        .chain(generated())
        .chain([("fall-off-end".to_string(), " push 5\n%out()\n".to_string())]);
    for (name, body) in own {
        let path = dir.join(format!("{name}.basm"));
        let end = if name == "fall-off-end" {
            ""
        } else {
            " halt\n"
        };
        fs::write(&path, format!("{HEADER}{body}{end}")).map_err(|e| e.to_string())?;
        programs.push((name, path, None));
    }

    let mut failures = Vec::new();
    let (mut stages_c, mut stages_r, mut stages_k) =
        (Stages::default(), Stages::default(), Stages::default());
    let mut checked_same = 0;
    let mut fault_kinds: std::collections::BTreeMap<String, usize> = Default::default();
    let (mut vm_same, mut known_seen, mut unsupported) = (0, 0, 0);
    let (mut corrected, mut reference_wrong) = (0, 0);
    for (name, src, expected) in &programs {
        let known = known(name);
        let src = src.to_str().unwrap();
        let cwd = &basm_dir;
        let bm = |who: &Path, tag: &str| -> Result<(String, Captured), Error> {
            let out = dir.join(format!("{name}.{tag}.bm"));
            let a = exec(
                who.join("basm").to_str().unwrap(),
                cwd,
                &["-I", lib, "-o", out.to_str().unwrap(), src],
            )?;
            Ok((String::from_utf8_lossy(&a.stderr).into_owned(), a))
        };
        let (c_err, c_bm) = bm(&c, "c")?;
        if !c_bm.status.success() {
            failures.push(format!("{name}: reference basm failed: {c_err}"));
            continue;
        }
        let (_, _) = bm(&rust, "r")?;
        let vm = |who: &Path, tag: &str| {
            exec(
                who.join("bme").to_str().unwrap(),
                cwd,
                &[dir.join(format!("{name}.{tag}.bm")).to_str().unwrap()],
            )
        };
        let (vm_c, vm_r) = (vm(&c, "c")?, vm(&rust, "r")?);
        let differ = EMULATORS_DIFFER.contains(&name.as_str());
        if differ
            == ((vm_c.status.code(), &vm_c.stdout, &vm_c.stderr)
                == (vm_r.status.code(), &vm_r.stdout, &vm_r.stderr))
        {
            failures.push(format!(
                "{name}: the emulators {} (expected: {})",
                if differ { "agree" } else { "disagree" },
                if differ { "differ" } else { "agree" }
            ));
        }
        let stem_c = dir.join(format!("{name}-c"));
        let stem_r = dir.join(format!("{name}-r"));
        let nc = native_run(
            &c.join("basm"),
            cwd,
            src,
            stem_c.to_str().unwrap(),
            lib,
            false,
            &mut stages_c,
        )?;
        let nr = native_run(
            &rust.join("basm"),
            cwd,
            src,
            stem_r.to_str().unwrap(),
            lib,
            false,
            &mut stages_r,
        )?;
        match (nc, nr) {
            (Err(a), Err(b)) if a == b && a.contains("unsupported native") => unsupported += 1,
            (Ok(a), Ok(b)) => {
                let text =
                    |s: &PathBuf| fs::read(format!("{}.asm", s.display())).unwrap_or_default();
                let changed = match explain_text(&text(&stem_c), &text(&stem_r), Target::Linux) {
                    Ok(ops) => ops,
                    Err(why) => {
                        failures.push(format!("{name}: assembly text: {why}"));
                        Vec::new()
                    }
                };
                let same_exe = (a.status.code(), &a.stdout, &a.stderr)
                    == (b.status.code(), &b.stdout, &b.stderr);
                if changed.is_empty() && !same_exe {
                    failures.push(format!(
                        "{name}: identical text, but the two native executables disagree"
                    ));
                }
                corrected += usize::from(!changed.is_empty());
                // The Rust executable is checked against the VM; the reference
                // executable only to count the defects it still has.
                let vm_out = (exit_of(&vm_r), words(&vm_r.stdout));
                let native = (exit_of(&b), words(&b.stdout));
                reference_wrong += usize::from((exit_of(&a), words(&a.stdout)) != vm_out);
                match &known {
                    None if native == vm_out => vm_same += 1,
                    None => failures.push(format!(
                        "{name}: native {native:x?} differs from the VM {vm_out:x?}"
                    )),
                    Some(k) => {
                        let (vm_want, native_want) =
                            ((k.vm.0, k.vm.1.to_vec()), (k.native.0, k.native.1.to_vec()));
                        if vm_out != vm_want || native != native_want {
                            failures.push(format!(
                                "{name}: expected VM {vm_want:x?} and native {native_want:x?} ({}), got VM {vm_out:x?} and native {native:x?}",
                                k.why
                            ));
                        } else {
                            known_seen += 1;
                        }
                    }
                }
                // Checked: the same program faults exactly as the VM does.
                let stem_k = dir.join(format!("{name}-k"));
                match native_run(
                    &rust.join("basm"),
                    cwd,
                    src,
                    stem_k.to_str().unwrap(),
                    lib,
                    true,
                    &mut stages_k,
                )? {
                    Ok(k) => {
                        let got = (exit_of(&k), words(&k.stdout), k.stderr.clone());
                        let want = (exit_of(&vm_r), words(&vm_r.stdout), vm_r.stderr.clone());
                        if got == want {
                            checked_same += 1;
                        } else {
                            failures.push(format!(
                                "{name}: checked native {got:x?} differs from the VM {want:x?}"
                            ));
                        }
                    }
                    Err(why) => failures.push(format!("{name}: checked build: {why}")),
                }
                if let Some(e) = expected {
                    if e.as_bytes() != b.stdout.as_slice() {
                        failures.push(format!(
                            "{name}: native output differs from the recorded expected output"
                        ));
                    }
                }
            }
            (a, b) => failures.push(format!(
                "{name}: pipelines disagree: C {:?}, Rust {:?}",
                a.map(|x| x.status.code()),
                b.map(|x| x.status.code())
            )),
        }
    }

    // Programs that fault: checked native code against the VM, exactly.
    let fault_programs = faults();
    for (name, text) in &fault_programs {
        let path = dir.join(format!("{name}.basm"));
        fs::write(&path, text).map_err(|e| e.to_string())?;
        let src = path.to_str().unwrap();
        let bm = dir.join(format!("{name}.f.bm"));
        let a = exec(
            rust.join("basm").to_str().unwrap(),
            &basm_dir,
            &["-I", lib, "-o", bm.to_str().unwrap(), src],
        )?;
        if !a.status.success() {
            failures.push(format!(
                "{name}: does not assemble: {}",
                String::from_utf8_lossy(&a.stderr)
            ));
            continue;
        }
        let vm = exec(
            rust.join("bme").to_str().unwrap(),
            &basm_dir,
            &[bm.to_str().unwrap()],
        )?;
        let stem = dir.join(format!("{name}-f"));
        match native_run(
            &rust.join("basm"),
            &basm_dir,
            src,
            stem.to_str().unwrap(),
            lib,
            true,
            &mut stages_k,
        )? {
            Ok(k) => {
                let got = (exit_of(&k), words(&k.stdout), k.stderr.clone());
                let want = (exit_of(&vm), words(&vm.stdout), vm.stderr.clone());
                if got == want {
                    checked_same += 1;
                    *fault_kinds
                        .entry(String::from_utf8_lossy(&vm.stderr).trim().to_string())
                        .or_insert(0usize) += 1;
                } else {
                    failures.push(format!(
                        "{name}: checked native {got:x?} differs from the VM {want:x?}"
                    ));
                }
            }
            Err(why) => failures.push(format!("{name}: checked build: {why}")),
        }
    }

    // The other targets: text comparison, and a syntax check of the object
    // where `nasm` supports the format. Nothing is run.
    let (mut texts, mut objects, mut skipped) = (0, 0, 0);
    for (target, format) in [
        ("nasm-freebsd-x86-64", "elf64"),
        ("nasm-macos-x86-64", "macho64"),
        ("nasm-windows-x86-64", "win64"),
        ("gas-freebsd-arm64", ""),
    ] {
        for (name, src, _) in &programs {
            let src = src.to_str().unwrap();
            let (a, b) = (
                dir.join(format!("{name}-{target}-c.asm")),
                dir.join(format!("{name}-{target}-r.asm")),
            );
            let ra = exec(
                c.join("basm").to_str().unwrap(),
                &basm_dir,
                &["-I", lib, "-t", target, "-o", a.to_str().unwrap(), src],
            )?;
            let rb = exec(
                rust.join("basm").to_str().unwrap(),
                &basm_dir,
                &["-I", lib, "-t", target, "-o", b.to_str().unwrap(), src],
            )?;
            if ra.status.code() != rb.status.code() || ra.stderr != rb.stderr {
                failures.push(format!("{name} {target}: generator results differ"));
                continue;
            }
            if ra.status.success() {
                let kind = if target.starts_with("gas") {
                    Target::Gas
                } else {
                    Target::Nasm(target.contains("windows"))
                };
                if let Err(why) = explain_text(
                    &fs::read(&a).unwrap_or_default(),
                    &fs::read(&b).unwrap_or_default(),
                    kind,
                ) {
                    failures.push(format!("{name} {target}: assembly text: {why}"));
                    continue;
                }
            }
            if !ra.status.success() {
                continue;
            }
            texts += 1;
            if format.is_empty() {
                // arm64: clang's assembler, where clang is installed.
                let o = exec(
                    "clang",
                    &dir,
                    &[
                        "--target=aarch64-unknown-freebsd",
                        "-x",
                        "assembler-with-cpp",
                        "-c",
                        b.to_str().unwrap(),
                        "-o",
                        dir.join("syntax.o").to_str().unwrap(),
                    ],
                );
                match o {
                    Ok(o) if o.status.success() => objects += 1,
                    Ok(o) => failures.push(format!(
                        "{name} {target}: clang: {}",
                        String::from_utf8_lossy(&o.stderr)
                    )),
                    Err(_) => skipped += 1,
                }
                continue;
            }
            let o = exec(
                "nasm",
                &dir,
                &[
                    "-f",
                    format,
                    b.to_str().unwrap(),
                    "-o",
                    dir.join("syntax.o").to_str().unwrap(),
                ],
            )?;
            if o.status.success() {
                objects += 1;
            } else if String::from_utf8_lossy(&o.stderr).contains("unrecognised output format") {
                skipped += 1;
            } else {
                failures.push(format!(
                    "{name} {target}: nasm -f {format}: {}",
                    String::from_utf8_lossy(&o.stderr)
                ));
            }
        }
    }
    // Checked code for the other targets: generated and assembled, never run.
    let (mut checked_texts, mut checked_objects) = (0, 0);
    let every: Vec<(String, PathBuf)> = programs
        .iter()
        .map(|(n, p, _)| (n.clone(), p.clone()))
        .chain(
            fault_programs
                .iter()
                .map(|(n, _)| (n.clone(), dir.join(format!("{n}.basm")))),
        )
        .collect();
    for (target, format) in [
        ("nasm-freebsd-x86-64", "elf64"),
        ("nasm-macos-x86-64", "macho64"),
        ("nasm-windows-x86-64", "win64"),
        ("gas-freebsd-arm64", ""),
    ] {
        for (name, src) in &every {
            let out = dir.join(format!("{name}-{target}-k.asm"));
            let r = exec(
                rust.join("basm").to_str().unwrap(),
                &basm_dir,
                &[
                    "-I",
                    lib,
                    "-t",
                    target,
                    "-checked",
                    "-o",
                    out.to_str().unwrap(),
                    src.to_str().unwrap(),
                ],
            )?;
            if !r.status.success() {
                if !String::from_utf8_lossy(&r.stderr).contains("unsupported native") {
                    failures.push(format!(
                        "{name} {target} -checked: {}",
                        String::from_utf8_lossy(&r.stderr)
                    ));
                }
                continue;
            }
            checked_texts += 1;
            let o = if format.is_empty() {
                exec(
                    "clang",
                    &dir,
                    &[
                        "--target=aarch64-unknown-freebsd",
                        "-x",
                        "assembler-with-cpp",
                        "-c",
                        out.to_str().unwrap(),
                        "-o",
                        dir.join("syntax.o").to_str().unwrap(),
                    ],
                )
            } else {
                exec(
                    "nasm",
                    &dir,
                    &[
                        "-f",
                        format,
                        out.to_str().unwrap(),
                        "-o",
                        dir.join("syntax.o").to_str().unwrap(),
                    ],
                )
            };
            match o {
                Ok(o) if o.status.success() => checked_objects += 1,
                Ok(o)
                    if String::from_utf8_lossy(&o.stderr)
                        .contains("unrecognised output format") => {}
                Ok(o) => failures.push(format!(
                    "{name} {target} -checked: {}",
                    String::from_utf8_lossy(&o.stderr)
                )),
                Err(_) => {}
            }
        }
    }
    println!(
        "checked text for the other targets: {checked_texts} generated, {checked_objects} assembled (nasm, clang for arm64), none run"
    );
    for f in &failures {
        println!("FAIL {f}");
    }
    println!(
        "checked mode: {checked_same} programs equal to the VM in exit status, output and diagnostic ({} of them faulting probes: {fault_kinds:?}), {} generated, {} assembled, {} linked, {} executed",
        fault_programs.len(),
        stages_k.generated,
        stages_k.objects,
        stages_k.linked,
        stages_k.executed
    );
    println!(
        "{} programs on linux-x86-64 (reference/Rust): generated {}/{}, assembled {}/{}, linked {}/{}, executed {}/{}; {unsupported} with the same unsupported-native diagnostic; {vm_same} equal to the VM, {known_seen} with the exact documented divergence from the VM, {corrected} with deliberately corrected text, {reference_wrong} on which the reference backend's executable still differs from the VM; other targets (arm64 text only): {texts} texts identical, {objects} objects assembled, {skipped} formats unavailable (never executed); {} failures",
        programs.len(),
        stages_c.generated,
        stages_r.generated,
        stages_c.objects,
        stages_r.objects,
        stages_c.linked,
        stages_r.linked,
        stages_c.executed,
        stages_r.executed,
        failures.len()
    );
    check_upstream(up, oracle)?;
    Ok(failures.is_empty())
}
