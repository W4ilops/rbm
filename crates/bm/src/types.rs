//! Machine word and the assembler's type lattice (`bm/src/types.{h,c}`).

use std::fmt;
use std::io;

/// A 64-bit machine word. Same size and alignment as the C `Word` union, which
/// native libraries rely on; the integer and float views are reinterpretations
/// of the same bits.
#[repr(transparent)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Word(u64);

impl Word {
    pub const fn from_u64(v: u64) -> Self {
        Word(v)
    }

    pub const fn from_i64(v: i64) -> Self {
        Word(v as u64)
    }

    pub fn from_f64(v: f64) -> Self {
        Word(v.to_bits())
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }

    pub const fn as_i64(self) -> i64 {
        self.0 as i64
    }

    pub fn as_f64(self) -> f64 {
        f64::from_bits(self.0)
    }

    /// Reinterprets `self`, currently holding a `from` value, as a `to` value.
    ///
    /// `Any` on either side leaves the bits untouched. Float to integer
    /// conversions truncate toward zero and saturate; NaN becomes 0. For
    /// `F64 -> U64` that means negative values (and `-0.0`) give 0 and values
    /// of `2^64` or more give `u64::MAX`, so the whole unsigned range is
    /// reachable (`2^64` itself is not representable below it: the largest
    /// float under `2^64` converts to `2^64 - 2048`).
    ///
    /// This is the assembler-time rule. The VM's `f2u` instruction is a
    /// different, runtime rule (`(x as i64) as u64`, where negative values
    /// wrap) and the two are deliberately not shared. The reference's C cast is
    /// undefined outside the target range; its results there are not an oracle.
    pub fn convert(self, from: Repr, to: Repr) -> Word {
        use Repr::*;
        match (from, to) {
            (Any, _) | (_, Any) => self,
            (U64, U64) | (I64, I64) | (F64, F64) | (U64, I64) | (I64, U64) => self,
            (U64, F64) => Word::from_f64(self.as_u64() as f64),
            (I64, F64) => Word::from_f64(self.as_i64() as f64),
            (F64, I64) => Word::from_i64(self.as_f64() as i64),
            (F64, U64) => Word::from_u64(self.as_f64() as u64),
        }
    }

    /// `+ - * / % > < ==` on two values of the same representation, as the
    /// assembler evaluates them. Integer `+ - *` wrap. Comparisons give 0 or 1.
    pub fn arith(self, op: Arith, rhs: Word, repr: Repr) -> Result<Word, ArithError> {
        use Arith::*;
        let (a, b) = (self, rhs);
        Ok(match repr {
            Repr::Any => return Err(ArithError::Vague),
            Repr::U64 => {
                let (x, y) = (a.as_u64(), b.as_u64());
                match op {
                    Plus => Word::from_u64(x.wrapping_add(y)),
                    Minus => Word::from_u64(x.wrapping_sub(y)),
                    Mult => Word::from_u64(x.wrapping_mul(y)),
                    Div => Word::from_u64(x.checked_div(y).ok_or(ArithError::DivByZero)?),
                    Mod => Word::from_u64(x.checked_rem(y).ok_or(ArithError::DivByZero)?),
                    Gt => Word::from_u64(u64::from(x > y)),
                    Lt => Word::from_u64(u64::from(x < y)),
                    Eq => Word::from_u64(u64::from(x == y)),
                }
            }
            Repr::I64 => {
                let (x, y) = (a.as_i64(), b.as_i64());
                match op {
                    Plus => Word::from_i64(x.wrapping_add(y)),
                    Minus => Word::from_i64(x.wrapping_sub(y)),
                    Mult => Word::from_i64(x.wrapping_mul(y)),
                    Div if y == 0 => return Err(ArithError::DivByZero),
                    Div => Word::from_i64(x.checked_div(y).ok_or(ArithError::Overflow)?),
                    Mod if y == 0 => return Err(ArithError::DivByZero),
                    Mod => Word::from_i64(x.wrapping_rem(y)),
                    Gt => Word::from_u64(u64::from(x > y)),
                    Lt => Word::from_u64(u64::from(x < y)),
                    Eq => Word::from_u64(u64::from(x == y)),
                }
            }
            Repr::F64 => {
                let (x, y) = (a.as_f64(), b.as_f64());
                match op {
                    Plus => Word::from_f64(x + y),
                    Minus => Word::from_f64(x - y),
                    Mult => Word::from_f64(x * y),
                    Div => Word::from_f64(x / y),
                    Mod => Word::from_f64(x % y),
                    Gt => Word::from_u64(u64::from(x > y)),
                    Lt => Word::from_u64(u64::from(x < y)),
                    Eq => Word::from_u64(u64::from(x == y)),
                }
            }
        })
    }
}

