//! BM virtual machine: instruction set, bytecode format, emulator.

#[cfg(not(target_pointer_width = "64"))]
compile_error!("the VM layout and native ABI assume a 64-bit target");

pub mod disasm;
pub mod fault;
pub mod format;
pub mod inst;
pub mod native_loader;
pub mod natives;
pub mod types;
pub mod vm;

pub use fault::Fault;
pub use format::{ExternalName, FormatError, Program, RawInst};
pub use inst::{INST_DEFS, InstDef, Op};
pub use native_loader::{LoadError, NativeLoader};
pub use types::{Arith, ArithError, Repr, Type, Word};
pub use vm::{Bm, CapacityError, Native, Vm};
