//! Per-opcode behavior of `Vm::step`. Expectations are written by hand from
//! upstream's `bm_execute_inst` and the deliberate deviations listed in the
//! `vm` module documentation; `difftest vm`
//! compares the defined cases with the C reference. Failing instructions must
//! leave stack, `ip` and memory untouched.

use bm::{Bm, Fault, Op, Program, RawInst, Vm, Word};

const MIN: u64 = i64::MIN as u64;
const MAX: u64 = u64::MAX;

const fn f(x: f64) -> u64 {
    x.to_bits()
}

const fn n(x: i64) -> u64 {
    x as u64
}

fn vm_with(insts: &[(Op, u64)], stack: &[u64]) -> Vm {
    let program = Program {
        entry: 0,
        insts: insts
            .iter()
            .map(|&(op, operand)| RawInst {
                op: op as u32,
                operand,
            })
            .collect(),
        memory: vec![],
        memory_capacity: 0,
        externals: vec![],
    };
    let mut vm = Vm::new();
    vm.load(&program).unwrap();
    for &w in stack {
        vm.push(Word::from_u64(w)).unwrap();
    }
    vm
}

fn words(vm: &Vm) -> Vec<u64> {
    vm.stack().iter().map(|w| w.as_u64()).collect()
}

enum Want {
    /// New stack contents and `ip`.
    Ok(Vec<u64>, u64),
    Fault(Fault),
}

struct Case {
    op: Op,
    operand: u64,
    stack: Vec<u64>,
    want: Want,
}

fn ok(op: Op, operand: u64, stack: &[u64], out: &[u64]) -> Case {
    jump(op, operand, stack, out, 1)
}

fn jump(op: Op, operand: u64, stack: &[u64], out: &[u64], ip: u64) -> Case {
    Case {
        op,
        operand,
        stack: stack.to_vec(),
        want: Want::Ok(out.to_vec(), ip),
    }
}

fn bad(op: Op, operand: u64, stack: &[u64], fault: Fault) -> Case {
    Case {
        op,
        operand,
        stack: stack.to_vec(),
        want: Want::Fault(fault),
    }
}

fn check(c: &Case) {
    let mut vm = vm_with(&[(c.op, c.operand)], &c.stack);
    let result = vm.step();
    let label = format!("{:?} {:#x} on {:x?}", c.op, c.operand, c.stack);
    match &c.want {
        Want::Ok(out, ip) => {
            assert_eq!(result, Ok(()), "{label}");
            assert_eq!(&words(&vm), out, "{label}: stack");
            assert_eq!(vm.ip(), *ip, "{label}: ip");
        }
        Want::Fault(fault) => {
            assert_eq!(result, Err(*fault), "{label}");
            assert_eq!(words(&vm), c.stack, "{label}: stack must be unchanged");
            assert_eq!(vm.ip(), 0, "{label}: ip must be unchanged");
        }
    }
}

fn full() -> Vec<u64> {
    (0..1024).collect()
}

