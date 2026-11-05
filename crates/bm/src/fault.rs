//! Runtime errors of the virtual machine.

use std::fmt;

/// An execution error. Names match upstream's `err_as_cstr`, which `bme` and
/// `bmr` print, so they are part of the observable output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Fault {
    StackOverflow = 1,
    StackUnderflow = 2,
    IllegalInst = 3,
    IllegalInstAccess = 4,
    IllegalOperand = 5,
    IllegalMemoryAccess = 6,
    DivByZero = 7,
    NullNative = 8,
    /// `INT64_MIN / -1` (upstream is undefined here).
    ArithmeticOverflow = 9,
    /// Shift count of 64 or more (upstream is undefined here).
    InvalidShift = 10,
    /// A native returned a nonzero code that is not an upstream `Err` value.
    /// Upstream's `err_as_cstr` would abort on it; this keeps the run defined.
    UnknownNativeError = 11,
}

impl Fault {
    pub const fn name(self) -> &'static str {
        match self {
            Fault::StackOverflow => "ERR_STACK_OVERFLOW",
            Fault::StackUnderflow => "ERR_STACK_UNDERFLOW",
            Fault::IllegalInst => "ERR_ILLEGAL_INST",
            Fault::IllegalInstAccess => "ERR_ILLEGAL_INST_ACCESS",
            Fault::IllegalOperand => "ERR_ILLEGAL_OPERAND",
            Fault::IllegalMemoryAccess => "ERR_ILLEGAL_MEMORY_ACCESS",
            Fault::DivByZero => "ERR_DIV_BY_ZERO",
            Fault::NullNative => "ERR_NULL_NATIVE",
            Fault::ArithmeticOverflow => "ERR_ARITHMETIC_OVERFLOW",
            Fault::InvalidShift => "ERR_INVALID_SHIFT",
            Fault::UnknownNativeError => "ERR_UNKNOWN_NATIVE_ERROR",
        }
    }

    /// Every fault, in code order.
    pub const ALL: [Fault; 11] = [
        Fault::StackOverflow,
        Fault::StackUnderflow,
        Fault::IllegalInst,
        Fault::IllegalInstAccess,
        Fault::IllegalOperand,
        Fault::IllegalMemoryAccess,
        Fault::DivByZero,
        Fault::NullNative,
        Fault::ArithmeticOverflow,
        Fault::InvalidShift,
        Fault::UnknownNativeError,
    ];

    /// Upstream's `Err` value (`ERR_OK` is 0 and not a fault); 9 and up are
    /// additions. Existing numbers never change. Native libraries return these.
    pub const fn code(self) -> u32 {
        self as u32
    }

    pub fn from_code(code: u32) -> Option<Fault> {
        Fault::ALL
            .get(usize::try_from(code.checked_sub(1)?).ok()?)
            .copied()
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
