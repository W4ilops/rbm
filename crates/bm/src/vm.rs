//! The virtual machine.
//!
//! [`Bm`] has the memory layout of upstream's `struct Bm`, so native libraries
//! compiled against `bm.h` can be called with it; `tests/layout.rs` pins the
//! offsets. [`Vm`] owns one `Bm` on the heap and is what Rust callers use.
//!
//! Semantics follow `bm_execute_inst` wherever the C code is defined. Where it
//! is not, or where this port deliberately differs: out-of-range `dup`/`swap`
//! and all stack shortages give `StackUnderflow`; the division family checks
//! operand availability, then a zero divisor, then `INT64_MIN / -1`; shifts by
//! 64 or more give `InvalidShift`; memory accesses must fit entirely below
//! 640000; `native` rejects `id >= natives_size`; `f2i` saturates with NaN as
//! 0. Every deviation from a defined upstream result is listed in the
//! compatibility notes.
//!
//! A faulting instruction validates before it mutates: stack, `ip` and memory
//! are as they were before the instruction. Natives are the exception, since
//! they run arbitrary code.
//!
//! # Ownership and addresses
//! A `Bm` lives in one heap allocation created by [`Vm::new`] and freed when
//! the `Vm` drops. The `Vm` holds the allocation as a raw pointer, the *root*,
//! and hands out references to the machine only for the duration of one call;
//! safe code cannot move, swap or replace it. Its address, and that of every
//! byte of its memory, is fixed for the life of the `Vm`. Moving the `Vm`
//! handle moves only the pointer. [`Vm::load`] resets the machine in place, so
//! those addresses stay valid but their contents are zeroed and the stack is
//! emptied.
//!
//! Natives are called with the root pointer itself, at a point where no
//! reference to the machine exists (`Bm::step` hands the pending native back
//! to [`Vm`] instead of calling it). So an address a native derives from that
//! pointer, such as the one [`crate::natives::external`] makes, keeps its
//! permission over the allocation while the VM executes later instructions,
//! reloads, or the handle moves, as long as the `Vm` lives. See
//! `natives::external` for the contract.

use std::alloc::{Layout, alloc_zeroed, handle_alloc_error};
use std::ffi::OsStr;
use std::fmt;
use std::ops::Deref;
use std::ptr::NonNull;

use crate::fault::Fault;
use crate::format::{
    EXTERNALS_CAPACITY, ExternalName, MEMORY_CAPACITY, PROGRAM_CAPACITY, Program, RawInst,
};
use crate::inst::Op;
use crate::native_loader::{LoadError, NativeLoader};
use crate::types::Word;

pub const STACK_CAPACITY: usize = 1024;
pub const NATIVES_CAPACITY: usize = 1024;
const MEMORY: usize = MEMORY_CAPACITY as usize;

/// A native function: upstream's `Err (*)(Bm*)`. Returns 0 or an `Err` code.
///
/// A Rust function with this ABI that panics aborts the process (since Rust
/// 1.81 unwinding out of `extern "C"` is an abort), so a panic never unwinds
/// into the machine or into C. Unwinding of any other kind out of a native
/// (C++ exceptions, `longjmp` past the machine) is not supported.
///
/// # Safety
/// The pointer is valid and exclusive for the duration of the call and must
/// not be retained. A native that leaves `stack_size` above 1024 or `halt`
/// other than 0 or 1 breaks the machine's invariants: the Rust code indexes
/// with bounds checks, so the result is a panic, but writing an invalid `bool`
/// is undefined behaviour in the native itself.
pub type Native = unsafe extern "C" fn(*mut Bm) -> u32;

/// Which fixed capacity a [`Vm`] operation ran into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapacityError {
    Program,
    Memory,
    Externals,
    Natives,
    Stack,
}

impl fmt::Display for CapacityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self {
            CapacityError::Program => "program",
            CapacityError::Memory => "memory",
            CapacityError::Externals => "external names",
            CapacityError::Natives => "natives",
            CapacityError::Stack => "stack",
        };
        write!(f, "{what} capacity exceeded")
    }
}

impl std::error::Error for CapacityError {}

