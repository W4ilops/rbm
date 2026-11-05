//! GNU assembler output for arm64 on FreeBSD.
//!
//! `x0` is the top of the bm stack (a pointer past the last word; the stack
//! is kept in the 64-bit `stack_top` across system calls, which clobber `x0`),
//! `x9`-`x12` are scratch. The text is the original assembler's, including its
//! copy-paste comments (`minusi` is labelled `plusi`, `andb` and `orb` `xor`,
//! `shl` `shr`), except where it miscompiled: `ltf`/`lef` use `MI`/`LS` (`LT`
//! and `LE` are true for NaN), `f2u` uses `fcvtzu` for values from 0 up and
//! `fcvtzs` below (the VM's rule), and `stack_top` holds a full address.
//! Differences from the VM that remain in the default (unchecked) code:
//! shifts use `lsl`/`lsr` modulo 64, division by zero gives 0 (and `modu` the
//! dividend), stack, memory and `ret` are unchecked, `call` pushes the
//! caller's `lr` and `ret` returns through the hardware `lr`, and `native`
//! supports `write` only. [`gas_arm64_with`] can generate checked code, which
//! faults as the VM does, keeps instruction numbers on the stack, and reserves
//! the whole stack. Labels from the source are not emitted. Assembled with
//! clang's AArch64 assembler, never linked or run.

use std::io::Write;

use bm::Fault;
use bm::Op;
use bm::format::MEMORY_CAPACITY;
use bm::vm::STACK_CAPACITY;

use crate::assembler::Assembled;
use crate::source::Error;

macro_rules! w {
    ($out:expr, $($arg:tt)*) => {
        write!($out, $($arg)*).expect("writing to a Vec cannot fail")
    };
}

const POP: &str = "    ldr x9, [x0, #-BM_WORD_SIZE]!\n";
const POP_SECOND: &str = "    ldr x10, [x0, #-BM_WORD_SIZE]!\n";

fn binary_int(out: &mut Vec<u8>, mnemonic: &str) {
    w!(
        out,
        "{POP}{POP_SECOND}    {mnemonic} x11, x10, x9\n    str x11, [x0], #BM_WORD_SIZE\n"
    );
}

fn binary_float(out: &mut Vec<u8>, mnemonic: &str) {
    w!(
        out,
        "    ldr d1, [x0, #-BM_WORD_SIZE]!\n    ldr d2, [x0, #-BM_WORD_SIZE]!\n    {mnemonic} d1, d2, d1\n    str d1, [x0], #BM_WORD_SIZE\n"
    );
}

fn load_sp(out: &mut Vec<u8>) {
    w!(
        out,
        "    // LOAD_SP\n    ldr x9, =stack_top\n    ldr x0, [x9]\n"
    );
}

pub fn gas_arm64(asm: &Assembled) -> Result<Vec<u8>, Error> {
    gas_arm64_with(asm, false)
}

/// Faults the checked code can report, by `Fault::code`.
struct Faults([bool; 12]);

impl Faults {
    fn branch(&mut self, out: &mut Vec<u8>, condition: &str, fault: Fault) {
        self.0[fault.code() as usize] = true;
        w!(out, "    b{condition} {}\n", fault_label(fault));
    }
}

fn fault_label(fault: Fault) -> String {
    format!(
        "fault_{}",
        fault.name().trim_start_matches("ERR_").to_lowercase()
    )
}

