//! The text of the NASM output, written by hand from the instruction
//! sequences; `difftest nasm` compares complete outputs with the original
//! assembler and runs them.

use std::path::Path;

use basm::{Assembler, Os, Sources};

fn generate(text: &str, os: Os) -> String {
    let mut sources = Sources::new();
    let file = sources
        .add(Path::new("t.basm"), text.as_bytes().to_vec())
        .unwrap();
    let asm = Assembler::new(&mut sources, Vec::new())
        .assemble(file)
        .unwrap();
    String::from_utf8(basm::nasm(&asm, &sources, os).unwrap()).unwrap()
}

#[test]
fn layout_of_a_small_program() {
    let t = generate(
        "%const m = \"hi\"\n%entry start:\n push 255\nloop:\n jmp loop\n push m\n halt\n",
        Os::Linux,
    );
    assert!(t.starts_with(
        "BITS 64\n%define BM_STACK_CAPACITY 1024\n%define BM_WORD_SIZE 8\n%define SYS_EXIT 60\n%define SYS_WRITE 1\n%define STDOUT 1\n%define ENTRY_POINT _start\nsegment .text\nglobal ENTRY_POINT\n\nENTRY_POINT:\n    lea r15, [REL stack]\n    lea r14, [REL memory]\n    lea r13, [REL inst_map]\n\n\nstart:\ninst_0:  ;; t.basm:3\n\n    ;; push 255\n    mov rax, 0xFF\n    add r15, BM_WORD_SIZE\n    mov [r15], rax\n"
    ), "{t}");
    // Labels name their instruction in the table; the rest use `inst_N`.
    assert!(
        t.contains("inst_map:\n  dq start, loop, inst_2, inst_3,\n"),
        "{t}"
    );
    assert!(t.contains("memory:\n  db 104, 105,\n  times 639998 db 0\nsegment .bss\nstack: resq BM_STACK_CAPACITY\n"), "{t}");
    assert!(t.contains("    ;; jmp\n    jmp [r13 + BM_WORD_SIZE * 1]\n"));
}

#[test]
fn operating_system_switches() {
    let src = "%native write\n%entry main:\n push 0\n push 0\n native write\n halt\n";
    let linux = generate(src, Os::Linux);
    let bsd = generate(src, Os::FreeBsd);
    let mac = generate(src, Os::MacOs);
    let win = generate(src, Os::Windows);
    assert!(linux.contains("%define SYS_WRITE 1\n") && bsd.contains("%define SYS_WRITE 4\n"));
    assert!(
        mac.contains("%define SYS_WRITE 0x2000004\n%define STDOUT 1\n%define ENTRY_POINT _main\n")
    );
    assert!(linux.contains("    mov rdi, STDOUT\n    mov rdx, [r15]\n"));
    assert!(win.contains("extern ExitProcess\n%define ENTRY_POINT _start\n"));
    assert!(win.contains("    call GetStdHandle\n") && win.contains("stdout_handler: dd 0\n"));
    assert!(win.contains("STD_OUTPUT_HANDLE equ -11\n") && !linux.contains("stdout_handler"));
    // Exit code in ecx, shadow space; `lpOverlapped` zeroed, byte count stored.
    assert!(win.contains("    xor ecx, ecx\n    sub rsp, 40\n    call ExitProcess\n"));
    assert!(win.contains(
        "    lea r9, [REL bytes_written]\n    mov QWORD [rsp + 32], 0\n    call WriteFile\n"
    ));
    assert!(win.contains("stdout_handler: dd 0\nbytes_written: dd 0\n"));
}