/// The machine state, laid out as upstream's `struct Bm`. It has no public
/// constructor; create machines with [`Vm::new`].
///
/// The all-zero byte pattern is a valid `Bm` (integers and bytes are 0,
/// `Word` and `RawInst` wrap integers, `Option<extern fn>` is `None` for null
/// by guarantee, `bool` is false) and is the state of a new machine.
#[repr(C)]
pub struct Bm {
    pub(crate) stack: [Word; STACK_CAPACITY],
    pub(crate) stack_size: u64,
    program: [RawInst; PROGRAM_CAPACITY as usize],
    program_size: u64,
    ip: u64,
    natives: [Option<Native>; NATIVES_CAPACITY],
    natives_size: usize,
    externals: [ExternalName; EXTERNALS_CAPACITY as usize],
    externals_size: usize,
    pub(crate) memory: [u8; MEMORY],
    expected_memory_size: usize,
    halt: bool,
}

/// Field offsets of [`Bm`], for the layout test and `difftest`.
#[doc(hidden)]
#[derive(Debug)]
pub struct BmLayout(pub [(&'static str, usize); 12]);

impl BmLayout {
    pub fn get() -> BmLayout {
        use std::mem::offset_of;
        BmLayout([
            ("stack", offset_of!(Bm, stack)),
            ("stack_size", offset_of!(Bm, stack_size)),
            ("program", offset_of!(Bm, program)),
            ("program_size", offset_of!(Bm, program_size)),
            ("ip", offset_of!(Bm, ip)),
            ("natives", offset_of!(Bm, natives)),
            ("natives_size", offset_of!(Bm, natives_size)),
            ("externals", offset_of!(Bm, externals)),
            ("externals_size", offset_of!(Bm, externals_size)),
            ("memory", offset_of!(Bm, memory)),
            ("expected_memory_size", offset_of!(Bm, expected_memory_size)),
            ("halt", offset_of!(Bm, halt)),
        ])
    }
}

impl fmt::Debug for Bm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bm")
            .field("ip", &self.ip)
            .field("stack_size", &self.stack_size)
            .field("program_size", &self.program_size)
            .field("halt", &self.halt)
            .finish_non_exhaustive()
    }
}

impl Bm {
    /// A zeroed machine on the heap (about 0.9 MB; it is never built on the stack).
    fn zeroed() -> Box<Bm> {
        let layout = Layout::new::<Bm>();
        // SAFETY: the layout has nonzero size.
        let p = unsafe { alloc_zeroed(layout) }.cast::<Bm>();
        if p.is_null() {
            handle_alloc_error(layout);
        }
        // SAFETY: `p` was allocated by the global allocator with `Bm`'s layout,
        // and the all-zero pattern is a valid `Bm` (see the type's docs).
        unsafe { Box::from_raw(p) }
    }

    /// Resets the machine to its new state (unless the caller knows it is
    /// still `reset`-free, i.e. zeroed), then installs a program:
    /// instructions, initial memory, external names, `ip = entry`. Natives are
    /// cleared too. A program that does not fit leaves the machine untouched.
    fn load(&mut self, p: &Program, reset: bool) -> Result<(), CapacityError> {
        if p.insts.len() > self.program.len() {
            return Err(CapacityError::Program);
        }
        if p.memory.len() > MEMORY {
            return Err(CapacityError::Memory);
        }
        if p.externals.len() > self.externals.len() {
            return Err(CapacityError::Externals);
        }
        if reset {
            // SAFETY: all-zero is a valid `Bm` and none of its fields needs dropping.
            unsafe { std::ptr::write_bytes(self, 0, 1) };
        }
        self.program[..p.insts.len()].copy_from_slice(&p.insts);
        self.program_size = p.insts.len() as u64;
        self.memory[..p.memory.len()].copy_from_slice(&p.memory);
        self.expected_memory_size = p.memory.len();
        self.externals[..p.externals.len()].clone_from_slice(&p.externals);
        self.externals_size = p.externals.len();
        self.ip = p.entry;
        Ok(())
    }

    fn push_native(&mut self, native: Native) -> Result<(), CapacityError> {
        let slot = self
            .natives
            .get_mut(self.natives_size)
            .ok_or(CapacityError::Natives)?;
        *slot = Some(native);
        self.natives_size += 1;
        Ok(())
    }

    pub fn push(&mut self, w: Word) -> Result<(), CapacityError> {
        let slot = self
            .stack
            .get_mut(self.stack_size as usize)
            .ok_or(CapacityError::Stack)?;
        *slot = w;
        self.stack_size += 1;
        Ok(())
    }

    /// The live part of the stack, bottom first.
    pub fn stack(&self) -> &[Word] {
        &self.stack[..self.stack_size as usize]
    }

    pub fn ip(&self) -> u64 {
        self.ip
    }

    pub fn is_halted(&self) -> bool {
        self.halt
    }

    fn set_halted(&mut self, halt: bool) {
        self.halt = halt;
    }

    pub fn memory(&self) -> &[u8] {
        &self.memory
    }

    pub fn memory_mut(&mut self) -> &mut [u8] {
        &mut self.memory
    }

    /// Size of the memory image the program file declared.
    pub fn expected_memory_size(&self) -> usize {
        self.expected_memory_size
    }

    pub fn program(&self) -> &[RawInst] {
        &self.program[..self.program_size as usize]
    }

    /// Names of the program's external natives, in file order.
    pub fn externals(&self) -> &[ExternalName] {
        &self.externals[..self.externals_size]
    }

    /// Executes up to `limit` instructions (negative: no limit) or until the
    /// machine halts, or stops before the next native call, which counts as a
    /// step and is returned for the caller to make. Returns the remaining
    /// limit. Running out of steps is not an error, as upstream.
    fn run_to_native(&mut self, mut limit: i32) -> Result<(i32, Option<Native>), Fault> {
        while limit != 0 && !self.halt {
            if let Some(native) = self.step()? {
                return Ok((limit, Some(native)));
            }
            if limit > 0 {
                limit -= 1;
            }
        }
        Ok((limit, None))
    }

    /// Completes a native call that returned `code`.
    fn native_returned(&mut self, code: u32) -> Result<(), Fault> {
        if code != 0 {
            return Err(Fault::from_code(code).unwrap_or(Fault::UnknownNativeError));
        }
        self.ip += 1;
        Ok(())
    }

    /// Replaces the top two words with `f(below, top)`.
    #[inline(always)]
    fn binary(&mut self, f: impl FnOnce(Word, Word) -> Word) -> Result<(), Fault> {
        self.try_binary(|a, b| Ok(f(a, b)))
    }

    #[inline(always)]
    fn try_binary(
        &mut self,
        f: impl FnOnce(Word, Word) -> Result<Word, Fault>,
    ) -> Result<(), Fault> {
        let sp = self.stack_size as usize;
        if sp < 2 {
            return Err(Fault::StackUnderflow);
        }
        self.stack[sp - 2] = f(self.stack[sp - 2], self.stack[sp - 1])?;
        self.stack_size -= 1;
        self.ip += 1;
        Ok(())
    }

    /// Replaces the top word with `f(top)`.
    #[inline(always)]
    fn unary(&mut self, f: impl FnOnce(Word) -> Word) -> Result<(), Fault> {
        let sp = self.stack_size as usize;
        if sp < 1 {
            return Err(Fault::StackUnderflow);
        }
        self.stack[sp - 1] = f(self.stack[sp - 1]);
        self.ip += 1;
        Ok(())
    }

    /// Replaces the address on top with the `N` bytes at that address.
    #[inline(always)]
    fn read<const N: usize>(&mut self, f: impl FnOnce([u8; N]) -> Word) -> Result<(), Fault> {
        let sp = self.stack_size as usize;
        if sp < 1 {
            return Err(Fault::StackUnderflow);
        }
        let addr = self.memory_range::<N>(self.stack[sp - 1].as_u64())?;
        self.stack[sp - 1] = f(self.memory[addr..addr + N].try_into().expect("N bytes"));
        self.ip += 1;
        Ok(())
    }

    /// Pops address and value, stores the low `N` bytes of the value.
    #[inline(always)]
    fn write<const N: usize>(&mut self, bytes: impl FnOnce(u64) -> [u8; N]) -> Result<(), Fault> {
        let sp = self.stack_size as usize;
        if sp < 2 {
            return Err(Fault::StackUnderflow);
        }
        let addr = self.memory_range::<N>(self.stack[sp - 2].as_u64())?;
        self.memory[addr..addr + N].copy_from_slice(&bytes(self.stack[sp - 1].as_u64()));
        self.stack_size -= 2;
        self.ip += 1;
        Ok(())
    }

    /// `addr` as an index if `addr..addr + N` lies within memory.
    #[inline(always)]
    fn memory_range<const N: usize>(&self, addr: u64) -> Result<usize, Fault> {
        match addr.checked_add(N as u64) {
            Some(end) if end <= MEMORY_CAPACITY => Ok(addr as usize),
            _ => Err(Fault::IllegalMemoryAccess),
        }
    }

    /// Executes the instruction at `ip`. A `native` instruction is not run:
    /// its function is returned with `ip` still on it, and the caller makes
    /// the call and then [`Bm::native_returned`]. Natives must not run while
    /// a reference to the machine is live.
    ///
    /// Forced inline into `run_to_native`: with `Vm::step` as a second caller
    /// the compiler stopped inlining it there, which cost about 20% on the
    /// dispatch loop (`tools/bench`).
    #[inline(always)]
    fn step(&mut self) -> Result<Option<Native>, Fault> {
        if self.ip >= self.program_size {
            return Err(Fault::IllegalInstAccess);
        }
        let RawInst { op, operand } = self.program[self.ip as usize];
        let op = Op::from_u32(op).ok_or(Fault::IllegalInst)?;
        let u = Word::from_u64;
        let i = Word::from_i64;
        let fl = Word::from_f64;
        let flag = |b: bool| Word::from_u64(u64::from(b));

        match op {
            Op::Nop => self.ip += 1,
            Op::Push => {
                let sp = self.stack_size as usize;
                *self.stack.get_mut(sp).ok_or(Fault::StackOverflow)? = Word::from_u64(operand);
                self.stack_size += 1;
                self.ip += 1;
            }
            Op::Drop => {
                if self.stack_size < 1 {
                    return Err(Fault::StackUnderflow);
                }
                self.stack_size -= 1;
                self.ip += 1;
            }
            Op::Dup => {
                let sp = self.stack_size as usize;
                if sp >= STACK_CAPACITY {
                    return Err(Fault::StackOverflow);
                }
                if operand >= self.stack_size {
                    return Err(Fault::StackUnderflow);
                }
                self.stack[sp] = self.stack[sp - 1 - operand as usize];
                self.stack_size += 1;
                self.ip += 1;
            }
            Op::Swap => {
                if operand >= self.stack_size {
                    return Err(Fault::StackUnderflow);
                }
                let top = self.stack_size as usize - 1;
                self.stack.swap(top, top - operand as usize);
                self.ip += 1;
            }
            Op::PlusI => self.binary(|a, b| u(a.as_u64().wrapping_add(b.as_u64())))?,
            Op::MinusI => self.binary(|a, b| u(a.as_u64().wrapping_sub(b.as_u64())))?,
            Op::MultI => self.binary(|a, b| i(a.as_i64().wrapping_mul(b.as_i64())))?,
            Op::MultU => self.binary(|a, b| u(a.as_u64().wrapping_mul(b.as_u64())))?,
            Op::DivI => self.try_binary(|a, b| match (a.as_i64(), b.as_i64()) {
                (_, 0) => Err(Fault::DivByZero),
                (i64::MIN, -1) => Err(Fault::ArithmeticOverflow),
                (a, b) => Ok(i(a / b)),
            })?,
            Op::DivU => self.try_binary(|a, b| match b.as_u64() {
                0 => Err(Fault::DivByZero),
                b => Ok(u(a.as_u64() / b)),
            })?,
            Op::ModI => self.try_binary(|a, b| match (a.as_i64(), b.as_i64()) {
                (_, 0) => Err(Fault::DivByZero),
                (_, -1) => Ok(i(0)),
                (a, b) => Ok(i(a % b)),
            })?,
            Op::ModU => self.try_binary(|a, b| match b.as_u64() {
                0 => Err(Fault::DivByZero),
                b => Ok(u(a.as_u64() % b)),
            })?,
            Op::PlusF => self.binary(|a, b| fl(a.as_f64() + b.as_f64()))?,
            Op::MinusF => self.binary(|a, b| fl(a.as_f64() - b.as_f64()))?,
            Op::MultF => self.binary(|a, b| fl(a.as_f64() * b.as_f64()))?,
            Op::DivF => self.binary(|a, b| fl(a.as_f64() / b.as_f64()))?,
            Op::Jmp => self.ip = operand,
            Op::JmpIf => {
                let sp = self.stack_size as usize;
                if sp < 1 {
                    return Err(Fault::StackUnderflow);
                }
                self.ip = if self.stack[sp - 1].as_u64() != 0 {
                    operand
                } else {
                    self.ip + 1
                };
                self.stack_size -= 1;
            }
            Op::Call => {
                let sp = self.stack_size as usize;
                *self.stack.get_mut(sp).ok_or(Fault::StackOverflow)? = u(self.ip + 1);
                self.stack_size += 1;
                self.ip = operand;
            }
            Op::Ret => {
                let sp = self.stack_size as usize;
                if sp < 1 {
                    return Err(Fault::StackUnderflow);
                }
                self.ip = self.stack[sp - 1].as_u64();
                self.stack_size -= 1;
            }
            Op::Native => {
                if operand >= self.natives_size as u64 {
                    return Err(Fault::IllegalOperand);
                }
                return self.natives[operand as usize]
                    .ok_or(Fault::NullNative)
                    .map(Some);
            }
            // `ip` stays on the `halt` instruction, as upstream.
            Op::Halt => self.halt = true,
            Op::EqF => self.binary(|a, b| flag(a.as_f64() == b.as_f64()))?,
            Op::GeF => self.binary(|a, b| flag(a.as_f64() >= b.as_f64()))?,
            Op::GtF => self.binary(|a, b| flag(a.as_f64() > b.as_f64()))?,
            Op::LeF => self.binary(|a, b| flag(a.as_f64() <= b.as_f64()))?,
            Op::LtF => self.binary(|a, b| flag(a.as_f64() < b.as_f64()))?,
            Op::NeF => self.binary(|a, b| flag(a.as_f64() != b.as_f64()))?,
            Op::EqI => self.binary(|a, b| flag(a.as_i64() == b.as_i64()))?,
            Op::GeI => self.binary(|a, b| flag(a.as_i64() >= b.as_i64()))?,
            Op::GtI => self.binary(|a, b| flag(a.as_i64() > b.as_i64()))?,
            Op::LeI => self.binary(|a, b| flag(a.as_i64() <= b.as_i64()))?,
            Op::LtI => self.binary(|a, b| flag(a.as_i64() < b.as_i64()))?,
            Op::NeI => self.binary(|a, b| flag(a.as_i64() != b.as_i64()))?,
            Op::EqU => self.binary(|a, b| flag(a.as_u64() == b.as_u64()))?,
            Op::GeU => self.binary(|a, b| flag(a.as_u64() >= b.as_u64()))?,
            Op::GtU => self.binary(|a, b| flag(a.as_u64() > b.as_u64()))?,
            Op::LeU => self.binary(|a, b| flag(a.as_u64() <= b.as_u64()))?,
            Op::LtU => self.binary(|a, b| flag(a.as_u64() < b.as_u64()))?,
            Op::NeU => self.binary(|a, b| flag(a.as_u64() != b.as_u64()))?,
            Op::Not => self.unary(|a| flag(a.as_u64() == 0))?,
            Op::AndB => self.binary(|a, b| u(a.as_u64() & b.as_u64()))?,
            Op::OrB => self.binary(|a, b| u(a.as_u64() | b.as_u64()))?,
            Op::Xor => self.binary(|a, b| u(a.as_u64() ^ b.as_u64()))?,
            Op::Shr => self.try_binary(|a, b| match b.as_u64() {
                n @ 0..=63 => Ok(u(a.as_u64() >> n)),
                _ => Err(Fault::InvalidShift),
            })?,
            Op::Shl => self.try_binary(|a, b| match b.as_u64() {
                n @ 0..=63 => Ok(u(a.as_u64() << n)),
                _ => Err(Fault::InvalidShift),
            })?,
            Op::NotB => self.unary(|a| u(!a.as_u64()))?,
            Op::Read8U => self.read::<1>(|b| u(u64::from(b[0])))?,
            Op::Read16U => self.read::<2>(|b| u(u64::from(u16::from_ne_bytes(b))))?,
            Op::Read32U => self.read::<4>(|b| u(u64::from(u32::from_ne_bytes(b))))?,
            Op::Read64U => self.read::<8>(|b| u(u64::from_ne_bytes(b)))?,
            Op::Read8I => self.read::<1>(|b| i(i64::from(b[0] as i8)))?,
            Op::Read16I => self.read::<2>(|b| i(i64::from(i16::from_ne_bytes(b))))?,
            Op::Read32I => self.read::<4>(|b| i(i64::from(i32::from_ne_bytes(b))))?,
            Op::Read64I => self.read::<8>(|b| i(i64::from_ne_bytes(b)))?,
            Op::Write8 => self.write::<1>(|v| (v as u8).to_ne_bytes())?,
            Op::Write16 => self.write::<2>(|v| (v as u16).to_ne_bytes())?,
            Op::Write32 => self.write::<4>(|v| (v as u32).to_ne_bytes())?,
            Op::Write64 => self.write::<8>(u64::to_ne_bytes)?,
            Op::I2F => self.unary(|a| fl(a.as_i64() as f64))?,
            Op::U2F => self.unary(|a| fl(a.as_u64() as f64))?,
            // `as` truncates toward zero, saturates, and maps NaN to 0.
            Op::F2I => self.unary(|a| i(a.as_f64() as i64))?,
            Op::F2U => self.unary(|a| u(float_to_u64(a.as_f64())))?,
        }
        Ok(None)
    }
}

/// `f2u`: NaN gives 0; a nonnegative value truncates toward zero and saturates
/// at `u64::MAX` (so `+inf` gives `u64::MAX`); a negative value converts
/// through `i64` as on x86-64 (saturating there), so `-1.0` gives
/// `u64::MAX` and `-inf` gives `i64::MIN as u64`. The assembler-time
/// conversion is separate and saturates negative values to 0.
pub fn float_to_u64(x: f64) -> u64 {
    if x < 0.0 {
        x as i64 as u64
    } else {
        // NaN fails the comparison above and `as` maps it to 0.
        x as u64
    }
}

/// A virtual machine: owns one [`Bm`] on the heap for its whole life.
///
/// There is no way to obtain `&mut Bm` from a `Vm`, so safe code cannot move
/// or overwrite the machine; see the module documentation for what that
/// guarantees about addresses.
///
/// # Lifetime
/// On drop, the loaded objects are closed in load order (their destructors
/// run, with the machine's memory still valid), then the machine is freed.
/// Natives are called only through `&mut Vm`, so none runs after that.
///
/// A `Vm` is neither `Send` nor `Sync`: loaded objects may hold thread-affine
/// state, and their initializers and destructors would otherwise run on
/// whichever thread drops the machine.
///
/// ```compile_fail
/// fn is_send<T: Send>() {}
/// is_send::<bm::Vm>();
/// ```
///
/// ```compile_fail
/// fn is_sync<T: Sync>() {}
/// is_sync::<bm::Vm>();
/// ```
#[derive(Debug)]
pub struct Vm {
    /// The root pointer to the allocation made by `Vm::new`, owned by this
    /// `Vm`, valid until `drop`. References to the machine are made from it
    /// for one call at a time (`&mut` only through `&mut self`).
    root: NonNull<Bm>,
    /// Nothing has touched the machine since it was allocated, so it is still
    /// all zero and `load` can skip clearing 0.9 MB.
    untouched: bool,
    /// Shared objects that natives were taken from. `drop` closes them before
    /// the machine is freed.
    loader: NativeLoader,
    /// Called before and after every native call; see [`Vm::set_native_boundary`].
    boundary: Option<fn()>,
}

impl Vm {
    pub fn new() -> Vm {
        Vm {
            root: NonNull::from(Box::leak(Bm::zeroed())),
            untouched: true,
            loader: NativeLoader::default(),
            boundary: None,
        }
    }

    /// Opens a shared object. Its natives become available to
    /// [`Vm::push_library_native`]; it stays open until the `Vm` drops.
    pub fn load_library(&mut self, path: &OsStr) -> Result<(), LoadError> {
        self.loader.add(path)
    }

    /// Appends the native `bm_<name>` of the first loaded object that has it.
    /// `Ok(false)` if none has.
    pub fn push_library_native(&mut self, name: &[u8]) -> Result<bool, CapacityError> {
        match self.loader.find(name) {
            Some(native) => self.push_native(native).map(|()| true),
            None => Ok(false),
        }
    }

    /// Sets a function called before and after every native call, so a caller
    /// can synchronize state shared with native code (such as buffered
    /// output) at exactly the points where control crosses to it. Nothing runs
    /// between ordinary instructions.
    pub fn set_native_boundary(&mut self, hook: fn()) {
        self.boundary = Some(hook);
    }

    /// The machine, for an operation that may change it.
    fn touch(&mut self) -> &mut Bm {
        self.untouched = false;
        // SAFETY: `root` is valid for the life of `self` (see the field) and
        // `&mut self` makes the access exclusive.
        unsafe { self.root.as_mut() }
    }

    /// Calls `native` with the root pointer and completes the instruction.
    /// No reference to the machine is live across the call.
    fn call(&mut self, native: Native) -> Result<(), Fault> {
        let root = self.root.as_ptr();
        if let Some(sync) = self.boundary {
            sync();
        }
        // SAFETY: `native` was installed through `push_native`, whose
        // contract is that of `Native`. `root` is valid, and exclusive since
        // we hold `&mut self` and no reference to the machine exists here.
        let code = unsafe { native(root) };
        if let Some(sync) = self.boundary {
            sync();
        }
        self.touch().native_returned(code)
    }

    /// Resets the machine and installs `p`. Registered natives are dropped:
    /// register them after loading. On error the machine is unchanged.
    pub fn load(&mut self, p: &Program) -> Result<(), CapacityError> {
        // SAFETY: as in `touch`, except that `untouched` stays set if `load`
        // fails, since a failed load leaves the machine as it was.
        unsafe { self.root.as_mut() }.load(p, !self.untouched)?;
        self.untouched = false;
        Ok(())
    }

    pub fn push_native(&mut self, native: Native) -> Result<(), CapacityError> {
        self.touch().push_native(native)
    }

    /// Marks the machine halted or running, as a debugger does when it
    /// restarts a program or gives up on one that faulted.
    pub fn set_halted(&mut self, halted: bool) {
        self.touch().set_halted(halted);
    }

    pub fn push(&mut self, w: Word) -> Result<(), CapacityError> {
        self.touch().push(w)
    }

    pub fn memory_mut(&mut self) -> &mut [u8] {
        self.touch().memory_mut()
    }

    /// Executes the instruction at `ip`.
    pub fn step(&mut self) -> Result<(), Fault> {
        match self.touch().step()? {
            None => Ok(()),
            Some(native) => self.call(native),
        }
    }

    /// Executes up to `limit` instructions (negative: no limit) or until the
    /// machine halts. Running out of steps is not an error, as upstream.
    pub fn run(&mut self, limit: i32) -> Result<(), Fault> {
        let mut limit = limit;
        loop {
            let (left, pending) = self.touch().run_to_native(limit)?;
            let Some(native) = pending else {
                return Ok(());
            };
            self.call(native)?;
            limit = left - i32::from(left > 0);
        }
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        // Object destructors run now and may still use addresses into the
        // machine (upstream's machine is static), so close the objects first.
        // Nothing can call a native after this point.
        drop(std::mem::take(&mut self.loader));
        // SAFETY: `root` came from `Box::leak` in `new` and is freed only here.
        drop(unsafe { Box::from_raw(self.root.as_ptr()) });
    }
}

impl Default for Vm {
    fn default() -> Vm {
        Vm::new()
    }
}

impl Deref for Vm {
    type Target = Bm;

    fn deref(&self) -> &Bm {
        // SAFETY: `root` is valid for the life of `self`; no `&mut` to the
        // machine exists while `&self` does.
        unsafe { self.root.as_ref() }
    }
}