/// Binary operations of [`Word::arith`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arith {
    Plus,
    Minus,
    Mult,
    Div,
    Mod,
    Gt,
    Lt,
    Eq,
}

/// Why [`Word::arith`] has no result where the reference computes one by
/// crashing (integer division by zero, `i64::MIN / -1`) or aborting on an
/// assertion (operands of type `Any`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArithError {
    DivByZero,
    Overflow,
    Vague,
}

impl fmt::Debug for Word {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Word({:#018x})", self.0)
    }
}

/// How a value of some [`Type`] is stored in a [`Word`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repr {
    Any,
    U64,
    I64,
    F64,
}

/// Assembler-time types. `Any` is the root; `UnsignedInt` is the parent of the
/// address, native-id and boolean types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Any,
    Float,
    SignedInt,
    UnsignedInt,
    MemAddr,
    InstAddr,
    StackAddr,
    NativeId,
    Bool,
}

impl Type {
    pub const ALL: [Type; 9] = [
        Type::Any,
        Type::Float,
        Type::SignedInt,
        Type::UnsignedInt,
        Type::MemAddr,
        Type::InstAddr,
        Type::StackAddr,
        Type::NativeId,
        Type::Bool,
    ];

    /// Name as spelled in assembly source and in diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Type::Any => "Any",
            Type::Float => "Float",
            Type::SignedInt => "Signed_Int",
            Type::UnsignedInt => "Unsigned_Int",
            Type::MemAddr => "Mem_Addr",
            Type::InstAddr => "Inst_Addr",
            Type::StackAddr => "Stack_Addr",
            Type::NativeId => "Native_ID",
            Type::Bool => "Bool",
        }
    }

    pub fn from_name(name: &str) -> Option<Type> {
        Type::ALL.into_iter().find(|t| t.name() == name)
    }

    /// Parent in the lattice; `Any` is its own parent.
    pub const fn supertype(self) -> Type {
        match self {
            Type::Any | Type::Float | Type::SignedInt | Type::UnsignedInt => Type::Any,
            Type::MemAddr | Type::InstAddr | Type::StackAddr | Type::NativeId | Type::Bool => {
                Type::UnsignedInt
            }
        }
    }

    pub fn is_subtype_of(self, other: Type) -> bool {
        let mut t = self;
        while t != other && t != Type::Any {
            t = t.supertype();
        }
        t == other
    }

    pub const fn repr(self) -> Repr {
        match self {
            Type::Any => Repr::Any,
            Type::Float => Repr::F64,
            Type::SignedInt => Repr::I64,
            _ => Repr::U64,
        }
    }
}

/// Writes the lattice in the format of upstream's `dump_type_hierarchy_as_dot`.
pub fn dump_type_hierarchy_as_dot(out: &mut impl io::Write) -> io::Result<()> {
    writeln!(out, "digraph Types {{")?;
    for t in Type::ALL {
        writeln!(out, "    {}", t.name())?;
        writeln!(out, "    {} -> {}", t.name(), t.supertype().name())?;
    }
    writeln!(out, "}}")
}