#[test]
fn stack_and_control() {
    use Fault::*;
    use Op::*;
    let full = full();
    let mut full_after_drop = full.clone();
    full_after_drop.pop();
    let mut full_dup = full[..1023].to_vec();
    full_dup.push(1022);
    let cases = [
        ok(Nop, 0, &[7], &[7]),
        ok(Push, 5, &[], &[5]),
        ok(Push, MAX, &[1], &[1, MAX]),
        bad(Push, 5, &full, StackOverflow),
        ok(Drop, 0, &[1, 2], &[1]),
        bad(Drop, 0, &[], StackUnderflow),
        ok(Dup, 0, &[1, 2], &[1, 2, 2]),
        ok(Dup, 1, &[1, 2], &[1, 2, 1]),
        ok(Dup, 2, &[1, 2, 3], &[1, 2, 3, 1]),
        bad(Dup, 0, &[], StackUnderflow),
        bad(Dup, 2, &[1, 2], StackUnderflow),
        bad(Dup, 1, &[1], StackUnderflow),
        bad(Dup, MAX, &[1, 2], StackUnderflow),
        bad(Dup, 0, &full, StackOverflow),
        bad(Dup, MAX, &full, StackOverflow),
        ok(Swap, 0, &[1, 2], &[1, 2]),
        ok(Swap, 1, &[1, 2, 3], &[1, 3, 2]),
        ok(Swap, 2, &[1, 2, 3], &[3, 2, 1]),
        bad(Swap, 0, &[], StackUnderflow),
        bad(Swap, 3, &[1, 2, 3], StackUnderflow),
        bad(Swap, MAX, &[1, 2, 3], StackUnderflow),
        jump(Jmp, 9, &[4], &[4], 9),
        jump(Jmp, MAX, &[], &[], MAX),
        jump(JmpIf, 9, &[1], &[], 9),
        jump(JmpIf, 9, &[MAX], &[], 9),
        jump(JmpIf, 9, &[0], &[], 1),
        jump(JmpIf, 9, &[5, 0], &[5], 1),
        bad(JmpIf, 9, &[], StackUnderflow),
        jump(Call, 9, &[], &[1], 9),
        jump(Call, 0, &[3], &[3, 1], 0),
        bad(Call, 9, &full, StackOverflow),
        jump(Ret, 0, &[6], &[], 6),
        jump(Ret, 0, &[1, 6], &[1], 6),
        bad(Ret, 0, &[], StackUnderflow),
        jump(Halt, 0, &[1], &[1], 0),
    ];
    for c in &cases {
        check(c);
    }
    // One word of room: push succeeds and fills the stack.
    let mut vm = vm_with(&[(Push, 1)], &full[..1023]);
    assert_eq!(vm.step(), Ok(()));
    assert_eq!(vm.stack().len(), 1024);
    // `drop` on a full stack and `dup` on 1023.
    let mut vm = vm_with(&[(Drop, 0)], &full);
    vm.step().unwrap();
    assert_eq!(words(&vm), full_after_drop);
    let mut vm = vm_with(&[(Dup, 0)], &full[..1023]);
    vm.step().unwrap();
    assert_eq!(words(&vm), full_dup);
}

#[test]
fn integer_arithmetic() {
    use Fault::*;
    use Op::*;
    let cases = [
        ok(PlusI, 0, &[2, 3], &[5]),
        ok(PlusI, 0, &[MAX, 1], &[0]),
        ok(PlusI, 0, &[1, 2, 3], &[1, 5]),
        ok(MinusI, 0, &[5, 3], &[2]),
        ok(MinusI, 0, &[0, 1], &[MAX]),
        ok(MultI, 0, &[n(-3), 4], &[n(-12)]),
        ok(MultI, 0, &[MIN, 2], &[0]),
        ok(MultI, 0, &[MIN, n(-1)], &[MIN]),
        ok(MultU, 0, &[1 << 63, 2], &[0]),
        ok(MultU, 0, &[MAX, MAX], &[1]),
        ok(DivI, 0, &[n(-7), 2], &[n(-3)]),
        ok(DivI, 0, &[7, n(-2)], &[n(-3)]),
        ok(DivI, 0, &[MIN, 1], &[MIN]),
        ok(DivI, 0, &[MIN, 2], &[n(i64::MIN / 2)]),
        ok(DivI, 0, &[5, n(-1)], &[n(-5)]),
        bad(DivI, 0, &[MIN, n(-1)], ArithmeticOverflow),
        bad(DivI, 0, &[5, 0], DivByZero),
        bad(DivI, 0, &[MIN, 0], DivByZero),
        bad(DivI, 0, &[0], StackUnderflow),
        bad(DivI, 0, &[], StackUnderflow),
        ok(DivU, 0, &[MAX, 2], &[MAX / 2]),
        ok(DivU, 0, &[0, 5], &[0]),
        bad(DivU, 0, &[5, 0], DivByZero),
        bad(DivU, 0, &[0], StackUnderflow),
        bad(DivU, 0, &[], StackUnderflow),
        ok(ModI, 0, &[n(-7), 2], &[n(-1)]),
        ok(ModI, 0, &[7, n(-2)], &[1]),
        ok(ModI, 0, &[MIN, n(-1)], &[0]),
        ok(ModI, 0, &[7, n(-1)], &[0]),
        ok(ModI, 0, &[MIN, 2], &[0]),
        bad(ModI, 0, &[5, 0], DivByZero),
        bad(ModI, 0, &[0], StackUnderflow),
        bad(ModI, 0, &[], StackUnderflow),
        ok(ModU, 0, &[MAX, 10], &[MAX % 10]),
        bad(ModU, 0, &[5, 0], DivByZero),
        bad(ModU, 0, &[0], StackUnderflow),
        bad(ModU, 0, &[], StackUnderflow),
        ok(AndB, 0, &[0b1100, 0b1010], &[0b1000]),
        ok(OrB, 0, &[0b1100, 0b1010], &[0b1110]),
        ok(Xor, 0, &[0b1100, 0b1010], &[0b0110]),
        ok(NotB, 0, &[0], &[MAX]),
        ok(NotB, 0, &[MAX], &[0]),
        ok(Not, 0, &[0], &[1]),
        ok(Not, 0, &[1], &[0]),
        ok(Not, 0, &[MAX], &[0]),
        ok(Shl, 0, &[1, 0], &[1]),
        ok(Shl, 0, &[1, 63], &[1 << 63]),
        ok(Shl, 0, &[MAX, 4], &[MAX << 4]),
        ok(Shr, 0, &[MAX, 63], &[1]),
        ok(Shr, 0, &[MAX, 0], &[MAX]),
        bad(Shl, 0, &[1, 64], InvalidShift),
        bad(Shr, 0, &[1, 64], InvalidShift),
        bad(Shl, 0, &[1, MAX], InvalidShift),
        bad(Shr, 0, &[MAX, 1 << 32], InvalidShift),
        bad(Shl, 0, &[1], StackUnderflow),
        bad(Shr, 0, &[], StackUnderflow),
    ];
    for c in &cases {
        check(c);
    }
}

