//! NASM output for x86-64 (System V register conventions inside the program,
//! operating-system entry code per target).
//!
//! Register use, shared by every instruction:
//! - `r15` points at the top bm stack word (the stack grows upwards, so a
//!   push is `add r15, 8` then a store);
//! - `r14` is the base of the memory image, `r13` the base of `inst_map`, the
//!   table of instruction addresses that jumps and `ret` go through;
//! - `rbp`/`rsp` hold the native return frames of `call`/`ret`;
//! - everything else is scratch.
//!
//! The text is the original assembler's, comments included, except where the
//! original miscompiled: signed `divi`/`modi` sign-extend into `rdx` (`cqo`),
//! the float comparisons give the VM's answer for NaN, `f2i`/`f2u` saturate
//! as the VM does, and the Windows `write`/`halt` follow the Win64 call rules.
//! Remaining differences from the VM in the default (unchecked) code, all of
//! programs the VM faults on: division by zero and `MIN / -1` raise `SIGFPE`,
//! shift counts are taken modulo 64, stack, memory, jump targets and `ret` are
//! unchecked, `write` is the only native. [`nasm_with`] can generate checked
//! code instead, which reports each of these as the VM does.

use std::io::Write;

use bm::Fault;
use bm::Op;
use bm::format::MEMORY_CAPACITY;
use bm::vm::STACK_CAPACITY;

use crate::assembler::Assembled;
use crate::source::{Error, Sources};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    FreeBsd,
    Windows,
    MacOs,
}

macro_rules! w {
    ($out:expr, $($arg:tt)*) => {
        write!($out, $($arg)*).expect("writing to a Vec cannot fail")
    };
}

/// Faults the generated code can report, by `Fault::code`. Only the ones a
/// program jumps to get a label and a message.
struct Faults([bool; 12]);

impl Faults {
    fn always(&mut self, out: &mut Vec<u8>, fault: Fault) {
        self.0[fault.code() as usize] = true;
        w!(out, "    jmp {}\n", fault_label(fault));
    }

    fn jump(&mut self, out: &mut Vec<u8>, condition: &str, fault: Fault) {
        self.0[fault.code() as usize] = true;
        w!(out, "    j{condition} {}\n", fault_label(fault));
    }
}

fn fault_label(fault: Fault) -> String {
    format!(
        "fault_{}",
        fault.name().trim_start_matches("ERR_").to_lowercase()
    )
}

/// Checked code only: the stack holds at least `k` words (`r12` is the base,
/// `r15` the top word, so depth is `(r15 - r12) / 8`).
fn need(out: &mut Vec<u8>, faults: &mut Faults, k: u64) {
    if k == 1 {
        w!(out, "    cmp r15, r12\n");
    } else {
        w!(
            out,
            "    lea rax, [r12 + BM_WORD_SIZE * {}]\n    cmp r15, rax\n",
            k - 1
        );
    }
    faults.jump(out, "be", Fault::StackUnderflow);
}

/// Checked code only: the word `depth` below the top exists.
fn reach(out: &mut Vec<u8>, faults: &mut Faults, depth: u64) {
    if depth >= STACK_CAPACITY as u64 {
        faults.always(out, Fault::StackUnderflow);
    } else {
        need(out, faults, depth + 1);
    }
}

/// A jump to instruction `target`; in checked code one past the last
/// instruction is a fault, where the original reads outside its table.
fn jump_to(out: &mut Vec<u8>, faults: &mut Faults, checked: bool, len: usize, target: u64) {
    if checked && target >= len as u64 {
        faults.always(out, Fault::IllegalInstAccess);
    } else {
        w!(out, "    jmp [r13 + BM_WORD_SIZE * {target}]\n");
    }
}

