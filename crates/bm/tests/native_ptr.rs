//! Pointer and aliasing tests for natives and `external`, small enough to run
//! under Miri (`cargo +nightly miri test -p bm --test native_ptr`). The natives
//! here are written like C ones: raw pointers at the offsets pinned by
//! `layout.rs`, no references to the machine. A pointer made by `external` is
//! stashed in a static, so it is used in later VM steps, as an SDL surface
//! would use the memory it was given.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use bm::natives::external;
use bm::{Bm, Fault, Op, Program, RawInst, Vm, Word};

static STASH: AtomicUsize = AtomicUsize::new(0);
/// Tests that use `STASH` hold this, since tests run in parallel threads.
static STASH_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    STASH_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
const STACK_SIZE_OFFSET: usize = 8192;

/// # Safety
/// `p` is the machine pointer passed to a native.
unsafe fn top(p: *mut Bm) -> *mut u64 {
    // SAFETY: `stack_size` is at offset 8192, the stack at 0, both inside `*p`.
    unsafe {
        let sp = p.cast::<u8>().add(STACK_SIZE_OFFSET).cast::<u64>();
        assert!(*sp >= 1);
        p.cast::<u64>().add(*sp as usize - 1)
    }
}

/// # Safety
/// `p` is the machine pointer passed to a native.
unsafe fn drop_one(p: *mut Bm) {
    // SAFETY: as in `top`.
    unsafe { *p.cast::<u8>().add(STACK_SIZE_OFFSET).cast::<u64>() -= 1 };
}

/// Pops a host address into the stash.
unsafe extern "C" fn stash(p: *mut Bm) -> u32 {
    // SAFETY: called by the machine with itself.
    unsafe {
        STASH.store(*top(p) as usize, SeqCst);
        drop_one(p);
    }
    0
}

/// Replaces the top word with the byte at the stashed address.
unsafe extern "C" fn peek(p: *mut Bm) -> u32 {
    // SAFETY: called by the machine with itself; the stash holds an address of
    // a byte of this machine's memory.
    unsafe {
        *top(p) = u64::from(std::ptr::with_exposed_provenance::<u8>(STASH.load(SeqCst)).read())
    };
    0
}

/// Pops a value and stores its low byte at the stashed address.
unsafe extern "C" fn poke(p: *mut Bm) -> u32 {
    // SAFETY: as in `peek`.
    unsafe {
        let v = *top(p) as u8;
        drop_one(p);
        std::ptr::with_exposed_provenance_mut::<u8>(STASH.load(SeqCst)).write(v);
    }
    0
}

/// Pushes the byte the top word's address points to, through its own pointer
/// word (no stash): the top word is a host address.
unsafe extern "C" fn deref_top(p: *mut Bm) -> u32 {
    // SAFETY: the top word is an address made by `external`.
    unsafe {
        *top(p) = u64::from(std::ptr::with_exposed_provenance::<u8>(*top(p) as usize).read())
    };
    0
}

unsafe extern "C" fn bump(p: *mut Bm) -> u32 {
    // SAFETY: called by the machine with itself.
    unsafe { *top(p) += 1 };
    0
}

unsafe extern "C" fn fail_unknown(_: *mut Bm) -> u32 {
    4242
}

fn prog(insts: &[(Op, u64)]) -> Program {
    Program {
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
    }
}

fn machine(p: &Program) -> Vm {
    let mut vm = Vm::new();
    vm.load(p).unwrap();
    for n in [external, stash, peek, poke, deref_top, bump] {
        vm.push_native(n).unwrap();
    }
    vm
}

fn w(x: u64) -> Word {
    Word::from_u64(x)
}

const EXTERNAL: u64 = 0;
const STASH_: u64 = 1;
const PEEK: u64 = 2;
const POKE: u64 = 3;
const DEREF: u64 = 4;
const BUMP: u64 = 5;

#[test]
fn init_and_drop() {
    let vm = Vm::new();
    assert!(vm.stack().is_empty());
    assert!(vm.memory()[..64].iter().all(|&b| b == 0));
    drop(vm);
}

#[test]
fn native_reads_and_writes_the_stack() {
    let mut vm = machine(&prog(&[(Op::Push, 41), (Op::Native, BUMP), (Op::Halt, 0)]));
    vm.run(-1).unwrap();
    assert_eq!(vm.stack(), [w(42)]);
}

#[test]
fn unknown_native_code_is_a_fault() {
    let mut vm = Vm::new();
    vm.load(&prog(&[(Op::Native, 0)])).unwrap();
    vm.push_native(fail_unknown).unwrap();
    assert_eq!(vm.run(-1), Err(Fault::UnknownNativeError));
    assert_eq!(vm.ip(), 0);
}