#[test]
fn comparisons() {
    use Op::*;
    // a < b, a == b, a > b for each family; columns eq ge gt le lt ne.
    let rel = |lt: bool, eq: bool, gt: bool| [eq, gt || eq, gt, lt || eq, lt, !eq];
    type Maker = fn(i64) -> u64;
    let families: [([Op; 6], Maker); 3] = [
        ([EqI, GeI, GtI, LeI, LtI, NeI], |x| x as u64),
        ([EqU, GeU, GtU, LeU, LtU, NeU], |x| x as u64),
        ([EqF, GeF, GtF, LeF, LtF, NeF], |x| (x as f64).to_bits()),
    ];
    for (ops, make) in families {
        for (a, b, r) in [
            (1, 2, rel(true, false, false)),
            (2, 2, rel(false, true, false)),
            (3, 2, rel(false, false, true)),
        ] {
            for (op, want) in ops.into_iter().zip(r) {
                check(&ok(op, 0, &[make(a), make(b)], &[u64::from(want)]));
            }
        }
    }
    // Sign matters for i and not for u.
    check(&ok(LtI, 0, &[n(-1), 0], &[1]));
    check(&ok(LtU, 0, &[n(-1), 0], &[0]));
    check(&ok(GtU, 0, &[MAX, 0], &[1]));
    check(&ok(GtI, 0, &[MIN, MAX], &[0]));
    // Floats: -0.0 == 0.0, NaN unordered, infinities.
    check(&ok(EqF, 0, &[f(-0.0), f(0.0)], &[1]));
    check(&ok(NeF, 0, &[f(f64::NAN), f(f64::NAN)], &[1]));
    for op in [EqF, GeF, GtF, LeF, LtF] {
        check(&ok(op, 0, &[f(f64::NAN), f(1.0)], &[0]));
    }
    check(&ok(LtF, 0, &[f(f64::NEG_INFINITY), f(f64::INFINITY)], &[1]));
    for op in [EqI, EqU, EqF, NeI, LtU, GeF] {
        check(&bad(op, 0, &[1], Fault::StackUnderflow));
        check(&bad(op, 0, &[], Fault::StackUnderflow));
    }
}