#[test]
fn arm64_layout() {
    let mut sources = Sources::new();
    let text = "%entry main:\n push 255\n plusi\n halt\n";
    let file = sources
        .add(Path::new("t.basm"), text.as_bytes().to_vec())
        .unwrap();
    let asm = Assembler::new(&mut sources, Vec::new())
        .assemble(file)
        .unwrap();
    let t = String::from_utf8(basm::gas_arm64(&asm).unwrap()).unwrap();
    assert!(t.starts_with("#define BM_STACK_CAPACITY 1024\n#define BM_WORD_SIZE 8\n#define SYS_EXIT #1\n#define SYS_WRITE #4\n#define STDOUT #1\n    .text\n    .globl _start\n_start:\n    // LOAD_SP\n    ldr x9, =stack_top\n    ldr x0, [x9]\ninst_0:\n    // push 255\n    ldr x9, =0xff\n"), "{t}");
    // The comment of `plusi` is shared with `minusi` in the original text.
    assert!(t.contains("inst_1:\n    // plusi\n    ldr x9, [x0, #-BM_WORD_SIZE]!\n    ldr x10, [x0, #-BM_WORD_SIZE]!\n    add x11, x10, x9\n"));
    assert!(t.contains("stack_top: .quad stack\n"), "{t}");
    assert!(
        t.ends_with("    .fill 640000, 1, 0\n    .bss\nstack: .fill BM_STACK_CAPACITY, 1, 0\n")
    );
}

/// The lowerings of instructions the original backend miscompiled. Their
/// behaviour is checked by running them against the VM in `difftest nasm`.
#[test]
fn corrected_lowerings() {
    let t = generate(
        "%entry main:\n divi\n modi\n divu\n modu\n halt\n",
        Os::Linux,
    );
    let part = |name: &str| {
        let from = t.find(&format!(";; {name}\n")).unwrap();
        t[from..].split("\ninst_").next().unwrap().to_string()
    };
    // Signed operations sign-extend, unsigned ones clear `rdx`.
    assert!(part("divi").contains("    cqo\n    idiv rbx\n") && !part("divi").contains("xor edx"));
    assert!(
        part("divu").contains("    xor edx, edx\n    div rbx\n") && !part("divu").contains("cqo")
    );
    assert!(part("modu").contains("    xor edx, edx\n    div rbx\n"));
    // `x % -1` is 0 without running `idiv`, which traps for the minimum.
    let modi = part("modi");
    assert!(
        modi.contains("    cmp rbx, -1\n    je .modi_1\n    cqo\n    idiv rbx\n    .modi_1:\n"),
        "{modi}"
    );

    let f = generate(
        "%entry main:\n eqf\n nef\n ltf\n lef\n gtf\n gef\n halt\n",
        Os::Linux,
    );
    let float = |name: &str| {
        let from = f.find(&format!(";; {name}\n")).unwrap();
        f[from..].split("\ninst_").next().unwrap().to_string()
    };
    // Unordered `comisd` sets ZF, PF and CF: `lt`/`le` compare the other way
    // round and use `above`, `eq`/`ne` test the parity flag.
    assert!(
        float("eqf").contains("comisd xmm1, xmm0\n    sete al\n    setnp cl\n    and al, cl\n")
    );
    assert!(float("nef").contains("comisd xmm1, xmm0\n    setne al\n    setp cl\n    or al, cl\n"));
    assert!(float("ltf").contains("comisd xmm0, xmm1\n    seta al\n"));
    assert!(float("lef").contains("comisd xmm0, xmm1\n    setae al\n"));
    assert!(float("gtf").contains("comisd xmm1, xmm0\n    seta al\n"));
    assert!(float("gef").contains("comisd xmm1, xmm0\n    setae al\n"));
}

#[test]
fn arm64_corrected_lowerings() {
    let mut sources = Sources::new();
    let text = "%entry main:\n ltf\n lef\n gtf\n f2u\n halt\n";
    let file = sources
        .add(Path::new("t.basm"), text.as_bytes().to_vec())
        .unwrap();
    let asm = Assembler::new(&mut sources, Vec::new())
        .assemble(file)
        .unwrap();
    let t = String::from_utf8(basm::gas_arm64(&asm).unwrap()).unwrap();
    // After `fcmp`, NaN sets V: `LT` and `LE` would be true.
    assert!(
        t.contains("    // ltf\n")
            && t.contains("cset x1, MI\n")
            && t.contains("cset x1, LS\n")
            && t.contains("cset x1, GT\n")
    );
    assert!(!t.contains("cset x1, LT") && !t.contains("cset x1, LE"));
    assert!(t.contains(
        "    fcvtzs x9, d0\n    fcvtzu x10, d0\n    fcmp d0, #0.0\n    csel x9, x10, x9, GE\n"
    ));
}