/// The start of the program: base registers, and in checked code `r12`, the
/// base of the stack.
fn entry_code(out: &mut Vec<u8>, checked: bool) {
    w!(out, "ENTRY_POINT:\n    lea r15, [REL stack]\n");
    if checked {
        w!(out, "    mov r12, r15\n");
    }
    w!(
        out,
        "    lea r14, [REL memory]\n    lea r13, [REL inst_map]\n\n"
    );
}

/// Checked code only: the stubs of the faults that were used, and the one
/// exit that reports them (`rsi` the message, `edx` its length).
fn fault_code(out: &mut Vec<u8>, faults: &Faults, os: Os) {
    for fault in Fault::ALL
        .into_iter()
        .filter(|f| faults.0[f.code() as usize])
    {
        let label = fault_label(fault);
        w!(
            out,
            "{label}:\n    lea rsi, [REL {label}_message]\n    mov edx, {label}_message_end - {label}_message\n    jmp fault_exit\n"
        );
    }
    if os == Os::Windows {
        // `rsi` and `r12` survive the calls; 32 bytes of shadow space and the
        // fifth argument, as for `write`.
        w!(
            out,
            "fault_exit:\n    mov r12, rdx\n    sub rsp, 40\n    mov ecx, STD_ERROR_HANDLE\n    call GetStdHandle\n    mov rcx, rax\n    mov rdx, rsi\n    mov r8, r12\n    lea r9, [REL bytes_written]\n    mov QWORD [rsp + 32], 0\n    call WriteFile\n    mov ecx, 1\n    call ExitProcess\n"
        );
    } else {
        w!(
            out,
            "fault_exit:\n    mov rdi, 2\n    mov rax, SYS_WRITE\n    syscall\n    mov rdi, 1\n    mov rax, SYS_EXIT\n    syscall\n"
        );
    }
}

/// Checked code only: the text of each used fault.
fn fault_messages(out: &mut Vec<u8>, faults: &Faults) {
    for fault in Fault::ALL
        .into_iter()
        .filter(|f| faults.0[f.code() as usize])
    {
        let label = fault_label(fault);
        w!(
            out,
            "{label}_message: db \"ERROR: {}\", 10\n{label}_message_end:\n",
            fault.name()
        );
    }
}

/// Checked code only: the stack has room for one more word.
fn room(out: &mut Vec<u8>, faults: &mut Faults) {
    w!(
        out,
        "    lea rax, [r12 + BM_WORD_SIZE * BM_STACK_CAPACITY]\n    cmp r15, rax\n"
    );
    faults.jump(out, "ae", Fault::StackOverflow);
}

/// Checked code only: `reg` is an address with `width` bytes of memory at it.
fn in_memory(out: &mut Vec<u8>, faults: &mut Faults, reg: &str, width: u64) {
    w!(out, "    cmp {reg}, {}\n", MEMORY_CAPACITY - width);
    faults.jump(out, "a", Fault::IllegalMemoryAccess);
}

fn push(out: &mut Vec<u8>, reg: &str) {
    w!(out, "    add r15, BM_WORD_SIZE\n    mov [r15], {reg}\n");
}

fn pop(out: &mut Vec<u8>, reg: &str) {
    w!(out, "    mov {reg}, [r15]\n    sub r15, BM_WORD_SIZE\n");
}

fn push_xmm(out: &mut Vec<u8>, reg: &str) {
    w!(out, "    add r15, BM_WORD_SIZE\n    movsd [r15], {reg}\n");
}

fn pop_xmm(out: &mut Vec<u8>, reg: &str) {
    w!(out, "    movsd {reg}, [r15]\n    sub r15, BM_WORD_SIZE\n");
}

fn pop_two(out: &mut Vec<u8>, top: &str, below: &str) {
    w!(
        out,
        "    mov {top}, [r15]\n    mov {below}, [r15 - BM_WORD_SIZE]\n    sub r15, 2 * BM_WORD_SIZE\n"
    );
}

fn pop_two_xmm(out: &mut Vec<u8>, top: &str, below: &str) {
    w!(
        out,
        "    movsd {top}, [r15]\n    movsd {below}, [r15 - BM_WORD_SIZE]\n    sub r15, 2 * BM_WORD_SIZE\n"
    );
}