#[test]
fn float_arithmetic_and_casts() {
    use Fault::*;
    use Op::*;
    let cases = [
        ok(PlusF, 0, &[f(1.5), f(2.25)], &[f(3.75)]),
        ok(MinusF, 0, &[f(1.5), f(2.25)], &[f(-0.75)]),
        ok(MultF, 0, &[f(1.5), f(-2.0)], &[f(-3.0)]),
        ok(DivF, 0, &[f(1.0), f(4.0)], &[f(0.25)]),
        ok(DivF, 0, &[f(1.0), f(0.0)], &[f(f64::INFINITY)]),
        ok(DivF, 0, &[f(-1.0), f(0.0)], &[f(f64::NEG_INFINITY)]),
        ok(PlusF, 0, &[f(f64::MAX), f(f64::MAX)], &[f(f64::INFINITY)]),
        bad(PlusF, 0, &[f(1.0)], StackUnderflow),
        bad(DivF, 0, &[], StackUnderflow),
        ok(I2F, 0, &[n(-1)], &[f(-1.0)]),
        ok(I2F, 0, &[MIN], &[f(-9223372036854775808.0)]),
        ok(U2F, 0, &[MAX], &[f(18446744073709551616.0)]),
        ok(U2F, 0, &[3], &[f(3.0)]),
        ok(F2I, 0, &[f(2.9)], &[2]),
        ok(F2I, 0, &[f(-2.9)], &[n(-2)]),
        ok(F2I, 0, &[f(-0.0)], &[0]),
        ok(F2I, 0, &[f(1e300)], &[i64::MAX as u64]),
        ok(F2I, 0, &[f(-1e300)], &[MIN]),
        ok(F2I, 0, &[f(f64::INFINITY)], &[i64::MAX as u64]),
        ok(F2I, 0, &[f(f64::NEG_INFINITY)], &[MIN]),
        ok(F2I, 0, &[f(f64::NAN)], &[0]),
        ok(F2U, 0, &[f(3.7)], &[3]),
        ok(F2U, 0, &[f(-1.0)], &[MAX]),
        ok(F2U, 0, &[f(1e300)], &[MAX]),
        ok(F2U, 0, &[f(-1e300)], &[MIN]),
        ok(F2U, 0, &[f(f64::INFINITY)], &[MAX]),
        ok(F2U, 0, &[f(f64::NEG_INFINITY)], &[MIN]),
        ok(F2U, 0, &[f(9_223_372_036_854_775_808.0)], &[1 << 63]),
        ok(F2U, 0, &[f(f64::NAN)], &[0]),
        bad(I2F, 0, &[], StackUnderflow),
        bad(U2F, 0, &[], StackUnderflow),
        bad(F2I, 0, &[], StackUnderflow),
        bad(F2U, 0, &[], StackUnderflow),
    ];
    for c in &cases {
        check(c);
    }
    // 0.0 / 0.0 is NaN; payload and sign are the hardware's.
    let mut vm = vm_with(&[(DivF, 0)], &[f(0.0), f(0.0)]);
    vm.step().unwrap();
    assert!(vm.stack()[0].as_f64().is_nan());
}

fn vm_mem(op: Op, stack: &[u64]) -> Vm {
    let mut vm = vm_with(&[(op, 0)], stack);
    vm.memory_mut()[..16].copy_from_slice(&[
        0xff, 0xfe, 3, 4, 5, 6, 7, 0x88, 9, 10, 11, 12, 13, 14, 15, 16,
    ]);
    let end = vm.memory().len();
    vm.memory_mut()[end - 8..].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 0x80]);
    vm
}

#[test]
fn memory_reads() {
    use Op::*;
    let mem = vm_mem(Nop, &[]);
    let m = mem.memory();
    let at = |a: usize| &m[a..];
    let cases: [(Op, u64, u64); 8] = [
        (Read8U, 0, 0xff),
        (Read8I, 0, MAX),
        (Read16U, 0, u64::from(u16::from_ne_bytes([0xff, 0xfe]))),
        (
            Read16I,
            0,
            i64::from(i16::from_ne_bytes([0xff, 0xfe])) as u64,
        ),
        (
            Read32U,
            0,
            u64::from(u32::from_ne_bytes(at(0)[..4].try_into().unwrap())),
        ),
        (
            Read32I,
            0,
            i64::from(i32::from_ne_bytes(at(0)[..4].try_into().unwrap())) as u64,
        ),
        (
            Read64U,
            0,
            u64::from_ne_bytes(at(0)[..8].try_into().unwrap()),
        ),
        (
            Read64I,
            7,
            i64::from_ne_bytes(at(7)[..8].try_into().unwrap()) as u64,
        ),
    ];
    for (op, addr, want) in cases {
        let mut vm = vm_mem(op, &[addr]);
        vm.step().unwrap();
        assert_eq!(words(&vm), [want], "{op:?} at {addr}");
        assert_eq!(vm.ip(), 1);
    }
    // Boundaries: an access is valid exactly when it ends at or before 640000.
    let widths = [
        (Read8U, 1u64),
        (Read16U, 2),
        (Read32U, 4),
        (Read64U, 8),
        (Read8I, 1),
        (Read16I, 2),
        (Read32I, 4),
        (Read64I, 8),
    ];
    for (op, w) in widths {
        for (addr, valid) in [
            (640_000 - w, true),
            (640_000 - w + 1, false),
            (640_000, false),
            (640_001, false),
            (MAX, false),
            (MAX - w + 1, false),
        ] {
            let mut vm = vm_mem(op, &[addr]);
            let r = vm.step();
            if valid {
                assert_eq!(r, Ok(()), "{op:?} at {addr}");
            } else {
                assert_eq!(r, Err(Fault::IllegalMemoryAccess), "{op:?} at {addr}");
                assert_eq!(words(&vm), [addr], "stack unchanged");
                assert_eq!(vm.ip(), 0);
            }
        }
    }
    // Last bytes of memory are readable, with sign extension.
    let mut vm = vm_mem(Read64I, &[639_992]);
    vm.step().unwrap();
    assert_eq!(
        vm.stack()[0].as_i64(),
        i64::from_ne_bytes([1, 2, 3, 4, 5, 6, 7, 0x80])
    );
    for op in [Read8U, Read16I, Read32U, Read64I] {
        let mut vm = vm_mem(op, &[]);
        assert_eq!(vm.step(), Err(Fault::StackUnderflow));
    }
}