/// The checks that run before an instruction, in the order of the virtual
/// machine's. They only look at the stack (`x0` is one past the top word,
/// `x19` the base) and leave it as it was; `x9`-`x11` are scratch.
fn prologue(out: &mut Vec<u8>, faults: &mut Faults, asm: &Assembled, i: usize, op: Op) {
    let operand = asm.program.insts[i].operand;
    let depth_at_least = |out: &mut Vec<u8>, faults: &mut Faults, k: u64| {
        w!(
            out,
            "    sub x9, x0, x19\n    mov x10, #{}\n    cmp x9, x10\n",
            8 * k
        );
        faults.branch(out, ".lo", Fault::StackUnderflow);
    };
    let room = |out: &mut Vec<u8>, faults: &mut Faults| {
        w!(
            out,
            "    sub x9, x0, x19\n    mov x10, #BM_STACK_CAPACITY * BM_WORD_SIZE\n    cmp x9, x10\n"
        );
        faults.branch(out, ".hs", Fault::StackOverflow);
    };
    let reach = |out: &mut Vec<u8>, faults: &mut Faults, depth: u64| {
        if depth >= STACK_CAPACITY as u64 {
            faults.branch(out, "", Fault::StackUnderflow);
        } else {
            depth_at_least(out, faults, depth + 1);
        }
    };
    // A peek at the word `back` words below the end of the stack, into `reg`.
    let peek = |out: &mut Vec<u8>, reg: &str, back: u64| {
        w!(out, "    ldur {reg}, [x0, #-{}]\n", 8 * back);
    };
    let in_memory = |out: &mut Vec<u8>, faults: &mut Faults, reg: &str, width: u64| {
        w!(
            out,
            "    ldr x11, =0x{:x}\n    cmp {reg}, x11\n",
            MEMORY_CAPACITY - width
        );
        faults.branch(out, ".hi", Fault::IllegalMemoryAccess);
    };
    match op {
        Op::Nop | Op::Halt => {}
        Op::Push => room(out, faults),
        Op::Drop | Op::Not | Op::NotB | Op::I2F | Op::U2F | Op::F2I | Op::F2U => {
            depth_at_least(out, faults, 1);
        }
        Op::Dup => {
            room(out, faults);
            reach(out, faults, operand);
        }
        Op::Swap => reach(out, faults, operand),
        Op::DivU | Op::ModU | Op::DivI | Op::ModI => {
            depth_at_least(out, faults, 2);
            peek(out, "x9", 1);
            w!(out, "    cmp x9, #0\n");
            faults.branch(out, ".eq", Fault::DivByZero);
            if op == Op::DivI {
                w!(out, "    cmn x9, #1\n    b.ne .Ldivi_defined_{i}\n");
                peek(out, "x10", 2);
                w!(out, "    ldr x11, =0x8000000000000000\n    cmp x10, x11\n");
                faults.branch(out, ".eq", Fault::ArithmeticOverflow);
                w!(out, ".Ldivi_defined_{i}:\n");
            }
        }
        Op::Shr | Op::Shl => {
            depth_at_least(out, faults, 2);
            peek(out, "x9", 1);
            w!(out, "    cmp x9, #63\n");
            faults.branch(out, ".hi", Fault::InvalidShift);
        }
        Op::Read8I
        | Op::Read8U
        | Op::Read16I
        | Op::Read16U
        | Op::Read32I
        | Op::Read32U
        | Op::Read64I
        | Op::Read64U => {
            let width = match op {
                Op::Read8I | Op::Read8U => 1,
                Op::Read16I | Op::Read16U => 2,
                Op::Read32I | Op::Read32U => 4,
                _ => 8,
            };
            depth_at_least(out, faults, 1);
            peek(out, "x9", 1);
            in_memory(out, faults, "x9", width);
        }
        Op::Write8 | Op::Write16 | Op::Write32 | Op::Write64 => {
            let width = match op {
                Op::Write8 => 1,
                Op::Write16 => 2,
                Op::Write32 => 4,
                _ => 8,
            };
            depth_at_least(out, faults, 2);
            peek(out, "x10", 2);
            in_memory(out, faults, "x10", width);
        }
        Op::JmpIf => depth_at_least(out, faults, 1),
        Op::Ret => depth_at_least(out, faults, 1),
        Op::Call => room(out, faults),
        Op::Jmp => {}
        Op::Native => {
            if operand >= asm.program.externals.len() as u64 {
                faults.branch(out, "", Fault::IllegalOperand);
            } else {
                depth_at_least(out, faults, 2);
                peek(out, "x10", 1);
                peek(out, "x9", 2);
                w!(
                    out,
                    "    ldr x11, =0x{:x}\n    cmp x9, x11\n",
                    MEMORY_CAPACITY - 1
                );
                faults.branch(out, ".hi", Fault::IllegalMemoryAccess);
                w!(
                    out,
                    "    ldr x11, =0x{MEMORY_CAPACITY:x}\n    sub x11, x11, x9\n    cmp x10, x11\n"
                );
                faults.branch(out, ".hs", Fault::IllegalMemoryAccess);
            }
        }
        _ => {
            // Every remaining opcode takes two operands.
            depth_at_least(out, faults, 2);
        }
    }
}