/// `(set mnemonic, float)` of a comparison, after `cmp rbx, rax` (integers,
/// `rbx` is the lower stack word) or `comisd xmm1, xmm0` (floats, same order;
/// `ltf` and `lef` compare `xmm0, xmm1` instead). An unordered `comisd` sets
/// ZF, PF and CF, so only `seta`/`setae` are false for NaN without help;
/// `eqf` and `nef` also test PF.
fn comparison(op: Op) -> Option<(&'static str, bool)> {
    Some(match op {
        Op::EqI => ("setz", false),
        Op::GeI => ("setge", false),
        Op::GtI => ("setg", false),
        Op::LeI => ("setle", false),
        Op::LtI => ("setl", false),
        Op::NeI => ("setne", false),
        Op::EqU => ("sete", false),
        Op::GeU => ("setae", false),
        Op::GtU => ("seta", false),
        Op::LeU => ("setbe", false),
        Op::LtU => ("setb", false),
        Op::NeU => ("setne", false),
        Op::EqF => ("sete", true),
        Op::GeF => ("setae", true),
        Op::GtF => ("seta", true),
        Op::LeF => ("setae", true),
        Op::LtF => ("seta", true),
        Op::NeF => ("setne", true),
        _ => return None,
    })
}

/// Generates the assembly for `asm`, without checks. Fails, writing nothing,
/// on a `native` other than `write`.
pub fn nasm(asm: &Assembled, sources: &Sources, os: Os) -> Result<Vec<u8>, Error> {
    nasm_with(asm, sources, os, false)
}