#[test]
fn memory_writes() {
    use Op::*;
    let widths = [(Write8, 1usize), (Write16, 2), (Write32, 4), (Write64, 8)];
    for (op, w) in widths {
        let wide = 0x1122_3344_5566_7788u64;
        let mut vm = vm_mem(op, &[100, wide]);
        vm.step().unwrap();
        assert_eq!(vm.stack().len(), 0, "{op:?} pops both operands");
        assert_eq!(vm.ip(), 1);
        assert_eq!(
            vm.memory()[100..100 + w],
            wide.to_ne_bytes()[..w],
            "{op:?} stores the low bytes"
        );
        assert!(
            vm.memory()[..100]
                .iter()
                .all(|&b| b == 0 || vm.memory()[..16].contains(&b))
        );
        assert_eq!(
            vm.memory()[100 + w],
            0,
            "{op:?} does not write past its width"
        );

        let end = 640_000 - w as u64;
        let mut vm = vm_mem(op, &[end, MAX]);
        vm.step().unwrap();
        assert_eq!(vm.memory()[end as usize..], MAX.to_ne_bytes()[..w]);

        for addr in [end + 1, 640_000, 640_001, MAX, MAX - w as u64 + 1] {
            let mut vm = vm_mem(op, &[addr, 0x55]);
            let before = vm.memory().to_vec();
            assert_eq!(
                vm.step(),
                Err(Fault::IllegalMemoryAccess),
                "{op:?} at {addr}"
            );
            assert_eq!(words(&vm), [addr, 0x55]);
            assert_eq!(vm.ip(), 0);
            assert_eq!(vm.memory(), before, "memory must be unchanged");
        }
        for stack in [&[][..], &[1]] {
            let mut vm = vm_mem(op, stack);
            assert_eq!(vm.step(), Err(Fault::StackUnderflow));
            assert_eq!(words(&vm), stack);
        }
    }
}

unsafe extern "C" fn push_42(vm: *mut Bm) -> u32 {
    // SAFETY: `step` passes a valid exclusive pointer.
    let vm = unsafe { &mut *vm };
    u32::from(vm.push(Word::from_u64(42)).is_err())
}

unsafe extern "C" fn fail_with_underflow(_: *mut Bm) -> u32 {
    Fault::StackUnderflow.code()
}

unsafe extern "C" fn fail_with_overflow_error(_: *mut Bm) -> u32 {
    Fault::ArithmeticOverflow.code()
}

unsafe extern "C" fn fail_with_garbage(_: *mut Bm) -> u32 {
    9999
}

