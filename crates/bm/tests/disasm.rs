//! Expected text written by hand from `debasm.c`; `difftest debasm` compares
//! the same function with the reference on real and crafted files.

use bm::disasm::{DisasmError, disassemble};
use bm::{ExternalName, Op, Program, RawInst};

fn program(entry: u64, insts: &[(Op, u64)], memory: &[u8], externals: &[&[u8]]) -> Program {
    Program {
        entry,
        insts: insts
            .iter()
            .map(|&(op, operand)| RawInst {
                op: op as u32,
                operand,
            })
            .collect(),
        memory: memory.to_vec(),
        memory_capacity: memory.len() as u64,
        externals: externals
            .iter()
            .map(|n| ExternalName::new(n).unwrap())
            .collect(),
    }
}

fn text(p: &Program) -> String {
    String::from_utf8(disassemble(p).unwrap()).unwrap()
}

#[test]
/// Quote and backslash are written as `\x22` and `\x5c`, so the text reads back.
fn layout_of_the_text() {
    let p = program(
        1,
        &[
            (Op::Push, 1.5f64.to_bits()),
            (Op::Native, 0),
            (Op::Jmp, 7),
            (Op::Halt, 0),
        ],
        b"a\n\"\\\x7f",
        &[b"write"],
    );
    assert_eq!(
        text(&p),
        "%native write\n\
         %const MEMORY = \"a\\x0a\\x22\\x5c\\x7f\"\n\
         %assert MEMORY == 0\n\
         \x20   push 4609434218613702656 ;; i64: 4609434218613702656, f64: 1.500000, ptr: 0x3ff8000000000000\n\
         %entry main:\n\
         \x20   native write\n\
         \x20   jmp Inst_Addr(7) ;; i64: 7, f64: 0.000000, ptr: 0x7\n\
         \x20   halt\n"
    );
}

#[test]
fn entry_marker_only_inside_the_program() {
    for (entry, marker) in [(0, true), (2, true), (3, false), (u64::MAX, false)] {
        let p = program(entry, &[(Op::Nop, 0), (Op::Nop, 0), (Op::Nop, 0)], b"", &[]);
        assert_eq!(text(&p).contains("%entry main:"), marker, "entry {entry}");
    }
    assert!(text(&program(0, &[], b"", &[])).ends_with("%assert MEMORY == 0\n"));
}

#[test]
fn malformed_references_are_errors_not_partial_text() {
    let p = program(0, &[(Op::Nop, 0), (Op::Native, 1)], b"", &[b"write"]);
    assert_eq!(
        disassemble(&p),
        Err(DisasmError::NativeOutOfRange {
            at: 1,
            id: 1,
            externals: 1
        })
    );
    let mut p = program(0, &[(Op::Nop, 0), (Op::Nop, 0)], b"", &[]);
    p.insts[1].op = 64;
    assert_eq!(
        disassemble(&p),
        Err(DisasmError::UnknownOpcode { at: 1, opcode: 64 })
    );
}
