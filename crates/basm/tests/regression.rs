//! Regression tests for behaviour that the differential suites alone used to
//! guard: the verifier's `dup`/`swap` operand boundary, `;` inside character
//! literals, and the lifetime of scopes referenced by deferred items.

use std::path::Path;

use basm::{Assembled, Assembler, Sources};

fn render(text: &str) -> Result<Assembled, String> {
    let mut sources = Sources::new();
    let file = sources
        .add(Path::new("t.basm"), text.as_bytes().to_vec())
        .unwrap();
    Assembler::new(&mut sources, Vec::new())
        .assemble(file)
        .map_err(|e| String::from_utf8_lossy(&sources.render(&e)).into_owned())
}

fn operands(text: &str) -> Vec<u64> {
    render(text)
        .unwrap()
        .program
        .insts
        .iter()
        .map(|i| i.operand)
        .collect()
}

fn verify(text: &str) -> Result<(), String> {
    let asm = render(text).unwrap();
    basm::verify(&asm).map_err(|e| {
        let mut s = Sources::new();
        s.add(Path::new("t.basm"), text.as_bytes().to_vec())
            .unwrap();
        String::from_utf8_lossy(&s.render(&e)).into_owned()
    })
}

#[test]
fn dup_operand_boundary() {
    // With `d` values on the stack, `dup n` is valid for n < d.
    let prog = |n: u32| format!("%entry m:\n push 1\n push 2\n push 3\n dup {n}\n halt\n");
    for n in [0, 1, 2] {
        assert!(verify(&prog(n)).is_ok(), "dup {n}");
    }
    for n in [3, 4] {
        let e = verify(&prog(n)).unwrap_err();
        assert!(e.contains("stack underflow"), "dup {n}: {e}");
    }
}

#[test]
fn swap_operand_boundary() {
    let prog = |n: u32| format!("%entry m:\n push 1\n push 2\n push 3\n swap {n}\n halt\n");
    for n in [0, 1, 2] {
        assert!(verify(&prog(n)).is_ok(), "swap {n}");
    }
    for n in [3, 4] {
        let e = verify(&prog(n)).unwrap_err();
        assert!(e.contains("stack underflow"), "swap {n}: {e}");
    }
    // The depth counts only values pushed so far.
    assert!(verify("%entry m:\n push 1\n swap 0\n halt\n").is_ok());
    assert!(verify("%entry m:\n push 1\n swap 1\n halt\n").is_err());
    assert!(verify("%entry m:\n dup 0\n halt\n").is_err());
}

#[test]
fn semicolon_in_character_literals_is_data() {
    assert_eq!(operands("%entry m:\n push ';'\n halt\n"), [59, 0]);
    assert_eq!(operands("%entry m:\n push ';' ; comment\n halt\n"), [59, 0]);
    assert_eq!(operands("%entry m:\n push ';' + 1 ; ';'\n halt\n"), [60, 0]);
    assert_eq!(
        operands("%const c = ';'\n%entry m:\n push c\n halt\n"),
        [59, 0]
    );
    // A string and a character literal on one line.
    assert_eq!(
        operands("%const s = \"a;b\" ; x\n%entry m:\n push len(s) + ';'\n halt\n"),
        [62, 0]
    );
    // A comment may contain a lone quote.
    assert_eq!(operands("%entry m:\n push 1 ; it's\n halt\n"), [1, 0]);
}

#[test]
fn deferred_items_keep_their_scope_alive() {
    // A forward label used inside loop bodies, nested scopes and macro calls:
    // each operand is evaluated after its scope was left.
    let t = "%macro m(x)\n push x + L\n%end\n\
             %entry main:\n\
             %for i from 1 to 3\n%scope\n push i + L\n%end\n%end\n\
             %m(10)\n%m(20)\n\
             L:\n halt\n";
    // `L` is instruction 5.
    assert_eq!(operands(t), [6, 7, 8, 15, 25, 0]);
}

#[test]
fn deferred_asserts_see_their_own_scope() {
    let ok = "%entry m:\n%for i from 1 to 3\n%const k = i * 2\n%assert k == i + i\n%assert k < END\n%end\n nop\n nop\n nop\n nop\n nop\n nop\n halt\nEND:\n";
    assert!(render(ok).is_ok());
    // The failing iteration is named by its own binding values.
    let bad = "%entry m:\n%for i from 1 to 3\n%const k = i * 2\n%assert k < 6\n%end\n halt\n";
    let e = render(bad).unwrap_err();
    assert!(
        e.contains("assertion failed") || e.contains("ASSERT"),
        "{e}"
    );
    // A scope popped before a later sibling is still alive for its deferred operand.
    let t = "%entry m:\n%scope\n%const a = 5\n push a + L\n%end\n%scope\n%const a = 7\n push a + L\n%end\nL:\n halt\n";
    assert_eq!(operands(t), [7, 9, 0]);
}

fn constants(n: usize) -> String {
    let mut t = String::new();
    for i in 0..n {
        t += &format!("%const a{i} = {i}\n");
    }
    t
}