#[test]
fn native_dispatch() {
    let program = [(Op::Native, 0), (Op::Native, 1), (Op::Native, 2)];
    let mut vm = vm_with(&program, &[]);
    assert_eq!(
        vm.step(),
        Err(Fault::IllegalOperand),
        "no natives registered"
    );
    vm.push_native(push_42).unwrap();
    vm.push_native(fail_with_underflow).unwrap();
    assert_eq!(vm.step(), Ok(()));
    assert_eq!((words(&vm), vm.ip()), (vec![42], 1));
    assert_eq!(vm.step(), Err(Fault::StackUnderflow));
    assert_eq!(vm.ip(), 1, "a failing native does not advance ip");
    // id == natives_size is out of range; upstream's `>` let it through.
    let mut vm = vm_with(&[(Op::Native, 2)], &[]);
    vm.push_native(push_42).unwrap();
    vm.push_native(push_42).unwrap();
    assert_eq!(vm.step(), Err(Fault::IllegalOperand));
    let mut vm = vm_with(&[(Op::Native, MAX)], &[]);
    vm.push_native(push_42).unwrap();
    assert_eq!(vm.step(), Err(Fault::IllegalOperand));
    // Codes returned by natives map to faults, including the new ones.
    let mut vm = vm_with(&[(Op::Native, 0)], &[]);
    vm.push_native(fail_with_overflow_error).unwrap();
    assert_eq!(vm.step(), Err(Fault::ArithmeticOverflow));
    let mut vm = vm_with(&[(Op::Native, 0)], &[]);
    vm.push_native(fail_with_garbage).unwrap();
    assert_eq!(vm.step(), Err(Fault::UnknownNativeError));
    // Capacity.
    let mut vm = Vm::new();
    for _ in 0..1024 {
        vm.push_native(push_42).unwrap();
    }
    assert_eq!(vm.push_native(push_42), Err(bm::CapacityError::Natives));
}

#[test]
fn instruction_pointer() {
    // Falling off the end, bad opcodes, bad entry.
    let mut vm = vm_with(&[(Op::Nop, 0)], &[]);
    assert_eq!(vm.run(-1), Err(Fault::IllegalInstAccess));
    assert_eq!(vm.ip(), 1);
    let mut vm = vm_with(&[], &[]);
    assert_eq!(vm.step(), Err(Fault::IllegalInstAccess));
    for bad_op in [64, 65, u32::MAX] {
        let program = Program {
            entry: 0,
            insts: vec![RawInst {
                op: bad_op,
                operand: 0,
            }],
            memory: vec![],
            memory_capacity: 0,
            externals: vec![],
        };
        let mut vm = Vm::new();
        vm.load(&program).unwrap();
        assert_eq!(vm.step(), Err(Fault::IllegalInst), "opcode {bad_op}");
        assert_eq!(vm.ip(), 0);
    }
    let program = Program {
        entry: 5,
        insts: vec![RawInst { op: 0, operand: 0 }],
        memory: vec![],
        memory_capacity: 0,
        externals: vec![],
    };
    let mut vm = Vm::new();
    vm.load(&program).unwrap();
    assert_eq!(vm.ip(), 5);
    assert_eq!(vm.step(), Err(Fault::IllegalInstAccess));
    // A wild jump is accepted; the fault comes at the next fetch (upstream timing).
    for target in [1, 1024, MAX] {
        let mut vm = vm_with(&[(Op::Jmp, target)], &[]);
        assert_eq!(vm.step(), Ok(()));
        assert_eq!(vm.ip(), target);
        assert_eq!(vm.step(), Err(Fault::IllegalInstAccess));
        assert_eq!(vm.ip(), target);
    }
    let mut vm = vm_with(&[(Op::Call, 77)], &[]);
    vm.step().unwrap();
    assert_eq!((vm.ip(), words(&vm)), (77, vec![1]));
    let mut vm = vm_with(&[(Op::Ret, 0)], &[MAX]);
    vm.step().unwrap();
    assert_eq!(vm.step(), Err(Fault::IllegalInstAccess));
}

#[test]
fn halt_and_step_limit() {
    let mut vm = vm_with(&[(Op::Push, 1), (Op::Halt, 0), (Op::Push, 2)], &[]);
    assert_eq!(vm.run(-1), Ok(()));
    assert!(vm.is_halted());
    assert_eq!(vm.ip(), 1, "halt leaves ip on the halt instruction");
    assert_eq!(words(&vm), [1]);
    assert_eq!(vm.run(-1), Ok(()), "a halted machine does nothing");
    assert_eq!(vm.ip(), 1);

    let looping = [(Op::Push, 1), (Op::Drop, 0), (Op::Jmp, 0)];
    let mut vm = vm_with(&looping, &[]);
    assert_eq!(vm.run(0), Ok(()));
    assert_eq!(vm.ip(), 0);
    assert_eq!(vm.run(1), Ok(()));
    assert_eq!(vm.ip(), 1);
    assert_eq!(vm.run(1000), Ok(()), "exhausting the limit is not an error");
    assert_eq!(vm.ip(), 1001 % 3);
    assert!(!vm.is_halted());

    // Fault inside run: state is that before the faulting instruction.
    let mut vm = vm_with(&[(Op::Push, 5), (Op::Push, 0), (Op::DivU, 0)], &[]);
    assert_eq!(vm.run(-1), Err(Fault::DivByZero));
    assert_eq!((vm.ip(), words(&vm)), (2, vec![5, 0]));
}