/// The start of the program. Checked code also keeps the base of the stack in
/// `x19` and the table of instruction addresses in `x20`.
fn entry_code(out: &mut Vec<u8>, checked: bool) {
    w!(out, "_start:\n");
    load_sp(out);
    if checked {
        w!(out, "    ldr x19, =stack\n    ldr x20, =inst_map\n");
    }
}

/// The stubs of the faults that were used, and the exit that reports them
/// (`x1` the message, `x2` its length).
fn fault_code(out: &mut Vec<u8>, faults: &Faults) {
    for fault in Fault::ALL
        .into_iter()
        .filter(|f| faults.0[f.code() as usize])
    {
        let label = fault_label(fault);
        w!(
            out,
            "{label}:\n    ldr x1, ={label}_message\n    mov x2, #{}\n    b fault_exit\n",
            "ERROR: \n".len() + fault.name().len()
        );
    }
    w!(
        out,
        "fault_exit:\n    mov x0, #2\n    mov x8, SYS_WRITE\n    svc #0\n    mov x0, #1\n    mov x8, SYS_EXIT\n    svc #0\n"
    );
}

fn fault_messages(out: &mut Vec<u8>, faults: &Faults) {
    for fault in Fault::ALL
        .into_iter()
        .filter(|f| faults.0[f.code() as usize])
    {
        w!(
            out,
            "{}_message: .ascii \"ERROR: {}\\n\"\n",
            fault_label(fault),
            fault.name()
        );
    }
}

/// A branch to instruction `target`, or to the fault when there is none.
fn branch_to(out: &mut Vec<u8>, faults: &mut Faults, len: usize, target: u64) {
    if target >= len as u64 {
        faults.branch(out, "", Fault::IllegalInstAccess);
    } else {
        w!(out, "    b inst_{target}\n");
    }
}

