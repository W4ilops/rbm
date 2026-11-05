//! Building blocks for the natives built into `bme` and `bmr`. They have the
//! [`Native`](crate::Native) ABI, so they share one table with natives loaded
//! from shared objects. [`write_to`] holds no state and sets no process policy:
//! where the bytes go, and what a failed output means, is up to the caller.
//! [`write_stdout`] is the policy of the executables that print to standard
//! output.

use std::io::Write;
use std::ops::Range;

use crate::fault::Fault;
use crate::format::MEMORY_CAPACITY;
use crate::types::Word;
use crate::vm::Bm;

/// The `(addr, count)` operands of `write` as a range of VM memory.
///
/// Upstream rejects `addr + count >= 640000`, so a write that ends exactly at
/// the last byte is refused. That is defined behaviour and is kept.
fn write_range(vm: &Bm) -> Result<Range<usize>, Fault> {
    let sp = vm.stack_size as usize;
    if sp < 2 {
        return Err(Fault::StackUnderflow);
    }
    let addr = vm.stack[sp - 2].as_u64();
    let count = vm.stack[sp - 1].as_u64();
    match addr.checked_add(count) {
        Some(end) if addr < MEMORY_CAPACITY && end < MEMORY_CAPACITY => {
            Ok(addr as usize..end as usize)
        }
        _ => Err(Fault::IllegalMemoryAccess),
    }
}

/// Upstream's `write` as the executables use it: the bytes go to standard
/// output. Other output errors are ignored, as `fwrite`'s result is upstream.
/// A closed pipe normally kills the process with `SIGPIPE` before this
/// returns; where that signal is not fatal the process ends here, with the
/// status a shell reports for it (141).
///
/// # Safety
/// `vm` is valid and exclusive, as for every [`crate::Native`].
pub unsafe extern "C" fn write_stdout(vm: *mut Bm) -> u32 {
    // SAFETY: guaranteed by the caller.
    unsafe {
        write_to(vm, |bytes| {
            let written = std::io::stdout().lock().write_all(bytes);
            if matches!(written, Err(ref e) if e.kind() == std::io::ErrorKind::BrokenPipe) {
                std::process::exit(141);
            }
        })
    }
}

/// The body of upstream's `write` native: takes `addr` and `count` from the
/// stack, passes that range of memory to `sink`, pops both operands and
/// returns 0. Returns the `Err` code of a fault, leaving the stack as it was,
/// if the operands are missing or out of range; `sink` is not called then.
///
/// # Safety
/// `vm` is valid and exclusive, as for every [`crate::Native`].
pub unsafe fn write_to(vm: *mut Bm, sink: impl FnOnce(&[u8])) -> u32 {
    // SAFETY: guaranteed by the caller.
    let vm = unsafe { &mut *vm };
    match write_range(vm) {
        Ok(range) => {
            sink(&vm.memory[range]);
            vm.stack_size -= 2;
            0
        }
        Err(fault) => fault.code(),
    }
}

/// `external`: replaces the address on top of the stack with the host address
/// of that byte of VM memory, for native libraries.
///
/// # Validity contract
/// Upstream programs rely on such an address outliving the call: the word sits
/// on the VM stack across instructions, libraries keep it (the SDL example
/// hands `memory + offset` to SDL, which uses it in later calls), and the VM
/// reads and writes the same bytes in between. So the address is valid, for
/// reads and writes of any byte of that machine's `memory` (not of the rest of
/// the machine through it: stack, program and so on are reached through the
/// `Bm*` a native is given):
/// - from the `external` call until the owning [`Vm`](crate::Vm) is dropped,
///   including the destructors of loaded objects, which run during the drop
///   before the machine is freed;
/// - across any number of instructions, `Vm::run`/`step`/`push`/`memory_mut`
///   calls, moves of the `Vm` handle, and [`Vm::load`](crate::Vm::load), which
///   resets in place: the address then names the same byte, now zero;
/// - only by code that runs inside a native call, or between instructions in
///   code that is not the VM. The VM does not execute while a native runs, and
///   Rust code outside natives must not use the address while the VM runs
///   (it cannot: the VM needs `&mut Vm`).
///
/// It is not valid after the `Vm` is dropped (use after free, as in C after
/// the owner exits), nor for another `Vm`, nor beyond `memory[640000]`.
///
/// Why this holds under Rust's rules: the address is derived from the root
/// pointer the VM passes to natives, never from a reference, and the VM makes
/// references to the machine only between native calls and from that same root
/// (see the `vm` module); Miri checks it under Stacked and Tree Borrows
/// (`tests/native_ptr.rs`). Rust code that dereferences such a word must make
/// the pointer with `with_exposed_provenance(_mut)`.
///
/// # Safety
/// `vm` is valid and exclusive, as for every [`crate::Native`], and carries
/// permission over the whole machine: a pointer made from a reference to one
/// byte or to `memory` alone would not.
pub unsafe extern "C" fn external(vm: *mut Bm) -> u32 {
    // SAFETY: guaranteed by the caller. All accesses go through the raw
    // pointer, with no reference to the machine or to a byte of it, so the
    // address handed out keeps `vm`'s provenance over the whole allocation.
    // `expose_provenance` makes it usable by code that gets it as an integer.
    unsafe {
        let sp = (*vm).stack_size as usize;
        if sp < 1 {
            return Fault::StackUnderflow.code();
        }
        let addr = (*vm).stack[sp - 1].as_u64();
        if addr >= MEMORY_CAPACITY {
            return Fault::IllegalMemoryAccess.code();
        }
        let byte = (&raw mut (*vm).memory).cast::<u8>().add(addr as usize);
        (*vm).stack[sp - 1] = Word::from_u64(byte.expose_provenance() as u64);
    }
    0
}