#[test]
fn stack_is_bounded() {
    // 1024 pushes fit; the 1025th faults and changes nothing.
    let mut vm = vm_with(&[(Op::Push, 7), (Op::Jmp, 0)], &[]);
    assert_eq!(vm.run(-1), Err(Fault::StackOverflow));
    assert_eq!((vm.stack().len(), vm.ip()), (1024, 0));
    let mut vm = vm_with(&[(Op::Call, 0)], &[]);
    assert_eq!(
        vm.run(5000),
        Err(Fault::StackOverflow),
        "unbounded recursion"
    );
    assert_eq!(vm.stack().len(), 1024);
    assert_eq!(vm.push(Word::from_u64(1)), Err(bm::CapacityError::Stack));
}

/// A stack and operand on which `op` succeeds, so that running it shows the
/// instruction really executes. The match has no wildcard: a new opcode does
/// not compile until it gets a witness.
fn witness(op: Op) -> (u64, Vec<u64>) {
    use Op::*;
    match op {
        Nop | Halt | Push => (0, vec![]),
        Jmp | Call => (1, vec![]),
        Drop | Not | NotB | I2F | U2F | F2I | F2U | Ret | JmpIf | Read8U | Read16U | Read32U
        | Read64U | Read8I | Read16I | Read32I | Read64I => (0, vec![0]),
        Dup | Swap => (1, vec![1, 2]),
        Native => (0, vec![]),
        PlusI | MinusI | MultI | MultU | PlusF | MinusF | MultF | DivF | EqF | GeF | GtF | LeF
        | LtF | NeF | EqI | GeI | GtI | LeI | LtI | NeI | EqU | GeU | GtU | LeU | LtU | NeU
        | AndB | OrB | Xor | Shr | Shl | Write8 | Write16 | Write32 | Write64 => (0, vec![6, 3]),
        DivI | DivU | ModI | ModU => (0, vec![6, 3]),
    }
}

#[test]
fn every_opcode_executes_successfully() {
    let mut executed = Vec::new();
    for op in Op::ALL {
        let (operand, stack) = witness(op);
        let mut vm = vm_with(&[(op, operand), (Op::Nop, 0)], &stack);
        if op == Op::Native {
            vm.push_native(push_42).unwrap();
        }
        let before = (words(&vm), vm.ip(), vm.is_halted());
        assert_eq!(vm.step(), Ok(()), "{op:?} must succeed on its witness");
        let after = (words(&vm), vm.ip(), vm.is_halted());
        assert_ne!(before, after, "{op:?} left the machine unchanged");
        executed.push(op);
    }
    assert_eq!(executed, Op::ALL, "every opcode was executed exactly once");
}

/// A native that writes through the address `external` produced, as C does.
unsafe extern "C" fn poke_through_external(vm: *mut Bm) -> u32 {
    // SAFETY: the machine passes itself, valid and exclusive.
    unsafe {
        let code = bm::natives::external(vm);
        if code != 0 {
            return code;
        }
        let vm = &mut *vm;
        let top = vm.stack().last().copied().unwrap();
        let p = std::ptr::with_exposed_provenance_mut::<u8>(top.as_u64() as usize);
        // The first and last byte reachable from the address: the permission
        // covers the rest of the memory, not just the byte it names.
        *p = 0xaa;
        *p.add(639_999 - 1000) = 0xbb;
    }
    0
}

#[test]
fn external_address_points_into_vm_memory() {
    let mut vm = vm_with(&[(Op::Push, 1000), (Op::Native, 0), (Op::Halt, 0)], &[]);
    vm.push_native(poke_through_external).unwrap();
    let base = vm.memory().as_ptr() as u64;
    vm.run(-1).unwrap();
    assert_eq!(words(&vm), [base + 1000]);
    assert_eq!(vm.memory()[1000], 0xaa);
    assert_eq!(vm.memory()[639_999], 0xbb);
    // Faults leave the stack alone.
    let mut vm = vm_with(&[(Op::Push, 640_000), (Op::Native, 0)], &[]);
    vm.push_native(poke_through_external).unwrap();
    assert_eq!(vm.run(-1), Err(Fault::IllegalMemoryAccess));
    assert_eq!(words(&vm), [640_000]);
}