pub fn gas_arm64_with(asm: &Assembled, checked: bool) -> Result<Vec<u8>, Error> {
    let mut faults = Faults([false; 12]);
    let program = &asm.program;
    let mut out = Vec::with_capacity(512 + program.insts.len() * 120);
    w!(
        out,
        "#define BM_STACK_CAPACITY {STACK_CAPACITY}\n#define BM_WORD_SIZE 8\n"
    );
    w!(
        out,
        "#define SYS_EXIT #1\n#define SYS_WRITE #4\n#define STDOUT #1\n    .text\n    .globl _start\n"
    );

    let mut jumps = 0usize;
    for (i, inst) in program.insts.iter().enumerate() {
        let op = Op::from_u32(inst.op).expect("an assembled program has valid opcodes");
        let operand = inst.operand;
        if i as u64 == program.entry {
            entry_code(&mut out, checked);
        }
        w!(out, "inst_{i}:\n");
        if checked {
            prologue(&mut out, &mut faults, asm, i, op);
        }
        let compare = |cc: &str, out: &mut Vec<u8>| {
            w!(
                out,
                "{POP}{POP_SECOND}    cmp x10, x9\n    cset x10, {cc}\n    str x10, [x0], #BM_WORD_SIZE\n"
            );
        };
        let compare_float = |cc: &str, out: &mut Vec<u8>| {
            w!(
                out,
                "    ldr d1, [x0, #-BM_WORD_SIZE]!\n    ldr d2, [x0, #-BM_WORD_SIZE]!\n    fcmp d2, d1\n    cset x1, {cc}\n    str x1, [x0], #BM_WORD_SIZE\n"
            );
        };
        match op {
            Op::Nop => w!(out, "    // nop\n    nop\n"),
            Op::Push => w!(
                out,
                "    // push {operand}\n    ldr x9, =0x{operand:x}\n    str x9, [x0], #BM_WORD_SIZE\n"
            ),
            Op::Drop => w!(out, "    // drop\n    sub x0, x0, BM_WORD_SIZE\n"),
            // The original's `mov` takes 16 bits and its pre-indexed `ldr` an
            // offset of at most 256 bytes: larger operands did not assemble.
            Op::Dup => {
                let depth = operand.wrapping_add(1);
                let load = if depth <= 0xffff {
                    format!("mov x9, #{depth}")
                } else {
                    format!("ldr x9, =0x{depth:x}")
                };
                w!(
                    out,
                    "    // dup {operand}\n    {load}\n    mov x10, #BM_WORD_SIZE\n    msub x1, x9, x10, x0\n    ldr x1, [x1]\n    str x1, [x0], #BM_WORD_SIZE\n"
                );
            }
            Op::Swap if operand.wrapping_mul(8) > 256 => w!(
                out,
                "    // swap {operand}\n{POP}    ldr x11, =0x{:x}         // = {operand} * BM_WORD_SIZE\n    sub x12, x0, x11\n    ldr x10, [x12]\n    str x9, [x12]\n    str x10, [x0], #BM_WORD_SIZE\n",
                operand.wrapping_mul(8)
            ),
            Op::Swap => w!(
                out,
                "    // swap {operand}\n{POP}    ldr x10, [x0, #-{}]!         // = {operand} * BM_WORD_SIZE\n    str x9, [x0], #{}            // as previous\n    str x10, [x0], #BM_WORD_SIZE\n",
                operand.wrapping_mul(8),
                operand.wrapping_mul(8)
            ),
            Op::PlusI => {
                w!(
                    out,
                    "    // plusi
"
                );
                binary_int(&mut out, "add");
            }
            Op::MinusI => {
                w!(
                    out,
                    "    // plusi
"
                );
                binary_int(&mut out, "sub");
            }
            Op::MultI => {
                w!(
                    out,
                    "    // multi
"
                );
                binary_int(&mut out, "mul");
            }
            Op::MultU => {
                w!(
                    out,
                    "    // multu
"
                );
                binary_int(&mut out, "mul");
            }
            Op::DivI => {
                w!(
                    out,
                    "    // divi
"
                );
                binary_int(&mut out, "sdiv");
            }
            Op::DivU => {
                w!(
                    out,
                    "    // divu
"
                );
                binary_int(&mut out, "udiv");
            }
            Op::ModI | Op::ModU => {
                // A64 has no remainder instruction: x12 = x10 - (x10 / x9) * x9.
                let div = if op == Op::ModI { "sdiv" } else { "udiv" };
                w!(
                    out,
                    "    // {}\n{POP}{POP_SECOND}    {div} x11, x10, x9\n    msub x12, x11, x9, x10\n    str x12, [x0], #BM_WORD_SIZE\n",
                    op.def().name
                );
            }
            Op::PlusF => {
                w!(
                    out,
                    "    // plusf
"
                );
                binary_float(&mut out, "fadd");
            }
            Op::MinusF => {
                w!(
                    out,
                    "    // minusf
"
                );
                binary_float(&mut out, "fsub");
            }
            Op::MultF => {
                w!(
                    out,
                    "    // multf
"
                );
                binary_float(&mut out, "fmul");
            }
            Op::DivF => {
                w!(
                    out,
                    "    // divf
"
                );
                binary_float(&mut out, "fdiv");
            }
            Op::Jmp if checked => {
                w!(out, "    // jmp {operand}\n");
                branch_to(&mut out, &mut faults, program.insts.len(), operand);
            }
            Op::JmpIf if checked => {
                w!(
                    out,
                    "    // jmp_if\n{POP}    cmp x9, 0\n    beq jmp_if_escape_{jumps}\n"
                );
                branch_to(&mut out, &mut faults, program.insts.len(), operand);
                w!(out, "jmp_if_escape_{jumps}:\n");
                jumps += 1;
            }
            // The stack holds instruction numbers, as the machine's does.
            Op::Call if checked => {
                w!(
                    out,
                    "    // call\n    mov x9, #{}\n    str x9, [x0], #BM_WORD_SIZE\n",
                    i + 1
                );
                branch_to(&mut out, &mut faults, program.insts.len(), operand);
            }
            Op::Ret if checked => {
                w!(
                    out,
                    "    // ret\n{POP}    cmp x9, #{}\n",
                    program.insts.len()
                );
                faults.branch(&mut out, ".hs", Fault::IllegalInstAccess);
                w!(out, "    ldr x10, [x20, x9, lsl #3]\n    br x10\n");
            }
            Op::Jmp => w!(out, "    // jmp {operand}\n    b inst_{operand}\n"),
            Op::JmpIf => {
                w!(
                    out,
                    "    // jmp_if\n{POP}    cmp x9, 0\n    beq jmp_if_escape_{jumps}\n    b inst_{operand}\njmp_if_escape_{jumps}:\n"
                );
                jumps += 1;
            }
            Op::Ret => w!(
                out,
                "    // ret\n    mov x9, lr\n    ldr lr, [x0, #-BM_WORD_SIZE]!\n    ret x9\n"
            ),
            Op::Call => w!(
                out,
                "    // call\n    str lr, [x0], #BM_WORD_SIZE\n    bl inst_{operand}\n"
            ),
            Op::Native => {
                let name = usize::try_from(operand)
                    .ok()
                    .and_then(|n| program.externals.get(n))
                    .map_or(&b""[..], |n| n.as_bytes());
                w!(out, "    // native {}\n", String::from_utf8_lossy(name));
                if checked && operand >= program.externals.len() as u64 {
                    continue;
                }
                if name != b"write" {
                    return Err(Error::msg(
                        asm.locations[i],
                        &[b"unsupported native function `", name, b"`"],
                    ));
                }
                // `x0` is reused for the system call, so the stack pointer is saved.
                w!(
                    out,
                    "    ldr x2, [x0, #-BM_WORD_SIZE]!\n    ldr x1, [x0, #-BM_WORD_SIZE]!\n    ldr x4, =memory\n    add x1, x1, x4\n    // STORE_SP\n    ldr x9, =stack_top\n    str x0, [x9]\n    mov x8, SYS_WRITE\n    mov x0, STDOUT\n    svc #0\n"
                );
                load_sp(&mut out);
            }
            Op::Halt => w!(
                out,
                "    // halt\n    mov x0, #0\n    mov x8, SYS_EXIT\n    svc #0\n"
            ),
            Op::Not => w!(
                out,
                "    // not\n{POP}    mov x10, #0\n    cmp x9, #0\n    cset x10, EQ\n    str x10, [x0], #BM_WORD_SIZE\n"
            ),
            Op::EqI => w!(
                out,
                "    // eqi\n{POP}{POP_SECOND}    cmp x9, x10\n    cset x10, EQ\n    str x10, [x0], #BM_WORD_SIZE\n"
            ),
            Op::GeI
            | Op::GtI
            | Op::LeI
            | Op::LtI
            | Op::NeI
            | Op::EqU
            | Op::GeU
            | Op::GtU
            | Op::LeU
            | Op::LtU
            | Op::NeU => {
                let cc = match op {
                    Op::GeI => "GE",
                    Op::GtI => "GT",
                    Op::LeI => "LE",
                    Op::LtI => "LT",
                    Op::NeI | Op::NeU => "NE",
                    Op::EqU => "EQ",
                    Op::GeU => "HS",
                    Op::GtU => "HI",
                    Op::LeU => "LS",
                    _ => "LO",
                };
                w!(out, "    // {}\n", op.def().name);
                compare(cc, &mut out);
            }
            Op::EqF | Op::GeF | Op::GtF | Op::LeF | Op::LtF | Op::NeF => {
                // After `fcmp`, unordered is N=0 Z=0 C=1 V=1: `MI` and `LS` are
                // false for it, `LT` and `LE` are true.
                let cc = match op {
                    Op::EqF => "EQ",
                    Op::GeF => "GE",
                    Op::GtF => "GT",
                    Op::LeF => "LS",
                    Op::LtF => "MI",
                    _ => "NE",
                };
                w!(out, "    // {}\n", op.def().name);
                compare_float(cc, &mut out);
            }
            Op::AndB => {
                w!(
                    out,
                    "    // xor
"
                );
                binary_int(&mut out, "and");
            }
            Op::OrB => {
                w!(
                    out,
                    "    // xor
"
                );
                binary_int(&mut out, "orr");
            }
            Op::Xor => {
                w!(
                    out,
                    "    // xor
"
                );
                binary_int(&mut out, "eor");
            }
            Op::Shr => {
                w!(
                    out,
                    "    // shr
"
                );
                binary_int(&mut out, "lsr");
            }
            Op::Shl => {
                w!(
                    out,
                    "    // shr
"
                );
                binary_int(&mut out, "lsl");
            }
            Op::NotB => w!(
                out,
                "    // notb\n{POP}    mvn x9, x9\n    str x9, [x0], #BM_WORD_SIZE\n"
            ),
            Op::Read8I
            | Op::Read8U
            | Op::Read16I
            | Op::Read16U
            | Op::Read32I
            | Op::Read32U
            | Op::Read64I
            | Op::Read64U => {
                let (title, load, clear) = match op {
                    Op::Read8I => ("read8i", "ldrsb x10, [x9]", false),
                    Op::Read8U => ("read8u", "ldurb w10, [x9]", false),
                    Op::Read16I => ("read16i", "ldrsh x10, [x9]", false),
                    Op::Read16U => ("read16u", "ldurh w10, [x9]", true),
                    Op::Read32I => ("read32i", "ldrsw x10, [x9]", false),
                    Op::Read32U => ("read32u", "ldur w10, [x9]", true),
                    _ => ("read64?", "ldr x10, [x9]", false),
                };
                w!(
                    out,
                    "    // {title}\n{POP}    ldr x10, =memory\n    add x9, x9, x10\n"
                );
                if clear {
                    w!(out, "    sub x10, x10, x10\n");
                }
                w!(out, "    {load}\n    str x10, [x0], #BM_WORD_SIZE\n");
            }
            Op::Write8 | Op::Write16 | Op::Write32 | Op::Write64 => {
                let store = match op {
                    Op::Write8 => "strb w9, [x10]",
                    Op::Write16 => "strh w9, [x10]",
                    Op::Write32 => "str w9, [x10]",
                    _ => "str x9, [x10]",
                };
                w!(
                    out,
                    "    // {}\n{POP}{POP_SECOND}    ldr x11, =memory\n    add x10, x10, x11\n    {store}\n",
                    op.def().name
                );
            }
            Op::I2F | Op::U2F => w!(
                out,
                "    // {}\n{POP}    {} d0, x9\n    fmov x9, d0\n    str x9, [x0], #BM_WORD_SIZE\n",
                op.def().name,
                if op == Op::I2F { "scvtf" } else { "ucvtf" }
            ),
            Op::F2I => w!(
                out,
                "    // f2i\n    ldr d0, [x0, #-BM_WORD_SIZE]!\n    fcvtzs x9, d0\n    str x9, [x0], #BM_WORD_SIZE\n"
            ),
            Op::F2U => w!(
                out,
                "    // f2u\n    ldr d0, [x0, #-BM_WORD_SIZE]!\n    fcvtzs x9, d0\n    fcvtzu x10, d0\n    fcmp d0, #0.0\n    csel x9, x10, x9, GE\n    str x9, [x0], #BM_WORD_SIZE\n"
            ),
        }
    }

    if checked {
        if program.entry >= program.insts.len() as u64 {
            entry_code(&mut out, true);
        }
        faults.branch(&mut out, "", Fault::IllegalInstAccess);
        fault_code(&mut out, &faults);
    }
    w!(out, "    .data\nstack_top: .quad stack\n");
    if checked {
        w!(out, "inst_map:\n");
        for row in (0..program.insts.len()).step_by(5) {
            w!(out, "    .quad");
            for (col, i) in (row..program.insts.len().min(row + 5)).enumerate() {
                w!(out, "{} inst_{i}", if col == 0 { "" } else { "," });
            }
            out.push(b'\n');
        }
        fault_messages(&mut out, &faults);
    }
    w!(out, "memory:\n");
    for byte in &program.memory {
        w!(out, "    .byte {byte}\n");
    }
    // The reference reserves `BM_STACK_CAPACITY` bytes for the stack, a
    // sixteenth of what the capacity of 1024 words needs; checked code gets all of it.
    w!(
        out,
        "    .fill {}, 1, 0\n    .bss\nstack: .fill BM_STACK_CAPACITY{}, 1, 0\n",
        MEMORY_CAPACITY - program.memory.len() as u64,
        if checked { " * BM_WORD_SIZE" } else { "" }
    );
    Ok(out)
}