#[test]
fn large_scopes_assemble_quickly() {
    // Linear lookup made this quadratic (6 s for 100000 constants).
    let n = 50_000;
    let t = format!(
        "{}%entry m:\n push a{} + a0 + a{}\n halt\n",
        constants(n),
        n - 1,
        n / 2
    );
    let start = std::time::Instant::now();
    assert_eq!(operands(&t), [(n as u64 - 1) + (n as u64 / 2), 0]);
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

#[test]
fn duplicate_names_are_found_on_both_sides_of_the_index_threshold() {
    for n in [1, 15, 16, 17, 100, 5000] {
        for dup in [0, n / 2, n - 1] {
            let t = format!("{}%const a{dup} = 0\n%entry m:\n halt\n", constants(n));
            let e = render(&t).unwrap_err();
            let line = n + 1;
            assert!(
                e.starts_with(&format!(
                    "t.basm:{line}: ERROR: name `a{dup}` is already bound\n"
                )),
                "n={n} dup={dup}: {e}"
            );
            // The note points at the first declaration.
            assert!(
                e.contains(&format!("t.basm:{}: NOTE", dup + 1)),
                "n={n} dup={dup}: {e}"
            );
        }
        // A name that is not declared is not a duplicate.
        let t = format!("{}%const b = 1\n%entry m:\n push b\n halt\n", constants(n));
        assert_eq!(operands(&t), [1, 0], "n={n}");
    }
}

#[test]
fn indexed_scopes_keep_shadowing_forward_references_and_macros() {
    let n = 40;
    // An inner scope shadows a name of the indexed parent; the parent keeps its value.
    let t = format!(
        "{}%entry m:\n%scope\n%const a3 = 1000\n push a3 + a39\n%end\n push a3\n halt\n",
        constants(n)
    );
    assert_eq!(operands(&t), [1039, 3, 0]);
    // A forward reference into an indexed scope, evaluated after it grew.
    let t = format!(
        "%entry m:\n push late + a0\n{}%const late = a20 + 1\n halt\n",
        constants(n)
    );
    assert_eq!(operands(&t), [21, 0]);
    // A macro defined in and called from an indexed scope sees its bindings.
    let t = format!(
        "{}%macro m(x)\n push x + a30\n%end\n%entry main:\n%m(1)\n halt\n",
        constants(n)
    );
    assert_eq!(operands(&t), [31, 0]);
    // Many loop iterations: every one has its own small scope.
    let t = "%entry m:\n%for i from 1 to 5000\n%const k = i\n%end\n push 1\n halt\n";
    assert_eq!(operands(t), [1, 0]);
}

/// `basm -> debasm -> basm` through the library: the image of a program that
/// holds `memory` is disassembled and assembled again.
fn round_trip(memory: &[u8]) -> Vec<u8> {
    use bm::{ExternalName, Program, RawInst};
    let program = Program {
        entry: 0,
        insts: vec![RawInst {
            op: bm::Op::Halt as u32,
            operand: 0,
        }],
        memory: memory.to_vec(),
        memory_capacity: memory.len() as u64,
        externals: Vec::<ExternalName>::new(),
    };
    let text = bm::disasm::disassemble(&program).unwrap();
    let mut sources = Sources::new();
    let file = sources.add(Path::new("rt.basm"), text.clone()).unwrap();
    let again = Assembler::new(&mut sources, Vec::new())
        .assemble(file)
        .unwrap_or_else(|e| {
            panic!(
                "{}\n{}",
                String::from_utf8_lossy(&sources.render(&e)),
                String::from_utf8_lossy(&text)
            )
        });
    assert_eq!(again.program.insts.len(), 1);
    again.program.memory
}

#[test]
fn disassembled_memory_reassembles_for_every_byte_value() {
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(round_trip(&all), all);
    // Each byte alone, and between letters that are hexadecimal digits.
    for b in 0..=255u8 {
        assert_eq!(round_trip(&[b]), [b], "{b:#04x}");
        assert_eq!(round_trip(&[b'a', b, b'f']), [b'a', b, b'f'], "{b:#04x}");
    }
    for case in [
        &b"\"quoted\""[..],
        b"back\\slash",
        b"\\k\\xff\\x41",
        b"\\\"",
        b"a;b ; c",
        b"\x00\x00;\x00\"",
        b"\xff\xfe\xc3\xa9",
        b"\x41\x42ab09AB",
        b"\"\"\"\\\\\\",
    ] {
        assert_eq!(round_trip(case), case, "{case:?}");
    }
}

#[test]
fn disassembly_escapes_quote_and_backslash_as_hex() {
    let program = bm::Program {
        entry: 0,
        insts: vec![bm::RawInst {
            op: bm::Op::Halt as u32,
            operand: 0,
        }],
        memory: b"a\"b\\c;".to_vec(),
        memory_capacity: 6,
        externals: Vec::new(),
    };
    let text = String::from_utf8(bm::disasm::disassemble(&program).unwrap()).unwrap();
    assert!(
        text.contains("%const MEMORY = \"a\\x22b\\x5cc\\x3b\"\n"),
        "{text}"
    );
}