/// Like [`nasm`]. With `checked` the program faults where the virtual machine
/// does: it writes `ERROR: ` and the fault's name to standard error and exits
/// with status 1. The checks are the VM's, in its order: stack underflow and
/// overflow, memory bounds of reads, writes and `write`, division by zero and
/// `MIN / -1`, shift counts of 64 or more, jump, call and `ret` targets, a
/// `native` id without a native, and an entry or fall-through past the last
/// instruction. `call` and `ret` use only the machine stack, as the VM does,
/// so a computed `ret` works.
pub fn nasm_with(
    asm: &Assembled,
    sources: &Sources,
    os: Os,
    checked: bool,
) -> Result<Vec<u8>, Error> {
    let program = &asm.program;
    let mut faults = Faults([false; 12]);
    let mut out = Vec::with_capacity(512 + program.insts.len() * 160);
    w!(
        out,
        "BITS 64\n%define BM_STACK_CAPACITY {STACK_CAPACITY}\n%define BM_WORD_SIZE 8\n"
    );
    let (entry_name, defines) = match os {
        Os::Linux => (
            "_start",
            "%define SYS_EXIT 60\n%define SYS_WRITE 1\n%define STDOUT 1\n",
        ),
        Os::FreeBsd => (
            "_start",
            "%define SYS_EXIT 1\n%define SYS_WRITE 4\n%define STDOUT 1\n",
        ),
        Os::Windows => (
            "_start",
            "extern GetStdHandle\nextern WriteFile\nextern ExitProcess\n",
        ),
        // The same numbers as BSD, in the Mach "unix" class (0x2000000).
        Os::MacOs => (
            "_main",
            "%define SYS_EXIT 0x2000001\n%define SYS_WRITE 0x2000004\n%define STDOUT 1\n",
        ),
    };
    w!(
        out,
        "{defines}%define ENTRY_POINT {entry_name}\nsegment .text\nglobal ENTRY_POINT\n\n"
    );

    // Names of the global labels by instruction address; the last binding of
    // an address wins. An address past the last instruction names nothing.
    let mut names: Vec<Option<&[u8]>> = vec![None; program.insts.len()];
    for (addr, name) in &asm.labels {
        if let Some(slot) = usize::try_from(*addr).ok().and_then(|a| names.get_mut(a)) {
            *slot = Some(name);
        }
    }

    let mut jumps = 0usize;
    for (i, inst) in program.insts.iter().enumerate() {
        let op = Op::from_u32(inst.op).expect("an assembled program has valid opcodes");
        let operand = inst.operand;
        if i as u64 == program.entry {
            entry_code(&mut out, checked);
        }
        out.push(b'\n');
        if let Some(name) = names[i] {
            out.extend_from_slice(name);
            out.extend_from_slice(b":\n");
        }
        let loc = asm.locations[i];
        w!(
            out,
            "inst_{i}:  ;; {}:{}\n\n",
            sources.path(loc.file).display(),
            loc.line
        );

        if let Some((set, float)) = comparison(op) {
            w!(out, "    ;; {}\n", op.def().name);
            if checked {
                need(&mut out, &mut faults, 2);
            }
            if float {
                pop_two_xmm(&mut out, "xmm0", "xmm1");
                let (first, second) = if matches!(op, Op::LtF | Op::LeF) {
                    ("xmm0", "xmm1")
                } else {
                    ("xmm1", "xmm0")
                };
                w!(
                    out,
                    "    xor eax, eax\n    comisd {first}, {second}\n    {set} al\n"
                );
                match op {
                    Op::EqF => w!(out, "    setnp cl\n    and al, cl\n"),
                    Op::NeF => w!(out, "    setp cl\n    or al, cl\n"),
                    _ => {}
                }
            } else {
                pop_two(&mut out, "rax", "rbx");
                w!(out, "    cmp rbx, rax\n    mov eax, 0\n    {set} al\n");
            }
            push(&mut out, "rax");
            continue;
        }
        match op {
            Op::Nop => w!(out, "    ;; nop\n    nop\n"),
            Op::Push => {
                w!(out, "    ;; push {operand}\n");
                if checked {
                    room(&mut out, &mut faults);
                }
                w!(out, "    mov rax, {operand:#X}\n");
                push(&mut out, "rax");
            }
            Op::Drop => {
                w!(out, "    ;; drop\n");
                if checked {
                    need(&mut out, &mut faults, 1);
                }
                pop(&mut out, "rax");
            }
            Op::Dup => {
                w!(out, "    ;; dup {operand}\n");
                if checked {
                    room(&mut out, &mut faults);
                    reach(&mut out, &mut faults, operand);
                }
                w!(out, "    mov rax, [r15 - (BM_WORD_SIZE * {operand})]\n");
                push(&mut out, "rax");
            }
            Op::Swap => {
                w!(out, "    ;; swap {operand}\n");
                if checked {
                    reach(&mut out, &mut faults, operand);
                }
                w!(
                    out,
                    "    mov rax, [r15]\n    mov rbx, [r15 - BM_WORD_SIZE * {operand}]\n    mov [r15], rbx\n    mov [r15 - BM_WORD_SIZE * {operand}], rax\n"
                );
            }
            Op::PlusI | Op::MinusI => {
                let (name, mnemonic) = if op == Op::PlusI {
                    ("plusi", "add")
                } else {
                    ("minusi", "sub")
                };
                w!(out, "    ;; {name}\n");
                if checked {
                    need(&mut out, &mut faults, 2);
                }
                pop_two(&mut out, "rax", "rbx");
                w!(out, "    {mnemonic} rbx, rax\n");
                push(&mut out, "rbx");
            }
            Op::MultI | Op::MultU | Op::DivI | Op::DivU | Op::ModI | Op::ModU => {
                let (mnemonic, result) = match op {
                    Op::MultI => ("imul", "rax"),
                    Op::MultU => ("mul", "rax"),
                    Op::DivI => ("idiv", "rax"),
                    Op::DivU => ("div", "rax"),
                    Op::ModI => ("idiv", "rdx"),
                    _ => ("div", "rdx"),
                };
                w!(out, "    ;; {}\n", op.def().name);
                if checked {
                    need(&mut out, &mut faults, 2);
                }
                pop_two(&mut out, "rbx", "rax");
                if checked && !matches!(op, Op::MultI | Op::MultU) {
                    w!(out, "    test rbx, rbx\n");
                    faults.jump(&mut out, "z", Fault::DivByZero);
                    if op == Op::DivI {
                        w!(
                            out,
                            "    cmp rbx, -1\n    jne .divi_defined_{i}\n    mov rcx, 0x8000000000000000\n    cmp rax, rcx\n"
                        );
                        faults.jump(&mut out, "e", Fault::ArithmeticOverflow);
                        w!(out, "    .divi_defined_{i}:\n");
                    }
                }
                match op {
                    // `MIN / -1` traps (the VM faults); `MIN % -1` is 0 in
                    // the VM but traps in `idiv`, so a divisor of -1 skips it.
                    Op::DivI => w!(out, "    cqo\n    idiv rbx\n"),
                    Op::ModI => {
                        w!(
                            out,
                            "    xor edx, edx\n    cmp rbx, -1\n    je .modi_{i}\n    cqo\n    idiv rbx\n    .modi_{i}:\n"
                        );
                    }
                    _ => w!(out, "    xor edx, edx\n    {mnemonic} rbx\n"),
                }
                push(&mut out, result);
            }
            Op::PlusF | Op::MinusF | Op::MultF | Op::DivF => {
                let mnemonic = match op {
                    Op::PlusF => "addsd",
                    Op::MinusF => "subsd",
                    Op::MultF => "mulsd",
                    _ => "divsd",
                };
                w!(out, "    ;; {}\n", op.def().name);
                if checked {
                    need(&mut out, &mut faults, 2);
                }
                pop_two_xmm(&mut out, "xmm0", "xmm1");
                w!(out, "    {mnemonic} xmm1, xmm0\n");
                push_xmm(&mut out, "xmm1");
            }
            Op::Jmp => {
                w!(out, "    ;; jmp\n");
                jump_to(&mut out, &mut faults, checked, program.insts.len(), operand);
            }
            Op::JmpIf => {
                w!(out, "    ;; jmp_if {operand}\n");
                if checked {
                    need(&mut out, &mut faults, 1);
                }
                pop(&mut out, "rax");
                w!(out, "    cmp rax, 0\n    je jmp_if_escape_{jumps}\n");
                jump_to(&mut out, &mut faults, checked, program.insts.len(), operand);
                w!(out, "jmp_if_escape_{jumps}:\n");
                jumps += 1;
            }
            Op::Ret if checked => {
                w!(out, "    ;; ret\n");
                need(&mut out, &mut faults, 1);
                pop(&mut out, "rax");
                w!(out, "    cmp rax, {}\n", program.insts.len());
                faults.jump(&mut out, "ae", Fault::IllegalInstAccess);
                w!(out, "    jmp [r13 + rax * BM_WORD_SIZE]\n");
            }
            Op::Ret => {
                w!(out, "    ;; ret\n    add rsp, 8\n    leave\n");
                pop(&mut out, "rax");
                w!(out, "    jmp [r13 + rax * BM_WORD_SIZE]\n");
            }
            Op::Call if checked => {
                w!(out, "    ;; call\n");
                room(&mut out, &mut faults);
                w!(out, "    mov rax, {}\n", i + 1);
                push(&mut out, "rax");
                jump_to(&mut out, &mut faults, checked, program.insts.len(), operand);
            }
            Op::Call => {
                w!(out, "    ;; call\n    mov rax, {}\n", i + 1);
                push(&mut out, "rax");
                w!(
                    out,
                    "    push rbp\n    mov rbp, rsp\n    push QWORD [r13 + (BM_WORD_SIZE * {})]\n    jmp [r13 + BM_WORD_SIZE * {operand}]\n",
                    i + 1
                );
            }
            Op::Native => {
                let name = usize::try_from(operand)
                    .ok()
                    .and_then(|n| program.externals.get(n))
                    .map_or(&b""[..], |n| n.as_bytes());
                w!(out, "    ;; native {}\n", String::from_utf8_lossy(name));
                if checked && operand >= program.externals.len() as u64 {
                    faults.always(&mut out, Fault::IllegalOperand);
                    continue;
                }
                if name != b"write" {
                    return Err(Error::msg(
                        asm.locations[i],
                        &[b"unsupported native function `", name, b"`"],
                    ));
                }
                if checked {
                    need(&mut out, &mut faults, 2);
                    w!(
                        out,
                        "    mov rcx, [r15 - BM_WORD_SIZE]\n    mov rax, [r15]\n    cmp rcx, {}\n",
                        MEMORY_CAPACITY - 1
                    );
                    faults.jump(&mut out, "a", Fault::IllegalMemoryAccess);
                    w!(
                        out,
                        "    mov rdx, {MEMORY_CAPACITY}\n    sub rdx, rcx\n    cmp rax, rdx\n"
                    );
                    faults.jump(&mut out, "ae", Fault::IllegalMemoryAccess);
                }
                write_native(&mut out, os);
            }
            Op::Halt => {
                w!(out, "    ;; halt\n");
                match os {
                    // Exit code in `ecx`, 32 bytes of shadow space, 16-byte aligned.
                    Os::Windows => w!(
                        out,
                        "    xor ecx, ecx\n    sub rsp, 40\n    call ExitProcess\n"
                    ),
                    _ => w!(out, "    mov rax, SYS_EXIT\n    mov rdi, 0\n    syscall\n"),
                }
            }
            Op::Not => {
                w!(out, "    ;; not\n");
                if checked {
                    need(&mut out, &mut faults, 1);
                }
                pop(&mut out, "rbx");
                w!(out, "    xor eax, eax\n    cmp rbx, 0\n    setz al\n");
                push(&mut out, "rax");
            }
            Op::AndB | Op::OrB | Op::Xor => {
                let mnemonic = match op {
                    Op::AndB => "and",
                    Op::OrB => "or",
                    _ => "xor",
                };
                w!(out, "    ;; {}\n", op.def().name);
                if checked {
                    need(&mut out, &mut faults, 2);
                }
                pop_two(&mut out, "rax", "rbx");
                w!(out, "    {mnemonic} rax, rbx\n");
                push(&mut out, "rax");
            }
            Op::NotB => {
                w!(out, "    ;; notb\n");
                if checked {
                    need(&mut out, &mut faults, 1);
                }
                pop(&mut out, "rax");
                w!(out, "    not rax\n");
                push(&mut out, "rax");
            }
            Op::Shr | Op::Shl => {
                w!(out, "    ;; {}\n", op.def().name);
                if checked {
                    need(&mut out, &mut faults, 2);
                }
                pop_two(&mut out, "rcx", "rax");
                if checked {
                    w!(out, "    cmp rcx, 63\n");
                    faults.jump(&mut out, "a", Fault::InvalidShift);
                }
                w!(
                    out,
                    "    {} rax, cl\n",
                    if op == Op::Shr { "shr" } else { "shl" }
                );
                push(&mut out, "rax");
            }
            Op::Read8I
            | Op::Read16I
            | Op::Read32I
            | Op::Read64I
            | Op::Read8U
            | Op::Read16U
            | Op::Read32U
            | Op::Read64U => {
                // Unsigned reads zero-extend, signed reads sign-extend; a
                // 32-bit load already clears the upper half of `rax`.
                let (reg, size, extend, width) = match op {
                    Op::Read8I => ("al", "BYTE", "movsx rax, al", 1),
                    Op::Read16I => ("ax", "WORD", "movsx rax, ax", 2),
                    Op::Read32I => ("eax", "DWORD", "movsx rax, eax", 4),
                    Op::Read64I | Op::Read64U => ("rax", "QWORD", "nop", 8),
                    Op::Read8U => ("al", "BYTE", "movzx rax, al", 1),
                    Op::Read16U => ("ax", "WORD", "movzx rax, ax", 2),
                    _ => ("eax", "DWORD", "nop", 4),
                };
                w!(out, "    ;; {}\n", op.def().name);
                if checked {
                    need(&mut out, &mut faults, 1);
                }
                pop(&mut out, "rbx");
                if checked {
                    in_memory(&mut out, &mut faults, "rbx", width);
                }
                w!(out, "    mov {reg}, {size} [rbx + r14]\n    {extend}\n");
                push(&mut out, "rax");
            }
            Op::Write8 | Op::Write16 | Op::Write32 | Op::Write64 => {
                let (reg, size, width) = match op {
                    Op::Write8 => ("al", "BYTE", 1),
                    Op::Write16 => ("ax", "WORD", 2),
                    Op::Write32 => ("eax", "DWORD", 4),
                    _ => ("rax", "QWORD", 8),
                };
                w!(out, "    ;; {}\n", op.def().name);
                if checked {
                    need(&mut out, &mut faults, 2);
                }
                pop_two(&mut out, "rax", "rbx");
                if checked {
                    in_memory(&mut out, &mut faults, "rbx", width);
                }
                w!(out, "    mov {size} [rbx + r14], {reg}\n");
            }
            Op::I2F => {
                w!(out, "    ;; i2f\n");
                if checked {
                    need(&mut out, &mut faults, 1);
                }
                pop(&mut out, "rax");
                w!(out, "    pxor xmm0, xmm0\n    cvtsi2sd xmm0, rax\n");
                push_xmm(&mut out, "xmm0");
            }
            Op::F2I => {
                // `cvttsd2si` answers `i64::MIN` for NaN and overflow; the VM
                // saturates and maps NaN to 0, so that one result is rechecked.
                w!(out, "    ;; f2i\n");
                if checked {
                    need(&mut out, &mut faults, 1);
                }
                pop_xmm(&mut out, "xmm0");
                w!(
                    out,
                    "    cvttsd2si rax, xmm0\n    mov rcx, 0x8000000000000000\n    cmp rax, rcx\n    jne .f2i_end_{i}\n    ucomisd xmm0, xmm0\n    jnp .f2i_ord_{i}\n    xor eax, eax\n    jmp .f2i_end_{i}\n    .f2i_ord_{i}:\n    pxor xmm1, xmm1\n    comisd xmm0, xmm1\n    jbe .f2i_end_{i}\n    not rax\n    .f2i_end_{i}:\n"
                );
                push(&mut out, "rax");
            }
            Op::U2F => {
                // Values with the top bit set are halved with the low bit
                // kept (so rounding stays correct), converted and doubled.
                w!(out, "    ;; u2f\n");
                if checked {
                    need(&mut out, &mut faults, 1);
                }
                pop(&mut out, "rdi");
                w!(
                    out,
                    "    test rdi, rdi\n    js .u2f_{jumps}\n    pxor xmm0, xmm0\n    cvtsi2sd xmm0, rdi\n    jmp .u2f_end_{jumps}\n    .u2f_{jumps}:\n    mov rax, rdi\n    and edi, 1\n    pxor xmm0, xmm0\n    shr rax, 1\n    or rax, rdi\n    cvtsi2sd xmm0, rax\n    addsd xmm0, xmm0\n    .u2f_end_{jumps}:\n"
                );
                push_xmm(&mut out, "xmm0");
                jumps += 1;
            }
            Op::F2U => {
                // Below 2^63 the signed conversion gives the VM's answer
                // (negative values go through `i64`); NaN gives 0. From 2^63
                // up the value is shifted down by 2^63 and the top bit set
                // again; an overflowing shift (>= 2^64) yields 0 there, which
                // a valid result never is, and becomes `u64::MAX`.
                w!(out, "    ;; f2u\n");
                if checked {
                    need(&mut out, &mut faults, 1);
                }
                pop_xmm(&mut out, "xmm0");
                w!(
                    out,
                    "    movsd xmm1, [REL magic_number_for_f2u]\n    comisd xmm0, xmm1\n    jp .f2u_nan_{i}\n    jnb .f2u_{i}\n    cvttsd2si rax, xmm0\n    jmp .f2u_end_{i}\n    .f2u_nan_{i}:\n    xor eax, eax\n    jmp .f2u_end_{i}\n    .f2u_{i}:\n    subsd xmm0, xmm1\n    cvttsd2si rax, xmm0\n    btc rax, 63\n    test rax, rax\n    jnz .f2u_end_{i}\n    not rax\n    .f2u_end_{i}:\n"
                );
                push(&mut out, "rax");
            }
            _ => unreachable!("comparisons are handled above"),
        }
    }

    if checked {
        if program.entry >= program.insts.len() as u64 {
            entry_code(&mut out, true);
        }
        faults.always(&mut out, Fault::IllegalInstAccess);
        fault_code(&mut out, &faults, os);
        w!(out, "segment .data\n");
        fault_messages(&mut out, &faults);
    } else {
        w!(out, "    ret\nsegment .data\n");
    }
    if os == Os::Windows {
        w!(out, "stdout_handler: dd 0\nbytes_written: dd 0\n");
    }
    w!(
        out,
        "magic_number_for_f2u: dq 0x43E0000000000000\ninst_map:\n"
    );
    for (row, chunk) in program.insts.chunks(5).enumerate() {
        w!(out, "  dq");
        for col in 0..chunk.len() {
            let i = row * 5 + col;
            match names[i] {
                Some(name) => {
                    out.push(b' ');
                    out.extend_from_slice(name);
                    out.push(b',');
                }
                None => w!(out, " inst_{i},"),
            }
        }
        out.push(b'\n');
    }
    w!(out, "\nmemory:\n");
    for chunk in program.memory.chunks(5) {
        w!(out, "  db");
        for byte in chunk {
            w!(out, " {byte},");
        }
        out.push(b'\n');
    }
    w!(
        out,
        "  times {} db 0\nsegment .bss\n",
        MEMORY_CAPACITY - program.memory.len() as u64
    );
    if os == Os::Windows {
        w!(out, "STD_OUTPUT_HANDLE equ -11\n");
        if checked {
            w!(out, "STD_ERROR_HANDLE equ -12\n");
        }
    }
    // One word below the first is never used: the top of an empty stack.
    w!(
        out,
        "stack: resq BM_STACK_CAPACITY{}\n",
        if checked { " + 1" } else { "" }
    );
    Ok(out)
}

/// `write(addr, len)` on standard output: the length is on top of the stack.
fn write_native(out: &mut Vec<u8>, os: Os) {
    if os == Os::Windows {
        // Win64: 32 bytes of shadow space, the fifth argument (`lpOverlapped`)
        // at `[rsp + 32]`, 16-byte alignment (the entry point is entered with
        // `rsp` 8 modulo 16, and the 16-byte `call` frames keep it so).
        w!(
            out,
            "    sub rsp, 40\n    mov ecx, STD_OUTPUT_HANDLE\n    call GetStdHandle\n    mov DWORD [stdout_handler], eax\n"
        );
        pop(out, "r8");
        pop(out, "rdx");
        w!(
            out,
            "    add rdx, r14\n    mov ecx, DWORD [stdout_handler]\n    lea r9, [REL bytes_written]\n    mov QWORD [rsp + 32], 0\n    call WriteFile\n    add rsp, 40\n"
        );
    } else {
        w!(out, "    mov rdi, STDOUT\n");
        pop(out, "rdx");
        pop(out, "rsi");
        w!(
            out,
            "    add rsi, r14\n    mov rax, SYS_WRITE\n    syscall\n"
        );
    }
}