#[test]
fn external_pointer_survives_many_instructions() {
    let _guard = lock();
    let mut vm = machine(&prog(&[
        (Op::Push, 100),
        (Op::Native, EXTERNAL),
        (Op::Native, STASH_),
        // the VM writes memory while C holds the address ...
        (Op::Push, 100),
        (Op::Push, 0x11),
        (Op::Write8, 0),
        (Op::Push, 0),
        (Op::Native, PEEK),
        // ... and C writes while the VM reads it back
        (Op::Push, 0x77),
        (Op::Native, POKE),
        (Op::Push, 100),
        (Op::Read8U, 0),
        (Op::Halt, 0),
    ]));
    vm.run(-1).unwrap();
    assert_eq!(vm.stack(), [w(0x11), w(0x77)]);
}

#[test]
fn external_pointer_word_stays_on_the_stack_across_steps() {
    // The address word is kept on the VM stack, shuffled around, and
    // dereferenced by a later native.
    let mut vm = machine(&prog(&[
        (Op::Push, 7),
        (Op::Native, EXTERNAL),
        (Op::Push, 1),
        (Op::Push, 2),
        (Op::PlusI, 0),
        (Op::Drop, 0),
        (Op::Dup, 0),
        (Op::Native, DEREF),
        (Op::Halt, 0),
    ]));
    vm.memory_mut()[7] = 0x5a;
    vm.run(-1).unwrap();
    assert_eq!(vm.stack().len(), 2);
    assert_eq!(vm.stack()[1], w(0x5a));
}

#[test]
fn address_is_stable_when_the_handle_moves() {
    let mut vm = machine(&prog(&[
        (Op::Push, 9),
        (Op::Native, EXTERNAL),
        (Op::Halt, 0),
    ]));
    vm.run(-1).unwrap();
    let addr = vm.stack()[0].as_u64();
    let boxed = Box::new(vm);
    let mut v = vec![*boxed];
    let mut vm = v.pop().unwrap();
    assert_eq!(vm.stack()[0].as_u64(), addr);
    assert_eq!(vm.memory().as_ptr() as u64 + 9, addr);
    // the old address still works after the moves, from a native, in a new step
    vm.memory_mut()[9] = 0x33;
    vm.push_native(deref_top).unwrap();
    vm.load(&prog(&[(Op::Native, 0), (Op::Halt, 0)])).unwrap();
    vm.push_native(deref_top).unwrap();
    vm.memory_mut()[9] = 0x34;
    vm.push(w(addr)).unwrap();
    vm.run(-1).unwrap();
    assert_eq!(vm.stack(), [w(0x34)]);
}

#[test]
fn reload_keeps_addresses_and_zeroes_contents() {
    let _guard = lock();
    let p = prog(&[
        (Op::Push, 50),
        (Op::Native, EXTERNAL),
        (Op::Native, STASH_),
        (Op::Push, 0x99),
        (Op::Native, POKE),
        (Op::Halt, 0),
    ]);
    let mut vm = machine(&p);
    vm.run(-1).unwrap();
    assert_eq!(vm.memory()[50], 0x99);
    let before = vm.memory().as_ptr();
    vm.load(&p).unwrap();
    assert_eq!(vm.memory().as_ptr(), before);
    assert_eq!(vm.memory()[50], 0);
    assert!(vm.stack().is_empty());
    // the address stashed by the first run still names the same byte of the
    // same machine: a native sees the zero, then a write through it shows up
    for n in [external, stash, peek, poke] {
        vm.push_native(n).unwrap();
    }
    vm.load(&prog(&[
        (Op::Push, 0),
        (Op::Native, PEEK),
        (Op::Push, 0x42),
        (Op::Native, POKE),
        (Op::Push, 50),
        (Op::Read8U, 0),
        (Op::Halt, 0),
    ]))
    .unwrap();
    // `load` drops natives: register again, in the order of the constants
    for n in [external, stash, peek, poke] {
        vm.push_native(n).unwrap();
    }
    vm.run(-1).unwrap();
    assert_eq!(vm.stack(), [w(0), w(0x42)]);
}

#[test]
fn failed_load_leaves_the_machine_alone_and_run_is_repeatable() {
    let mut vm = Vm::new();
    let too_big = prog(&vec![(Op::Nop, 0); 1025]);
    // An untouched machine stays loadable after a failed load ...
    assert!(vm.load(&too_big).is_err());
    vm.load(&prog(&[(Op::Push, 1), (Op::Halt, 0)])).unwrap();
    vm.run(-1).unwrap();
    assert_eq!(vm.stack(), [w(1)]);
    // ... and a touched one keeps its state.
    assert!(vm.load(&too_big).is_err());
    assert_eq!((vm.stack(), vm.ip()), (&[w(1)][..], 1));
    // running a halted machine does nothing, repeatedly
    for _ in 0..3 {
        vm.run(-1).unwrap();
    }
    assert_eq!((vm.stack(), vm.ip()), (&[w(1)][..], 1));
}