#[test]
fn addresses_are_stable_for_the_life_of_the_vm() {
    let mut a = vm_with(&[(Op::Halt, 0)], &[]);
    let mut b = Vm::new();
    let (pa, pb) = (a.memory().as_ptr(), b.memory().as_ptr());
    assert_ne!(pa, pb);
    // Moving, swapping and boxing the handles never moves a machine.
    std::mem::swap(&mut a, &mut b);
    assert_eq!((a.memory().as_ptr(), b.memory().as_ptr()), (pb, pa));
    let boxed = Box::new(a);
    let a = *boxed;
    assert_eq!(a.memory().as_ptr(), pb);
    // Running and reloading keep the address.
    let mut vm = a;
    assert_eq!(
        vm.run(-1),
        Err(Fault::IllegalInstAccess),
        "no program loaded"
    );
    vm.load(&Program {
        entry: 0,
        insts: vec![],
        memory: vec![],
        memory_capacity: 0,
        externals: vec![],
    })
    .unwrap();
    assert_eq!(vm.memory().as_ptr(), pb);
}

fn image(insts: &[(Op, u64)], memory: &[u8]) -> Program {
    Program {
        entry: 0,
        insts: insts
            .iter()
            .map(|&(op, operand)| RawInst {
                op: op as u32,
                operand,
            })
            .collect(),
        memory: memory.to_vec(),
        memory_capacity: memory.len() as u64,
        externals: vec![bm::ExternalName::new(b"write").unwrap()],
    }
}

#[test]
fn load_resets_the_machine() {
    use Op::*;
    let mut vm = Vm::new();
    vm.load(&image(
        &[(Push, 7), (Push, 5000), (Write8, 0), (Halt, 0)],
        b"abc",
    ))
    .unwrap();
    vm.push_native(push_42).unwrap();
    vm.push(Word::from_u64(9)).unwrap();
    vm.memory_mut()[639_999] = 1;
    vm.run(-1).unwrap();
    assert!(vm.is_halted());
    assert_eq!(vm.memory()[5000], 0);

    let second = image(&[(Nop, 0)], b"zz");
    vm.load(&second).unwrap();
    assert_eq!((vm.ip(), vm.is_halted(), vm.stack().len()), (0, false, 0));
    assert_eq!(&vm.memory()[..3], b"zz\0", "image replaced, old bytes gone");
    assert!(vm.memory().iter().all(|&b| b == 0 || b == b'z'));
    assert_eq!(vm.expected_memory_size(), 2);
    assert_eq!(vm.program().len(), 1);
    assert_eq!(vm.externals().len(), 1);
    // Natives are cleared with everything else.
    let mut vm2 = vm_with(&[(Native, 0)], &[]);
    vm2.push_native(push_42).unwrap();
    vm2.load(&image(&[(Native, 0)], &[])).unwrap();
    assert_eq!(vm2.step(), Err(Fault::IllegalOperand));
    assert_eq!(vm2.push_native(push_42), Ok(()));
}

#[test]
fn failed_load_leaves_the_machine_alone() {
    let mut vm = vm_with(&[(Op::Nop, 0)], &[3]);
    let too_many = Program {
        insts: vec![RawInst { op: 0, operand: 0 }; 1025],
        ..image(&[], &[])
    };
    assert_eq!(vm.load(&too_many), Err(bm::CapacityError::Program));
    let too_much_memory = Program {
        memory: vec![0; 640_001],
        ..image(&[], &[])
    };
    assert_eq!(vm.load(&too_much_memory), Err(bm::CapacityError::Memory));
    assert_eq!((words(&vm), vm.program().len()), (vec![3], 1));
}

#[test]
fn large_vm_needs_no_big_stack() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let mut vm = vm_with(&[(Op::Push, 3), (Op::Halt, 0)], &[]);
            assert_eq!(vm.run(-1), Ok(()));
            assert_eq!(words(&vm), [3]);
        })
        .unwrap()
        .join()
        .unwrap();
}
